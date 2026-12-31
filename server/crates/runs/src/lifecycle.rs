//! What people and the requests' holds do with a run: its cancellation, its resumption and the interruption of its execution.

use std::slice::from_ref;

use async_trait::async_trait;
use base::Result;
use connectors::source::ProbeResult;
use cstore::{
    Baseline, Operation, OperationKind, OperationState, Review, Role, Run, RunKind, RunStatus, WorkRequest,
    WorkRequestState,
};
use ctx::Ctx;
use domain::{Code, code_of, ensure, run_ended};
use jsjson::Value;
use platform::{ACTIVE_SOURCE_PROVIDERS, ensure_active};
use records::{Entry, listed, put, required, stored};
use requests::{cancellation_requested, successor_revision};
use review::{ensure_review_admission, sync_review_targets};
use reviewtier::is_pull_task;
use rules::budget::{allowance_used_up, run_budget};
use store::atomic;
use tickets::waits_for_ticket;

use crate::admission::Ended;
use crate::support::{named, refuse_by_decomposition, stop_since};
use crate::{Runs, Stop, values};

/// A stopped run an actor resumes at the revision they saw, with the project's branch as its provider showed it now.
#[derive(Clone, Copy)]
struct Resumption<'a> {
    actor_id: &'a str,
    project_id: &'a str,
    run_id: &'a str,
    revision: f64,
    source: &'a ProbeResult,
}

/// What the tracker reconciliation does with the runs of a request it stopped, held or released.
#[async_trait]
impl tickets::RunControl for Runs {
    /// Stops this process's execution of a run whose cancellation is recorded; its grace counts from the record.
    async fn interrupt(&self, ctx: &Ctx, run_id: &str) -> Result<()> {
        let Some(execution) = self.running_work(run_id) else { return Ok(()) };
        let run = self.required_run(ctx, run_id).await?.value;
        if run.cancel_requested {
            execution.abort(Stop { since: stop_since(&run, self.now()) });
        }
        Ok(())
    }

    async fn resume_held(&self, ctx: &Ctx, run_id: &str) -> Result<()> {
        Runs::resume_held(self, ctx, run_id).await.map(drop)
    }
}

impl Runs {
    /// Records the cancellation asked for by an actor with current authority over the run (see
    /// [`run_authority`](Runs::run_authority)): the request owner for request work, an administrator for project preparation,
    /// and for model generation an administrator or designated domain expert who also owns its request, at the revision the
    /// actor saw.
    ///
    /// Queued work, work waiting for a free worker or for the user, and work waiting for an external result end at once and
    /// free their place. Running work stays running in stage `stopping` until it ends, or until it is marked as having an
    /// unconfirmed end 30 seconds after this record. Work whose end or usage is already unconfirmed (unknown) keeps that state,
    /// its place and its repository write reservation; cancelling it only records the request, so it can be neither resumed nor
    /// published nor replaced by new work until its end and usage are confirmed. Finished work cannot be cancelled
    /// (`conflict`). Work this record ends counts as finished once, here; running work counts when its execution stops. The
    /// answer is the run as stored.
    pub async fn cancel(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        run_id: &str,
        revision: f64,
    ) -> Result<Entry<Run>> {
        let context = &*self.context;
        let cancelling = context.write(ctx, actor_id, project_id, "run.cancelled", run_id, |ctx| async move {
            let current = self.required_run(&ctx, run_id).await?;
            let run = &current.value;
            ensure(run.project_id == project_id, Code::NotFound)?;
            self.run_authority(&ctx, actor_id, run).await?;
            ensure(run.revision == revision, Code::Conflict)?;
            ensure(!run_ended(run.status), Code::Conflict)?;
            // A stop the request's hold recorded becomes the person's own: the work no longer resumes with it.
            let is_unknown = run.status == RunStatus::Unknown;
            if is_unknown && run.cancel_requested && run.stopped_by_hold != Some(true) {
                return Ok(current);
            }
            let mut cancelled = cancellation_requested(&current, context.now());
            if run.status == RunStatus::Running {
                cancelled.set("status", RunStatus::Running.as_str()).set("stage", "stopping");
            } else if !is_unknown {
                cancelled.set("status", RunStatus::Cancelled.as_str()).set("stage", "cancelled");
            }
            self.put_run(&ctx, cancelled.with("updatedAt", self.now()), revision).await
        });
        let cancelled = cancelling.await?;
        if let Some(execution) = self.running_work(run_id) {
            execution.abort(Stop { since: stop_since(&cancelled.value, self.now()) });
        }
        // Work parked for a worker ends here too: its execution's stop adds its span, not a second end.
        self.observe_ends(from_ref(&cancelled));
        sync_review_targets(ctx, context, Some(project_id)).await?;
        Ok(cancelled)
    }

