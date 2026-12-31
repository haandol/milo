//! The steps of a run's conductor: each continues the run where it stands, and only the latest one may write.

use std::sync::Arc;
use std::time::Duration;

use base::Result;
use cstore::{Run, RunKind, RunStatus};
use ctx::Ctx;
use domain::{Code, contended, ensure};
use jsjson::Value;
use platform::{LogKeys, random_uuid};
use ports::{ConductorPort, StepOutcome};
use records::Entry;
use rules::budget::ended_active_time;
use store::{atomic, guard, outside_step, within_step};
use tokio::time::timeout;

use crate::claims::Claimant;
use crate::dispatch::with_conductor;
use crate::execution::settled;
use crate::publication::{is_unpublished, unpublished_request};
use crate::support::{ExecutionStep, STEP_CHECK_MS, attachable, has_known_usage, new_conductor};
use crate::{Execution, Runs};

/// The stages of work asked to stop, or of a change run's phase, before an execution was sent: a step starts the work again
/// from the phase recorded on the run.
const RESTARTED_STAGES: [&str; 7] =
    ["preparing", "repairing", "stopping", "planning", "building", "evaluating", "replanning"];

/// Why work a step lost in the middle of recording an outcome waits for its owner.
pub(crate) const RESTART_REASON: &str = "프로세스 재시작 후 실제 실행 결과와 누적 사용을 확인해야 합니다.";

/// Why running work without recorded usage starts no round.
const USAGE_UNKNOWN_REASON: &str = "누적 사용 기록이 없어 실제 실행 결과와 사용량을 확인해야 합니다.";

/// What the first part of a step decided.
pub(crate) enum StepPlan {
    /// An execution to drive.
    Execute(ExecutionStep),
    /// The conductor's next move.
    Leave(StepOutcome),
}

impl StepPlan {
    /// The work starts, or starts again from the phase recorded on the run.
    fn start() -> StepPlan {
        StepPlan::Execute(ExecutionStep::default())
    }

    fn end() -> StepPlan {
        StepPlan::Leave(StepOutcome::End)
    }
}

/// One invocation of a conductor's step for a run.
#[derive(Clone, PartialEq)]
struct Invocation {
    run_id: String,
    conductor: String,
    step: String,
}

impl Invocation {
    /// Whether the run still names this conductor and this invocation of its step.
    fn holds(&self, run: &Run) -> bool {
        self.conducts(run) && run.conductor.get().is_some_and(|recorded| recorded.step.as_ref() == Some(&self.step))
    }

    fn conducts(&self, run: &Run) -> bool {
        run.conductor.get().is_some_and(|recorded| recorded.id == self.conductor)
    }
}

impl Runs {
    /// Records that a step left the run to the next one because its writes were lost to contention.
    pub(crate) fn log_contended(&self, run: &Run) {
        let keys = LogKeys {
            project_id: Some(&run.project_id),
            run_id: Some(&run.id),
            code: Some(Code::Conflict.as_str()),
            ..LogKeys::default()
        };
        self.context.log("run.write_contended", keys);
    }

    /// One step of the conductor for the run. Only the run's current conductor may advance it: every canonical write the step
    /// causes checks that inside its transaction, so a superseded conductor's late step neither starts work nor records an
    /// outcome.
    ///
    /// The step continues the run where it stands, under the same admission, allowance and termination rules as work executed
    /// in one process: claimed work starts; a round whose execution an earlier step started is followed to its result and
    /// accepted once; work that waited for a runtime session or a retry starts again from the same point. While it follows the
    /// work the step checks the run's admission and cancellation as [`tick`](Runs::tick) does.
    ///
    /// It ends without cancelling the work, which keeps running for the next step, as soon as the work answered that it runs on
    /// with nothing for the step to see through (see [`Lifecycle::glance`](ports::Lifecycle::glance)), and after `slice_ms` at
    /// the latest: only work that ends, stops, stalls or goes unanswered keeps the step following it. The state machine's wait
    /// between steps, which holds no compute, does the waiting; the next step looks at the run first, so a cancellation
    /// recorded meanwhile stops the work then. A run that is no longer this conductor's concern ends the conductor. A step
    /// whose writes were lost to contention leaves the run as it stands to the next step. One that recorded the end of its work
    /// as unconfirmed answers once that work was asked to stop, a few seconds later at most.
    ///
    /// The invocation takes the run in its own name first. A second invocation of the same step, started by a retried state
    /// machine task while this one still runs elsewhere, takes it over, and from then on only the later one may write: a round
    /// is never accepted twice and neither fails the work.
    pub async fn advance(&self, ctx: &Ctx, run_id: &str, conductor: &str, slice_ms: i64) -> Result<StepOutcome> {
        ensure(self.running_work(run_id).is_none(), Code::Conflict)?;
        let invocation =
            Invocation { run_id: run_id.to_owned(), conductor: conductor.to_owned(), step: random_uuid()? };
        let Some(run) = self.take_step(ctx, &invocation).await? else { return Ok(StepOutcome::End) };
        let step_ctx = self.fenced(ctx, &invocation)?;
        let plan = Box::pin(self.step_plan(&step_ctx, run_id, &run)).await;
        let step = match plan {
            Err(error) if contended(&error) => {
                self.log_contended(&run.value);
                return Ok(StepOutcome::Continue);
            }
            Err(error) => return Err(error),
            Ok(StepPlan::Leave(StepOutcome::End)) => return self.release_conductor(ctx, &invocation).await,
            Ok(StepPlan::Leave(outcome)) => return Ok(outcome),
            Ok(StepPlan::Execute(step)) => step,
        };
        let execution = Execution::new(&step_ctx);
        let outcome = match self.follow_step(ctx, &step_ctx, &invocation, &execution, step, slice_ms).await {
            Ok(failure) => self.outcome_after(ctx, &invocation, failure).await,
            Err(error) => Err(error),
        };
        // The run is recorded and released by now, and nothing of it waits for this.
        execution.stop_sent().await;
        outcome
    }

