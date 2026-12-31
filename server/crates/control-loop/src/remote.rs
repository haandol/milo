//! The reconciliation of remote receipts, in every project, before that of the pull requests.

use std::collections::{HashMap, HashSet};
use std::sync::PoisonError;

use base::Result;
use cstore::{
    Baseline, BaselineStatus, Operation, OperationKind, OperationState, Project, ProjectStatus, Pull,
    RemotePullState, Run, RunKind, User,
};
use ctx::Ctx;
use delivery::unsettled_commit;
use factory_loop_domain::improvement_of;
use indexmap::{IndexMap, IndexSet};
use platform::LogKeys;
use records::{Entry, listed, stored};
use review::unsettled_tier_write;
use review_domain::holds_tier_writes;

use crate::control_loop::{Loop, REMOTE_POLL_MS, TurnHeld};
use crate::understanding::named;

/// What a reconciliation of pull requests and remote receipts does besides the duties it always has.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RemoteOptions {
    /// Does only the duties: the unclear receipts of every project, and the merge queues of projects that are not active.
    pub cleanup: bool,
    /// Also reads, whatever its project's tick, each open pull request of an active CodeCommit project in apply mode, and
    /// processes the tier of one whose head moved, is neither judged nor held, or is judged without the rule its judgment
    /// sets. So every scheduled pass leaves each such head held to two approvals until it is judged, and a judged head with
    /// its judgment's rule.
    pub heads: bool,
}

/// Whether an operation's write was sent and its outcome is still open.
fn is_sent(operation: &Operation) -> bool {
    matches!(operation.state, OperationState::Sent | OperationState::Unknown)
}

impl Loop {
    /// Reconciles pull requests and remote receipts with the source providers; a call while one runs does nothing.
    ///
    /// Its duties come first and cover every project, active or not, whatever is due: publications, commits, merge
    /// cancellations and tier writes whose answer was unclear are read back, never sent again, and a provider merge queue
    /// Milo started for a project that is not active is withdrawn again, and what the provider did with it read back, until
    /// the provider shows it gone. With [`cleanup`](RemoteOptions::cleanup) that is all.
    ///
    /// Otherwise benchmarks advance, and each open pull request of an active project is read again, classified, merged and
    /// landed as its processing mode allows: with `due`, only those projects', at their tick; without, all of them at most
    /// every [`REMOTE_POLL_MS`]. A pull request Milo recorded closed on a provider that reopens one is read again with them
    /// (see `rereads_closed`) and gets nothing more while it stays closed: one a person reopened is reconciled as any open
    /// one from then on, unless a later pull request of its logical change superseded it, which stays closed in Milo's
    /// record; a merge of either is recorded with who made it. With [`heads`](RemoteOptions::heads), the open pull requests
    /// of CodeCommit projects in apply mode that `due` leaves out are read for a new head as well.
    pub async fn remote(&self, ctx: &Ctx, due: Option<&HashSet<String>>, options: RemoteOptions) -> Result<()> {
        let Some(_turn) = self.take_remote_turn(due.is_some()) else { return Ok(()) };
        self.settle_receipts(ctx).await?;
        if !options.cleanup {
            // Comparisons start their next replay only while no request work of the project is in flight; each replay's
            // outcome is recorded again at the next pass.
            let advanced = self.services.benchmarks.advance(ctx).await;
            self.log_failed("benchmarks", advanced, LogKeys::default());
            for pull in listed::<Pull>(ctx, &*self.context.store, None).await? {
                let project_id = &pull.value.project_id;
                let is_merged = pull.value.remote.state == RemotePullState::Merged;
                if is_merged || due.is_some_and(|due| !due.contains(project_id)) {
                    continue;
                }
                // Stored receipts remain; an unclear answer never leads to a blind write.
                let reconciled = Box::pin(self.reconcile_pull(ctx, &pull)).await;
                let keys = LogKeys { project_id: Some(project_id), ..LogKeys::default() };
                self.log_failed("pull_reconciliation", reconciled, keys);
            }
        }
        match due {
            Some(due) if options.heads => self.reconcile_heads(ctx, due).await,
            _ => Ok(()),
        }
    }

    /// The turn of a reconciliation; None while one runs, or without a tick within [`REMOTE_POLL_MS`] of the last one that
    /// had none.
    fn take_remote_turn(&self, is_tick: bool) -> Option<TurnHeld> {
        let mut last = self.last_remote.lock().unwrap_or_else(PoisonError::into_inner);
        let now = self.context.now();
        if !is_tick && now - *last < REMOTE_POLL_MS {
            return None;
        }
        let turn = self.remoting.take()?;
        if !is_tick {
            *last = now;
        }
        Some(turn)
    }