    /// Queues stopped work again under the resuming actor's current authority (see [`run_authority`](Runs::run_authority)),
    /// source version, basis and remaining allowance, at the revision the actor saw. The decomposition rules of admission
    /// apply as well (see [`enqueue`](Runs::enqueue)).
    ///
    /// Code work resumes only while its request is ready: work that returned the request to analysis or decision confirmation,
    /// for example by changing files outside the approved scope, waits until that confirmation makes the request ready again.
    /// Code work whose publication outcome is still unknown is not resumed (`outcome_unknown`): its changes stay as they were
    /// submitted until reading the provider settles that write. Work on a source version the branch has moved away from is
    /// refused with `conflict`, and a ready request then returns to confirmation against the current source, so it does not
    /// keep advertising work that can no longer run. Analysis resumes only once its baseline's model re-evaluation is no longer
    /// pending, as when it is first queued. Work whose end or usage is unconfirmed cannot be resumed. The answer is the run as
    /// stored.
    pub async fn resume(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        run_id: &str,
        revision: f64,
    ) -> Result<Entry<Run>> {
        let context = &*self.context;
        context.project(ctx, actor_id, project_id, Role::Contributor).await?;
        let target = self.required_run(ctx, run_id).await?.value;
        ensure(target.project_id == project_id, Code::NotFound)?;
        let project = self.run_authority(ctx, actor_id, &target).await?;
        ensure(ACTIVE_SOURCE_PROVIDERS.contains(&project.connection.provider), Code::NotReady)?;
        let source = &context.current_source(ctx, actor_id, project_id).await?;
        let resuming = self.queueing(ctx, actor_id, project_id, "run.resumed", run_id, |ctx| async move {
            let ended = Ended::default();
            let resumption = Resumption { actor_id, project_id, run_id, revision, source };
            let resumed = self.requeue(&ctx, resumption, &ended).await?;
            Ok((resumed, ended.into_runs()))
        });
        let refusal = match resuming.await {
            Ok(resumed) => return Ok(resumed),
            Err(refusal) => refusal,
        };
        let has_moved = target.kind != RunKind::Review && source.branch_sha != target.source_sha;
        if let Some(request_id) = named(&target.request_id)
            && has_moved
            && code_of(&refusal) == Code::Conflict
        {
            let confirming = atomic(&*context.store, ctx, |ctx| async move {
                context.check_control(&ctx).await?;
                self.confirm_premises(&ctx, request_id, actor_id, &source.branch_sha).await
            });
            confirming.await?;
        }
        Err(refusal)
    }

