//! What a process does with work and publications a stopped process left behind.

use std::collections::{HashMap, HashSet};

use base::Result;
use cstore::{Operation, OperationKind, Run, RunKind, RunStatus};
use ctx::Ctx;
use domain::Code;
use jsjson::Value;
use ports::Recovery;
use projects::{may_have_applied, release_unsent_operations};
use records::{Entry, listed, unique};
use review::sync_review_targets;
use reviewtier::is_pull_task;
use rules::budget::ended_active_ms;
use store::atomic;

use crate::steps::RESTART_REASON;
use crate::support::{Collecting, ExecutionStep, attachable, has_known_usage};
use crate::{Runs, values};

/// Why a publication a restart interrupted before it sent anything waits.
const UNSENT_REASON: &str =
    "재시작으로 PR 전달이 중단되었습니다. 아무것도 보내지 않았으므로 다시 전달할 수 있습니다.";

impl Runs {
    /// Restart recovery. A round whose execution is still live on the runtime is followed to its result and accepted as usual,
    /// so a restart does not end it. Other work that was executing, or parked waiting for a free worker, when the previous
    /// process stopped has no execution left that this process can observe.
    ///
    /// When the runner confirms that every execution it started has ended, such work waits for its owner (`awaiting_user` in
    /// stage `interrupted`): its rounds stay counted and the active time since it last started, up to this recovery, is added
    /// to its allowance (parked work adds none), so resuming continues within the same finite allowance. Work whose active
    /// start or usage is not recorded stays unknown in stage `usage_unknown` instead of being charged nothing. When the runner
    /// cannot confirm the end, the work stays unknown in stage `termination_unknown` and keeps its place and repository write
    /// reservation.
    ///
    /// Interrupted publications are then made visible, and review targets follow their runs.
    pub async fn recover(&self, ctx: &Ctx) -> Result<()> {
        let runs = self.listed_runs(ctx, None).await?;
        let is_followable =
            |run: &&Run| run.status == RunStatus::Running && !is_pull_task(run.kind) && has_known_usage(run);
        let live = values(&runs).filter(is_followable).filter_map(|run| Some((attachable(run)?, &*run.id)));
        let live: HashMap<&str, &str> = live.collect();
        let runner = self.context.runner.as_ref().ok_or(Code::NotReady)?;
        let collected = Collecting::default();
        let work_ids: HashSet<String> = live.keys().map(|work_id| (*work_id).to_owned()).collect();
        let Recovery { terminated, followed } = runner.recover(ctx, &work_ids, collected.reporter()).await?;
        // The runs whose live execution is followed, in the order the runner named them.
        let mut resumed: Vec<(&str, &str)> = Vec::new();
        for work_id in &followed {
            if let Some(run_id) = live.get(&**work_id).filter(|run_id| resumed.iter().all(|(id, _)| id != *run_id))
            {
                resumed.push((run_id, work_id));
            }
        }
        let resumed = &resumed;
        let recovering = atomic(&*self.context.store, ctx, |ctx| async move {
            for run in self.listed_runs(&ctx, None).await? {
                let is_left = run.value.status == RunStatus::Running || run.value.stage == "worker_waiting";
                if is_left && resumed.iter().all(|(id, _)| *id != run.value.id) {
                    let recovered = self.interrupted(&run, terminated);
                    self.put_run(&ctx, recovered, run.value.revision).await?;
                }
            }
            Ok(())
        });
        recovering.await?;
        self.trace_collected(ctx, &collected).await;
        for (run_id, work_id) in resumed {
            self.follow_after_restart(run_id, work_id);
        }
        self.recover_publications(ctx, f64::INFINITY).await?;
        sync_review_targets(ctx, &self.context, None).await
    }

    /// The record of work a restart interrupted.
    fn interrupted(&self, run: &Entry<Run>, is_terminated: bool) -> jsjson::Object {
        let (is_known, now) = (has_known_usage(&run.value), self.now());
        let (status, stage) = match (is_terminated, is_known) {
            (true, true) => (RunStatus::AwaitingUser, "interrupted"),
            (true, false) => (RunStatus::Unknown, "usage_unknown"),
            (false, _) => (RunStatus::Unknown, "termination_unknown"),
        };
        let active_ms = if is_known { ended_active_ms(&run.value, now) } else { run.value.active_ms };
        run.object()
            .clone()
            .with("status", status.as_str())
            .with("stage", stage)
            .with("reason", RESTART_REASON)
            .with("activeMs", active_ms)
            .with("activeSince", Value::Null)
            .with("updatedAt", now)
    }

    /// Continues a round a previous controller started by following its live execution to its result, which is then accepted
    /// like any other round: the restart neither ends the round nor counts it twice.
    pub fn follow_after_restart(&self, run_id: &str, work_id: &str) {
        let attach = Some(work_id.to_owned());
        self.spawn(run_id, ExecutionStep { is_resuming: true, attach, ..Default::default() });
    }

    /// Makes a publication interrupted by a restart wait visibly instead of looking finished, and keep blocking new work of the
    /// same logical change. One that never started sending is released, so the same change can be published again after a fresh
    /// authority check; one that may have reached the provider is settled only by reading the remote state back.
    ///
    /// The resident controller recovers every receipt at its start (`admitted_before` infinite). The dispatcher pass, which
    /// runs beside steps and requests that may still publish, passes an earlier `admitted_before`: only receipts last written
    /// before that instant, by invocations that have surely ended, are recovered, and a run with a younger receipt is left to
    /// the invocation still handling it. Repeating it changes nothing more.
    pub async fn recover_publications(&self, ctx: &Ctx, admitted_before: f64) -> Result<()> {
        let released = release_unsent_operations(ctx, &self.context, admitted_before).await?;
        let released =
            &targets(released.iter().map(|receipt| &receipt.value).filter(|receipt| is_publication(receipt)));
        let recovering = atomic(&*self.context.store, ctx, |ctx| async move {
            let operations = listed::<Operation>(&ctx, &*self.context.store, None).await?;
            let receipts = operations.iter().map(|operation| &operation.value);
            let receipts = receipts.filter(|receipt| is_publication(receipt) && may_have_applied(receipt));
            let sent = targets(receipts.clone());
            let handled = targets(receipts.filter(|receipt| receipt.updated_at >= admitted_before));
            for run_id in unique(released.iter().chain(&sent).cloned()) {
                if handled.contains(&run_id) {
                    continue;
                }
                let Some(run) = self.stored_run(&ctx, &run_id).await?.filter(|run| awaits_publication(&run.value))
                else {
                    continue;
                };
                let is_sent = sent.contains(&run_id);
                let waiting = run
                    .object()
                    .clone()
                    .with("status", RunStatus::AwaitingExternal.as_str())
                    .with("stage", "publication_waiting")
                    .with("reason", if is_sent { Code::OutcomeUnknown.as_str() } else { UNSENT_REASON })
                    .with("updatedAt", self.now());
                self.put_run(&ctx, waiting, run.value.revision).await?;
            }
            Ok(())
        });
        recovering.await
    }
}

fn is_publication(receipt: &Operation) -> bool {
    receipt.kind == OperationKind::Publish
}

/// The runs the receipts are of, each once, in order.
fn targets<'a>(receipts: impl Iterator<Item = &'a Operation>) -> Vec<String> {
    unique(receipts.map(|receipt| receipt.target_id.clone()))
}

/// Whether the change run ended without a publication outcome.
fn awaits_publication(run: &Run) -> bool {
    run.kind == RunKind::Change
        && run.result_id.is_none()
        && !run.cancel_requested
        && matches!(run.status, RunStatus::Completed | RunStatus::Failed)
}