    /// Reads back, in every project, what a write whose answer was unclear left, and withdraws again the merge queues of
    /// projects that are not active and what a processing mode no longer allows.
    async fn settle_receipts(&self, ctx: &Ctx) -> Result<()> {
        self.settle_publications(ctx).await?;
        self.settle_commits(ctx).await?;
        self.settle_cancellations(ctx).await?;
        self.stop_queues(ctx).await?;
        self.withdraw_disallowed(ctx).await
    }

    async fn operations(&self, ctx: &Ctx) -> Result<Vec<Operation>> {
        let operations: Vec<Entry<Operation>> = listed(ctx, &*self.context.store, None).await?;
        Ok(operations.into_iter().map(|operation| operation.value).collect())
    }

    async fn pulls(&self, ctx: &Ctx) -> Result<Vec<Pull>> {
        let pulls: Vec<Entry<Pull>> = listed(ctx, &*self.context.store, None).await?;
        Ok(pulls.into_iter().map(|pull| pull.value).collect())
    }

    /// Does the work under the authority of the project's current administrator, if it has one. What fails in it is
    /// reconciled by a later pass.
    async fn as_admin(
        &self,
        ctx: &Ctx,
        project_id: &str,
        work: impl AsyncFnOnce(User) -> Result<()>,
    ) -> Result<()> {
        if let Some(admin) = self.context.administrator(ctx, project_id).await? {
            let _ = work(admin).await;
        }
        Ok(())
    }

    /// Settles publications from their receipts, whatever the run shows: a write sent just before a restart, or confirmed
    /// but not yet recorded, is read back without being sent again.
    async fn settle_publications(&self, ctx: &Ctx) -> Result<()> {
        let mut publications = self.operations(ctx).await?;
        publications.retain(|operation| {
            let is_settleable = is_sent(operation) || operation.state == OperationState::Confirmed;
            operation.kind == OperationKind::Publish && is_settleable
        });
        let targets: IndexSet<&str> = publications.iter().map(|operation| operation.target_id.as_str()).collect();
        for run_id in targets {
            let of_run = |operation: &&Operation| operation.target_id == run_id;
            let is_unclear = publications.iter().filter(of_run).any(is_sent);
            self.settle_publication(ctx, run_id, is_unclear).await?;
        }
        Ok(())
    }

    /// Reads back the publication of the run whose receipt is unclear, or confirmed without its result recorded.
    ///
    /// An initialization publication is read back until its candidate baseline links the pull request it made. An
    /// improvement batch's commit whose answer was lost is read back whatever its pull request shows now, once no
    /// invocation can still be sending it; nothing of the batch is sent from here.
    async fn settle_publication(&self, ctx: &Ctx, run_id: &str, is_unclear: bool) -> Result<()> {
        let store = &*self.context.store;
        let delivery = &self.services.delivery;
        let Some(Entry { value: run, .. }) = stored::<Run>(ctx, store, run_id).await? else { return Ok(()) };
        let project_id = &run.project_id;
        if run.kind == RunKind::Baseline {
            let Some(baseline_id) = named(&run.result_id) else { return Ok(()) };
            let baseline = stored::<Baseline>(ctx, store, baseline_id).await?;
            let is_candidate = baseline.is_some_and(|baseline| baseline.value.status == BaselineStatus::Candidate);
            if !is_candidate {
                return Ok(());
            }
            let settling = self.as_admin(ctx, project_id, async |admin| {
                delivery.settle_baseline(ctx, &admin, project_id, baseline_id).await
            });
            return settling.await;
        }
        if improvement_of(&run).is_some() {
            if !is_unclear {
                return Ok(());
            }
            let settling = self.as_admin(ctx, project_id, async |admin| {
                delivery.settle_improvement(ctx, &admin, project_id, run_id).await
            });
            return settling.await;
        }
        let is_settled = !is_unclear && run.result_id.is_some();
        if run.kind != RunKind::Change || delivery.is_publishing(run_id) || is_settled {
            return Ok(());
        }
        let settling = self.as_admin(ctx, project_id, async |admin| {
            delivery.clone().settle_run(ctx, &admin, project_id, run_id).await
        });
        settling.await
    }