    /// Queues the stopped run again, inside the caller's transaction. None when analysis must first wait for its baseline's
    /// model re-evaluation, which may have been queued for it.
    async fn requeue(&self, ctx: &Ctx, resumption: Resumption<'_>, ended: &Ended) -> Result<Option<Entry<Run>>> {
        let Resumption { actor_id, project_id, run_id, revision, source } = resumption;
        let (context, store) = (&*self.context, &*self.context.store);
        let current = self.required_run(ctx, run_id).await?;
        let run = &current.value;
        ensure(run.project_id == project_id, Code::NotFound)?;
        // A pull request review or re-check is started again only by its review-tier processing.
        ensure(!is_pull_task(run.kind), Code::NotReady)?;
        if let Some(request_id) = named(&run.request_id) {
            self.check_resumable_request(ctx, run.kind, request_id).await?;
        }
        let project = self.run_authority(ctx, actor_id, run).await?;
        ensure_active(&project)?;
        ensure(run.revision == revision, Code::Conflict)?;
        let is_stopped = matches!(run.status, RunStatus::Cancelled | RunStatus::Failed | RunStatus::AwaitingUser);
        ensure(is_stopped, Code::NotReady)?;
        ensure(run.kind != RunKind::Ontology || project.ontology_enabled, Code::NotReady)?;
        if run.kind == RunKind::Change {
            self.check_settled_publications(ctx, run).await?;
        }
        self.check_allowance_free(ctx, run).await?;
        if run.kind != RunKind::Review {
            ensure(source.branch_sha == run.source_sha, Code::Conflict)?;
        }
        ensure(run.basis == context.run_basis(ctx, &project, run).await?, Code::Conflict)?;
        if run.kind == RunKind::Change {
            self.approvals.assert_frozen_decisions(ctx, run).await?;
        }
        if run.kind == RunKind::Analysis
            && let Some(baseline_id) = named(&project.baseline_id)
            && let Some(baseline) = stored::<Baseline>(ctx, store, baseline_id).await?
            && self.awaits_reevaluation(ctx, &project, &baseline.value, source, ended).await?
        {
            return Ok(None);
        }
        if let Some(review_id) = named(&run.review_id).filter(|_| run.kind == RunKind::Review) {
            self.requeue_review(ctx, actor_id, run, review_id).await?;
        }
        let mut resumed_by = run.resumed_by.clone();
        resumed_by.push(actor_id.to_owned());
        let queued = current
            .object()
            .clone()
            .with("actorId", actor_id)
            .with("resumedBy", resumed_by)
            .with("status", RunStatus::Queued.as_str())
            .with("stage", "queued")
            .with("reason", Value::Null)
            .with("cancelRequested", false)
            .with("cancelRequestedAt", Value::Null)
            .with("stoppedByHold", false)
            // Resumed work waits for an ordinary claim: a conductor still waiting for the stopped work's retry no longer
            // advances it, and the stop ended that run of consecutive infrastructure failures.
            .with("conductor", Value::Null)
            .with("retry", Value::Null)
            // An administrator's settlement concerned the end it settled, not the resumed execution; so did a template error,
            // and the resumed execution renders its instructions again.
            .with("settlement", Value::Null)
            .with("templateError", Value::Null)
            .with("updatedAt", self.now());
        self.put_run(ctx, queued, revision).await.map(Some)
    }

    /// Checks that the request still starts work of the kind: resuming starts execution again.
    async fn check_resumable_request(&self, ctx: &Ctx, kind: RunKind, request_id: &str) -> Result<()> {
        let store = &*self.context.store;
        let request = required::<WorkRequest>(ctx, store, request_id).await?.value;
        ensure(request.state != WorkRequestState::Cancelled, Code::Cancelled)?;
        // A replaced input revision cannot be resumed.
        if kind != RunKind::Review {
            ensure(successor_revision(ctx, store, &request).await?.is_none(), Code::Conflict)?;
        }
        ensure(kind != RunKind::Change || request.state == WorkRequestState::Ready, Code::NotReady)?;
        // Held work resumes when its ticket is back, through the hold's release.
        ensure(!waits_for_ticket(ctx, store, &request).await?, Code::NotReady)?;
        refuse_by_decomposition(ctx, &self.context, &request, kind, false).await
    }

    /// Fails with `outcome_unknown` while the outcome of a publication of the run is not known.
    pub(crate) async fn check_settled_publications(&self, ctx: &Ctx, run: &Run) -> Result<()> {
        let operations = listed::<Operation>(ctx, &*self.context.store, Some(&run.project_id)).await?;
        let is_unclear = |operation: &Operation| {
            operation.kind == OperationKind::Publish
                && operation.target_id == run.id
                && matches!(operation.state, OperationState::Sent | OperationState::Unknown)
        };
        ensure(!operations.iter().any(|operation| is_unclear(&operation.value)), Code::OutcomeUnknown)
    }