    /// Takes the run in the invocation's name; None when it is not the conductor's.
    async fn take_step(&self, ctx: &Ctx, invocation: &Invocation) -> Result<Option<Entry<Run>>> {
        let transaction = atomic(&*self.context.store, ctx, |ctx| async move {
            let current = self.stored_run(&ctx, &invocation.run_id).await?;
            let Some(current) = current.filter(|current| invocation.conducts(&current.value)) else {
                return Ok(None);
            };
            let taken = with_conductor(&current, "step", &invocation.step);
            self.put_run(&ctx, taken, current.value.revision).await.map(Some)
        });
        transaction.await
    }

    /// The context whose every write first checks, inside its transaction, that the run is still the invocation's.
    fn fenced(&self, ctx: &Ctx, invocation: &Invocation) -> Result<Ctx> {
        let (runs, invocation) = (self.owned().ok_or(Code::InternalError)?, invocation.clone());
        let is_current = guard(move |ctx| {
            let (runs, invocation) = (runs.clone(), invocation.clone());
            async move {
                let current = runs.stored_run(&ctx, &invocation.run_id).await?;
                ensure(current.is_some_and(|current| invocation.holds(&current.value)), Code::Conflict)
            }
        });
        Ok(within_step(ctx, is_current))
    }

    /// Executes the step and follows it until it ends or detaches, and answers how it failed. The execution is a task of its
    /// own: when the run cannot be read any more, it detaches and ends by itself.
    async fn follow_step(
        &self,
        ctx: &Ctx,
        step_ctx: &Ctx,
        invocation: &Invocation,
        execution: &Arc<Execution>,
        step: ExecutionStep,
        slice_ms: i64,
    ) -> Result<Result<()>> {
        let run_id = &*invocation.run_id;
        let (following, detach) = ctx.without_cancel().with_cancel();
        let slice = Duration::from_millis(slice_ms.max(0).unsigned_abs());
        let step = ExecutionStep { detach: Some(following.with_timeout(slice)), glance: true, ..step };
        let runs = self.owned().ok_or(Code::InternalError)?;
        self.register(run_id, execution.clone());
        let mut work = tokio::spawn({
            let (ctx, run_id, execution) = (step_ctx.clone(), run_id.to_owned(), execution.clone());
            async move { runs.execute(&ctx, &run_id, &execution, step).await }
        });
        let followed = async {
            // The first check comes at once, so a cancellation recorded between steps stops the work now.
            loop {
                let current = self.stored_run(ctx, run_id).await?;
                let Some(current) = current.filter(|current| invocation.holds(&current.value)) else {
                    detach.cancel();
                    return Ok(settled((&mut work).await));
                };
                self.stop_unadmitted(ctx, &current, execution).await;
                // Only the wait ends here; the work goes on.
                if let Ok(ended) = timeout(Duration::from_millis(STEP_CHECK_MS), &mut work).await {
                    return Ok(settled(ended));
                }
            }
        };
        let followed = followed.await;
        self.unregister(run_id, execution);
        followed
    }