    /// Settles integration and CI repair commits from their receipts, whatever their pull request, its landing or the
    /// project's processing mode show now: one whose answer and first read were lost, or whose confirmed head was never
    /// recorded, is read again until its head is recorded as Milo's or an administrator settles it.
    async fn settle_commits(&self, ctx: &Ctx) -> Result<()> {
        let pulls = self.pulls(ctx).await?;
        let pulls: HashMap<&str, &Pull> = pulls.iter().map(|pull| (pull.id.as_str(), pull)).collect();
        for operation in self.operations(ctx).await? {
            let pull = pulls.get(operation.target_id.as_str()).copied();
            if !unsettled_commit(&operation, pull, self.context.now()) {
                continue;
            }
            let Operation { id, project_id, .. } = &operation;
            let settling = self.as_admin(ctx, project_id, async |admin| {
                self.services.delivery.settle_commit(ctx, &admin, project_id, id).await
            });
            settling.await?;
        }
        Ok(())
    }

    /// Reconciles unclear cancellations of a merge by reads.
    async fn settle_cancellations(&self, ctx: &Ctx) -> Result<()> {
        for operation in self.operations(ctx).await? {
            if operation.kind != OperationKind::CancelMerge || !is_sent(&operation) {
                continue;
            }
            let Operation { project_id, target_id, .. } = &operation;
            let settling = self.as_admin(ctx, project_id, async |admin| {
                self.services.automation.cancel_queued(ctx, &admin, project_id, target_id).await
            });
            settling.await?;
        }
        Ok(())
    }

    /// Withdraws again, for a project that is not active, the provider merge queue Milo started for each of its open pull
    /// requests, also after a cancellation that failed, and reads back what the provider did with it until the provider
    /// shows it gone. A project that is not active starts nothing else. Each pull request records an unclear cancellation.
    async fn stop_queues(&self, ctx: &Ctx) -> Result<()> {
        let operations = self.operations(ctx).await?;
        let mut queued: IndexMap<String, HashSet<String>> = IndexMap::new();
        for pull in self.pulls(ctx).await? {
            if pull.remote.state != RemotePullState::Open {
                continue;
            }
            let project = stored::<Project>(ctx, &*self.context.store, &pull.project_id).await?;
            if project.is_none_or(|project| project.value.status == ProjectStatus::Active) {
                continue;
            }
            let own = || operations.iter().filter(|operation| operation.target_id == pull.id);
            let is_admitted =
                own().any(|operation| operation.kind == OperationKind::Merge && operation.transmission_started);
            let is_unclear = own().any(|operation| {
                matches!(operation.kind, OperationKind::Merge | OperationKind::CancelMerge) && is_sent(operation)
            });
            if is_admitted && (pull.remote.merge_queued || is_unclear) {
                queued.entry(pull.project_id).or_default().insert(pull.id);
            }
        }
        for (project_id, pull_ids) in &queued {
            let stopping = self.as_admin(ctx, project_id, async |admin| {
                self.services.automation.stop_queued(ctx, &admin, project_id, pull_ids).await
            });
            stopping.await?;
        }
        Ok(())
    }

    /// Withdraws what a processing mode no longer allows from every pull request Milo records it on, also one the later
    /// tier processing skips: a failed withdrawal is admitted again, an unclear one read back.
    ///
    /// A tier write whose answer was lost is read back first, in every mode, so what it left is withdrawn as well, and one
    /// that left nothing is settled before tier processing sends it again.
    async fn withdraw_disallowed(&self, ctx: &Ctx) -> Result<()> {
        let pulls = self.pulls(ctx).await?;
        let operations = self.operations(ctx).await?;
        let unmerged = pulls.iter().filter(|pull| pull.remote.state != RemotePullState::Merged);
        let unmerged: HashSet<&str> = unmerged.map(|pull| pull.id.as_str()).collect();
        let now = self.context.now() as f64;
        let holding = pulls.iter().filter(|pull| holds_tier_writes(pull)).map(|pull| &pull.project_id);
        let unsettled = operations.iter().filter(|operation| {
            unmerged.contains(operation.target_id.as_str()) && unsettled_tier_write(operation, now)
        });
        let project_ids: IndexSet<&String> =
            holding.chain(unsettled.map(|operation| &operation.project_id)).collect();
        for project_id in project_ids {
            // Each withdrawal keeps its receipt.
            let withdrawing = self.as_admin(ctx, project_id, async |admin| {
                self.services.automation.withdraw_all_disallowed(ctx, &admin, project_id).await
            });
            withdrawing.await?;
        }
        Ok(())
    }
}