    /// Checks that the run's allowance leaves something to resume it with, and that no other run draws on it now.
    async fn check_allowance_free(&self, ctx: &Ctx, run: &Run) -> Result<()> {
        let runs = self.listed_runs(ctx, Some(&run.project_id)).await?;
        ensure(!allowance_used_up(values(&runs), run, self.now())?, Code::BudgetExhausted)?;
        let allowance = run_budget(run).id;
        let draws = |other: &Run| {
            other.id != run.id
                && run_budget(other).id == allowance
                && matches!(other.status, RunStatus::Queued | RunStatus::Running | RunStatus::Unknown)
        };
        ensure(!values(&runs).any(draws), Code::NotReady)
    }

    /// Queues the run's review again while the run is the one that produces it.
    async fn requeue_review(&self, ctx: &Ctx, actor_id: &str, run: &Run, review_id: &str) -> Result<()> {
        let store = &*self.context.store;
        let review = required::<Review>(ctx, store, review_id).await?;
        ensure_review_admission(ctx, &self.context, actor_id, &review.value).await?;
        let is_current = review.value.run_id.as_deref() == Some(&*run.id)
            && run.review_generation == Some(review.value.generation);
        ensure(is_current, Code::Conflict)?;
        let queued = review.object().clone().with("status", "queued").with("reason", Value::Null);
        put::<Review>(ctx, store, queued.with("updatedAt", self.now()), review.value.revision).await.map(drop)
    }

    /// Resumes a run its request's hold stopped, once the hold is released, under the authority of the person whose work it
    /// is. The usual resume checks apply: current authority, the same source version and basis and the remaining allowance, so
    /// the run continues with its rounds, active time, branch and pull request. Work that is not held, and a pull request task
    /// its pull request's processing admits again instead, answers None.
    pub async fn resume_held(&self, ctx: &Ctx, run_id: &str) -> Result<Option<Entry<Run>>> {
        let run = self.required_run(ctx, run_id).await?.value;
        if !is_held(&run) {
            return Ok(None);
        }
        let actor = self.context.user(ctx, &run.actor_id).await?;
        self.resume(ctx, &actor.id, &run.project_id, run_id, run.revision).await.map(Some)
    }

    /// Continues held work whose end was established only after its request's hold was released: the release found it still
    /// stopping or with its end unconfirmed, so it resumes now, as the release would have resumed it. Work that cannot resume
    /// now, or whose state cannot be read now, stays visible as held work for its owner, who may resume it.
    pub async fn continue_released(&self, ctx: &Ctx, run_id: &str) {
        if matches!(self.is_released(ctx, run_id).await, Ok(true)) {
            let _ = self.resume_held(ctx, run_id).await;
        }
    }

    /// Whether the run is held although its request waits for its ticket no longer.
    async fn is_released(&self, ctx: &Ctx, run_id: &str) -> Result<bool> {
        let Some(run) = self.stored_run(ctx, run_id).await? else { return Ok(false) };
        let Some(request_id) = named(&run.value.request_id).filter(|_| is_held(&run.value)) else {
            return Ok(false);
        };
        let store = &*self.context.store;
        let Some(request) = stored::<WorkRequest>(ctx, store, request_id).await? else { return Ok(false) };
        Ok(!waits_for_ticket(ctx, store, &request.value).await?)
    }

    /// Stops every execution this process runs for the project; each one's grace counts from its recorded cancellation, or
    /// from now.
    pub async fn interrupt_project(&self, ctx: &Ctx, project_id: &str) -> Result<()> {
        for (run_id, execution) in self.running_now() {
            let run = self.required_run(ctx, &run_id).await?.value;
            if run.project_id == project_id {
                execution.abort(Stop { since: stop_since(&run, self.now()) });
            }
        }
        Ok(())
    }
}

/// Whether the hold of the run's request stopped it, and its release resumes it.
fn is_held(run: &Run) -> bool {
    run.status == RunStatus::Cancelled && run.stage == "held" && !is_pull_task(run.kind)
}