    /// The conductor's next move after its step's execution.
    async fn outcome_after(&self, ctx: &Ctx, invocation: &Invocation, failure: Result<()>) -> Result<StepOutcome> {
        let after = self.stored_run(ctx, &invocation.run_id).await?;
        // A later invocation of the same step took over: whatever this one answers, that one continues the run.
        if after.as_ref().is_some_and(|after| invocation.conducts(&after.value) && !invocation.holds(&after.value))
        {
            return Ok(StepOutcome::Continue);
        }
        match (failure, &after) {
            (Err(error), Some(after)) if contended(&error) => {
                self.log_contended(&after.value);
                if is_unpublished(&after.value) {
                    return Ok(StepOutcome::Continue);
                }
            }
            (failure, _) => failure?,
        }
        let Some(after) = after.map(|after| after.value).filter(|after| invocation.conducts(after)) else {
            return Ok(StepOutcome::End);
        };
        match (after.status, &*after.stage, after.retry.get()) {
            (RunStatus::Running, ..) | (RunStatus::Queued, "worker_waiting", _) => Ok(StepOutcome::Continue),
            (RunStatus::Queued, "retry_waiting", Some(retry)) => {
                Ok(StepOutcome::Wait { until: retry.due_at as i64 })
            }
            _ => self.release_conductor(ctx, invocation).await,
        }
    }

    /// Decides, inside the step's check, how the step continues the run as its invocation took it.
    pub(crate) async fn step_plan(&self, ctx: &Ctx, run_id: &str, run: &Entry<Run>) -> Result<StepPlan> {
        let value = &run.value;
        match (value.status, &*value.stage, value.retry.get()) {
            (RunStatus::Queued, "worker_waiting", _) => {
                self.resume_waiting(ctx, run_id).await?;
                Ok(StepPlan::start())
            }
            (RunStatus::Queued, "retry_waiting", Some(retry)) => self.retry_plan(ctx, run, retry.due_at).await,
            (RunStatus::Running, ..) => self.running_plan(ctx, run_id, value).await,
            _ => {
                // Its earlier step recorded the change as completed and ended before the publication left an outcome.
                if is_unpublished(value) {
                    self.publish_change(ctx, run_id, run).await?;
                }
                Ok(StepPlan::end())
            }
        }
    }

    /// Takes work that waited for a runtime session, and kept its place meanwhile, back into running state.
    async fn resume_waiting(&self, ctx: &Ctx, run_id: &str) -> Result<()> {
        let transaction = atomic(&*self.context.store, ctx, |ctx| async move {
            let current = self.required_run(&ctx, run_id).await?;
            let is_waiting = current.value.status == RunStatus::Queued && current.value.stage == "worker_waiting";
            ensure(is_waiting, Code::Conflict)?;
            let now = self.now();
            let running = current
                .object()
                .clone()
                .with("status", RunStatus::Running.as_str())
                .with("stage", "preparing")
                .with("activeSince", now)
                .with("workId", Value::Null)
                .with("updatedAt", now);
            self.put_run(&ctx, running, current.value.revision).await.map(drop)
        });
        transaction.await
    }

    /// How a retry goes on once it is due. Its ticket is read again first, as before every start (see
    /// [`RunFollower::before_retry`](crate::RunFollower::before_retry)): one that closed or left the work states meanwhile
    /// stops or holds the work, which the claim then honours, and a read that fails starts nothing — the retry waits for its
    /// next attempt, as Symphony schedules a retry whose refresh failed again.
    async fn retry_plan(&self, ctx: &Ctx, run: &Entry<Run>, due_at: f64) -> Result<StepPlan> {
        let wait = |until: f64| StepPlan::Leave(StepOutcome::Wait { until: until as i64 });
        if due_at > self.now() {
            return Ok(wait(due_at));
        }
        if let Some(follower) = self.follower()
            && !follower.before_retry(ctx, &run.value).await?
        {
            let postponed = self.postpone_retry(ctx, &run.value.id).await?;
            return Ok(postponed.map_or_else(StepPlan::end, wait));
        }
        let has_claimed = self.claim_queued(ctx, Claimant::OwnConductor(run), None).await?;
        Ok(if has_claimed { StepPlan::start() } else { StepPlan::end() })
    }

    async fn running_plan(&self, ctx: &Ctx, run_id: &str, run: &Run) -> Result<StepPlan> {
        // Running work whose usage is not on record keeps its place unconfirmed instead of starting a new round.
        if !has_known_usage(run) {
            self.change_run(ctx, run_id, |current| {
                let unknown = current
                    .object()
                    .clone()
                    .with("status", RunStatus::Unknown.as_str())
                    .with("stage", "usage_unknown")
                    .with("reason", USAGE_UNKNOWN_REASON)
                    .with("activeSince", Value::Null);
                Some(unknown.with("updatedAt", self.now()))
            })
            .await?;
            return Ok(StepPlan::end());
        }
        if let Some(work_id) = attachable(run) {
            let step = ExecutionStep { is_resuming: true, attach: Some(work_id.to_owned()), ..Default::default() };
            return Ok(StepPlan::Execute(step));
        }
        // Asked to stop before an execution was sent: the work ends as its cancellation or hold says. A change run's plan,
        // build and evaluation each start from the phase recorded on the run.
        if RESTARTED_STAGES.contains(&&*run.stage) {
            return Ok(StepPlan::start());
        }
        // The round began and counted itself, but its execution was never sent: it starts again as the same round.
        if run.stage == run.kind.as_str() {
            self.change_run(ctx, run_id, |current| {
                let rounds = current.value.rounds;
                let is_counted = current.value.kind == RunKind::Change && rounds > 0.0;
                let again = current
                    .object()
                    .clone()
                    .with("rounds", if is_counted { rounds - 1.0 } else { rounds })
                    .with("stage", "preparing");
                Some(again.with("updatedAt", self.now()))
            })
            .await?;
            return Ok(StepPlan::start());
        }
        // Anything else is a step lost in the middle of recording an outcome, such as a round that began without being counted
        // as sent; its owner decides how to continue.
        self.change_run(ctx, run_id, |current| {
            let now = self.now();
            let interrupted = ended_active_time(current.object().clone(), &current.value, now)
                .with("status", RunStatus::AwaitingUser.as_str())
                .with("stage", "interrupted")
                .with("reason", RESTART_REASON);
            Some(interrupted.with("updatedAt", now))
        })
        .await?;
        Ok(StepPlan::end())
    }

    /// Hands the run from its conductor to a new one, which continues it where it stands; the old one's later steps do
    /// nothing. Nothing happens when the conductor no longer advances the run.
    ///
    /// Running work that has to stop is not handed over — a new conductor would stop it only at its first step, while the next
    /// step of the conductor that still follows it stops it sooner — and the answer is then false.
    pub async fn handover(
        &self,
        ctx: &Ctx,
        run_id: &str,
        conductor: &str,
        conductors: &dyn ConductorPort,
    ) -> Result<bool> {
        let run = self.stored_run(ctx, run_id).await?.map(|run| run.value);
        let is_conducted = |run: &&Run| run.conductor.get().is_some_and(|recorded| recorded.id == conductor);
        if let Some(run) = run.as_ref().filter(is_conducted)
            && self.must_stop(ctx, run).await
        {
            return Ok(false);
        }
        self.reassign(ctx, conductors, run_id, conductor, |_| true).await?;
        Ok(true)
    }

    /// Replaces, in one transaction, the run's conductor `expected`: with a new conductor, which is then started, when
    /// `continues` holds for the run as it stands, and otherwise with none. Answers the run as it stands afterwards; nothing
    /// happens, and the answer is None, when the run no longer names `expected`.
    pub(crate) async fn reassign(
        &self,
        ctx: &Ctx,
        conductors: &dyn ConductorPort,
        run_id: &str,
        expected: &str,
        continues: impl Fn(&Run) -> bool + Send + Sync,
    ) -> Result<Option<Entry<Run>>> {
        let continues = &continues;
        let transaction = atomic(&*self.context.store, ctx, |ctx| async move {
            let current = self.stored_run(&ctx, run_id).await?;
            let is_expected = |run: &Run| run.conductor.get().is_some_and(|recorded| recorded.id == expected);
            let Some(current) = current.filter(|current| is_expected(&current.value)) else { return Ok(None) };
            let conductor = if continues(&current.value) { Some(new_conductor(self.now())?) } else { None };
            let next = current.object().clone().with("conductor", Value::or_null(conductor));
            self.put_run(&ctx, next.with("updatedAt", self.now()), current.value.revision).await.map(Some)
        });
        let Some(next) = transaction.await? else { return Ok(None) };
        if let Some(conductor) = next.value.conductor.get() {
            self.start_conductor(ctx, conductors, run_id, &conductor.id).await?;
        }
        self.stored_run(ctx, run_id).await
    }

    /// Ends the conductor: the run no longer names it, so a later claim records a new one. A completed change that is still
    /// to be published goes on naming it, so the dispatcher replaces it once the request's hold ended. Nothing happens when
    /// another conductor, or a later invocation of the same step, advances the run by now.
    async fn release_conductor(&self, ctx: &Ctx, invocation: &Invocation) -> Result<StepOutcome> {
        self.change_run(&outside_step(ctx), &invocation.run_id, |current| {
            let released = || current.object().clone().with("conductor", Value::Null).with("updatedAt", self.now());
            let is_over = invocation.holds(&current.value) && unpublished_request(&current.value).is_none();
            is_over.then(released)
        })
        .await?;
        Ok(StepOutcome::End)
    }
}
