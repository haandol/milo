//! One execution of a run in this process: it works the run's rounds, stops them within their termination grace, and records
//! how they ended.

use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use base::{Error, Result};
use cstore::{Run, RunStatus};
use ctx::{Canceled, Ctx};
use domain::{Code, code_of, contended, ensure, fail};
use futures::FutureExt;
use platform::Panicked;
use ports::{ModelCallRound, Unsupported, WorkDetached};
use records::Entry;
use reviewtier::is_pull_task;
use rules::budget::ended_active_time;
use store::{guard, within_narrower_step};
use tokio::sync::Mutex as AsyncMutex;
use tokio::task::{JoinError, JoinHandle};
use tokio::time::timeout;

use crate::allowance_timer::AllowanceTimer;
use crate::observation::observe;
use crate::publication::is_publishable;
use crate::steps::StepPlan;
use crate::stops::GRACE_MS;
use crate::support::{ExecutionStep, InfrastructureRetry, is_requeued};
use crate::{Execution, ExecutionEnd, Runs, Stop};

/// How often a step makes a write again that lost every attempt to contention (see [`uncontended`]) before it leaves the
/// write to a later step.
const CONTENDED_TRIES: u32 = 5;

/// The wait after the first contended try; it doubles with every further one.
const CONTENDED_WAIT: Duration = Duration::from_millis(200);

/// The wait before a process no conductor steps for goes on with contended work.
const CONTENDED_PAUSE: Duration = Duration::from_secs(1);

/// How long the stop of work whose end was recorded as unconfirmed is waited for before its step answers. A step's process
/// may be frozen as soon as the step answers, and a cancellation that was not sent by then never is, while the execution goes
/// on using tokens. Sending one takes a few reads and one call.
const LATE_STOP_WAIT: Duration = Duration::from_secs(5);

/// One execution segment of a run: what its rounds, the runner's callbacks and the execution that waits for them share.
pub(crate) struct Segment {
    pub runs: Arc<Runs>,
    /// The context of the segment's canonical writes, which are refused once the run no longer waits for it.
    pub ctx: Ctx,
    pub run_id: String,
    pub execution: Arc<Execution>,
    pub step: ExecutionStep,
    pub timer: AllowanceTimer,
    /// The model calls the runner reported for rounds whose outcome is not recorded yet.
    trace: Mutex<Vec<ModelCallRound>>,
    is_unaccepted: AtomicBool,
    is_waited_for: Arc<AtomicBool>,
    /// What the cancellation of the execution an earlier step started answered; held while it is asked for.
    is_end_confirmed: AsyncMutex<Option<bool>>,
}

impl Segment {
    pub(crate) fn report(&self, round: ModelCallRound) {
        self.trace.lock().unwrap_or_else(PoisonError::into_inner).push(round);
    }

    fn take_reported(&self) -> Vec<ModelCallRound> {
        std::mem::take(&mut *self.trace.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Hands the model calls reported so far to their agent traces.
    pub(crate) async fn trace_reported(&self, ctx: &Ctx) {
        self.runs.trace_rounds(ctx, &self.run_id, self.take_reported()).await;
    }

    /// Marks that a round whose admission or source no longer held when the model returned, or that crossed its isolation,
    /// stays failure evidence only: the run's changes are never published.
    pub(crate) fn refuse_publication(&self) {
        self.is_unaccepted.store(true, Ordering::SeqCst);
    }

    /// The segment's context, ended when the execution is asked to stop: what the runner and a pull request task's executor
    /// work under.
    pub(crate) fn signalled(&self) -> Ctx {
        self.ctx.without_cancel().linked(&self.execution.signal)
    }

    /// Cancels the execution that an earlier step started for the segment's round, once, and answers whether its end is
    /// confirmed; None without one, or with a runner that cannot. What it left of model calls is reported to the segment.
    async fn cancel_followed(self: &Arc<Self>) -> Option<Result<bool>> {
        let (work_id, runner) = self.step.attach.as_deref().zip(self.runs.context.runner.as_deref())?;
        // The rounds and `stop_unwaited` may both come here: the later one takes the answer to the earlier one's request.
        let mut answered = self.is_end_confirmed.lock().await;
        if let Some(is_confirmed) = *answered {
            return Some(Ok(is_confirmed));
        }
        let segment = self.clone();
        let collected = Arc::new(move |round, _: Option<&str>| segment.report(round));
        let cancelled = runner.cancel(&self.ctx, work_id, collected).await;
        *answered = cancelled.as_ref().ok().copied();
        Some(cancelled).filter(|cancelled| !cancelled.as_ref().is_err_and(Error::has::<Unsupported>))
    }

    /// How rounds that were asked to stop failed: as cancelled when only the stop ended them. They may have failed before the
    /// runner was asked to follow the execution of an earlier step, as the reads of a pull request task do once it has to
    /// stop, so that execution is cancelled here; its outcome is unknown when its end cannot be confirmed.
    async fn stopped(self: &Arc<Self>, failure: Error) -> Error {
        let is_settled = is_left(&failure) || code_of(&failure) == Code::OutcomeUnknown;
        // Once the run no longer waits for the rounds, the execution is cancelled without them (see `stop_unwaited`).
        if is_settled || !self.execution.is_aborted() || !self.is_waited_for.load(Ordering::SeqCst) {
            return failure;
        }
        match self.cancel_followed().await {
            None | Some(Ok(true)) if failure.has::<Canceled>() => Code::Cancelled.error(),
            None | Some(Ok(true)) => failure,
            Some(Ok(false) | Err(_)) => Code::OutcomeUnknown.error(),
        }
    }
}

/// How the run stood when its segment began.
struct Beginning {
    run: Run,
    /// When the segment began: when the run was claimed, which may be an earlier step's claim.
    at: f64,
}

impl Runs {
    /// Executes a run in this process. A result write the store fences stops the process's admission altogether, leaving the
    /// run's durable running state to the next owner's recovery.
    #[doc(hidden)]
    pub fn spawn(&self, run_id: &str, step: ExecutionStep) {
        if let Some(spawn) = self.seams.get().and_then(|seams| seams.spawn.as_ref()) {
            return spawn(run_id, step);
        }
        self.spawn_from(run_id, Some(step));
    }

    /// Continues a run in this process from its stored state, as a conductor's next step continues it.
    pub(crate) fn spawn_from_stored(&self, run_id: &str) {
        self.spawn_from(run_id, None);
    }

    fn spawn_from(&self, run_id: &str, step: Option<ExecutionStep>) {
        let Some(runs) = self.owned() else { return };
        let (ctx, run_id) = (Ctx::background(), run_id.to_owned());
        let execution = Execution::new(&ctx);
        self.register(&run_id, execution.clone());
        tokio::spawn(async move {
            let work = AssertUnwindSafe(runs.execute_through(&ctx, &run_id, &execution, step));
            if let Err(error) = work.catch_unwind().await.unwrap_or_else(|_| Err(Panicked.into())) {
                runs.stop_admitting(code_of(&error).error());
            }
            execution.stop_sent().await;
            runs.unregister(&run_id, &execution);
        });
    }

    /// Executes a run in a process no conductor steps for, from its stored state without a step. Work left as it stands by a
    /// write lost to contention (see [`execute`](Runs::execute)) goes on from there too.
    async fn execute_through(
        &self,
        ctx: &Ctx,
        run_id: &str,
        execution: &Arc<Execution>,
        mut step: Option<ExecutionStep>,
    ) -> Result<()> {
        loop {
            let plan = match step.take() {
                Some(step) => Ok(StepPlan::Execute(step)),
                None => self.stored_plan(ctx, run_id).await,
            };
            let ended = match plan {
                Ok(StepPlan::Execute(step)) => self.execute(ctx, run_id, execution, step).await,
                Ok(StepPlan::Leave(_)) => Ok(()),
                Err(error) => Err(error),
            };
            if !ended.as_ref().is_err_and(contended) {
                return ended;
            }
            tokio::time::sleep(CONTENDED_PAUSE).await;
        }
    }

    /// How the run goes on from its stored state.
    async fn stored_plan(&self, ctx: &Ctx, run_id: &str) -> Result<StepPlan> {
        let run = self.required_run(ctx, run_id).await?;
        Box::pin(self.step_plan(ctx, run_id, &run)).await
    }

    /// Executes the run's rounds until its outcome is recorded. Only the execution the run still waits for writes: once its
    /// outcome is decided, a late result of its rounds changes nothing of the run.
    ///
    /// The termination grace: work asked to stop — cancelled, out of active-time allowance, no longer admitted, or its project
    /// interrupted — has [`TERMINATION_GRACE_MS`](domain::TERMINATION_GRACE_MS) to end, counted from the recorded
    /// cancellation or the allowance's end when there is one (the [`Stop`] cause of the execution's signal) and otherwise from
    /// the stop request. Work that has not ended by then is recorded as having an unconfirmed end (unknown in
    /// `termination_unknown`): its process may still be executing or writing, so it keeps its place and its repository write
    /// reservation, nothing of it is published, and it can be neither resumed nor replaced until its end is confirmed. Once the
    /// grace ended, a result the execution still returns writes nothing.
    ///
    /// A canonical write lost to contention is never the work's failure: this answers it (see [`contended`]) and leaves the run
    /// as it stands, for a later step to go on from there — following an execution that was sent to the same result, starting
    /// one that was not, or publishing a completed change.
    #[doc(hidden)]
    pub async fn execute(
        &self,
        ctx: &Ctx,
        run_id: &str,
        execution: &Arc<Execution>,
        step: ExecutionStep,
    ) -> Result<()> {
        let now = self.now();
        let run = self.required_run(ctx, run_id).await?.value;
        let begins = [run.active_since, run.conductor.get().map(|conductor| conductor.since)];
        let beginning = Beginning { at: begins.into_iter().flatten().fold(now, js::min), run };

        // The run waits for this execution only until its outcome is decided here. Once the grace ends with the end
        // unconfirmed, a write the execution still makes is refused (conflict): not while the end is unconfirmed, nor after it
        // was established and a resumed claim works the run.
        let is_waited_for = Arc::new(AtomicBool::new(true));
        let is_current = guard({
            let is_waited_for = is_waited_for.clone();
            move |_| {
                let is_waited_for = is_waited_for.load(Ordering::SeqCst);
                async move { ensure(is_waited_for, Code::Conflict) }
            }
        });
        let runs = self.owned().ok_or(Code::InternalError)?;
        let segment = Arc::new(Segment {
            ctx: within_narrower_step(ctx, is_current),
            run_id: run_id.to_owned(),
            execution: execution.clone(),
            step,
            timer: AllowanceTimer::new(runs.clone(), execution.clone()),
            trace: Mutex::default(),
            is_unaccepted: AtomicBool::new(false),
            is_waited_for,
            is_end_confirmed: AsyncMutex::default(),
            runs,
        });
        segment.timer.arm(ctx, &beginning.run).await?;
        let mut rounds = tokio::spawn({
            let segment = segment.clone();
            async move {
                match segment.runs.execute_rounds(&segment).await {
                    Err(failure) => Err(segment.stopped(failure).await),
                    ended => ended,
                }
            }
        });
        let answer = self.answer_within_grace(execution, &beginning.run, &mut rounds).await;
        segment.is_waited_for.store(false, Ordering::SeqCst);
        let is_unwaited = answer.is_none();
        let answer = answer.unwrap_or_else(|| fail(Code::OutcomeUnknown));
        let recorded = self.settle_segment(ctx, &segment, &beginning, answer).await;
        if is_unwaited {
            execution.sends_stop(tokio::spawn(stop_unwaited(ctx.clone(), segment, rounds)));
        }
        recorded
    }

    /// Waits for the rounds to answer: once they were asked to stop, no longer than their termination grace (None), after
    /// which their outcome is unknown. Only the wait ends then; the rounds go on to their own end.
    async fn answer_within_grace(
        &self,
        execution: &Execution,
        run: &Run,
        rounds: &mut JoinHandle<Result<()>>,
    ) -> Option<Result<()>> {
        if let Ok(ended) = execution.signal.run(&mut *rounds).await {
            return Some(settled(ended));
        }
        let left = self.grace_start(execution, run) + GRACE_MS - self.now();
        if left <= 0.0 {
            return None;
        }
        timeout(Duration::from_millis(left.ceil() as u64), rounds).await.ok().map(settled)
    }

    /// When the termination grace of an execution just asked to stop began.
    fn grace_start(&self, execution: &Execution, run: &Run) -> f64 {
        let cause = execution.signal.cause();
        let stop = cause.as_ref().and_then(|cause| cause.find::<Stop>());
        let since = stop.map_or_else(|| self.now(), |stop| stop.since);
        // A stop first judged only after its grace was over — every notice of it was lost, and the next tick judged it — has 30
        // seconds from that judgement, the deadline the dispatcher handed the work to this conductor by (see
        // `Runs::judge_stops`), so the work is still stopped rather than marked unconfirmed at once.
        let judged = run.stop_judged.get();
        let late = judged.filter(|judged| (judged.stop - since).abs() < 1.0 && judged.at > since + GRACE_MS);
        late.map_or(since, |judged| judged.at)
    }

    /// Records the outcome of a segment whose rounds answered, and tells who follows the run.
    async fn settle_segment(
        &self,
        ctx: &Ctx,
        segment: &Segment,
        beginning: &Beginning,
        answer: Result<()>,
    ) -> Result<()> {
        let failure = answer.err();
        let contention = failure.as_ref().filter(|failure| contended(failure));
        let is_left = failure.as_ref().is_some_and(is_left);
        let recorded = match &failure {
            Some(failure) if !is_left => self.record_failure(ctx, &segment.run_id, failure).await,
            _ => Ok(false),
        };
        segment.timer.clear();
        if !is_left {
            self.close_active_time(ctx, &segment.run_id).await?;
        }
        let is_ended_before = recorded?;
        // The last round's outcome is recorded by now, accepted, preserved or failed with the run, and so is a pull request
        // task's. A round whose outcome contention left unrecorded is reported by the step that follows it.
        if contention.is_none() {
            segment.trace_reported(ctx).await;
        }
        let last = self.required_run(ctx, &segment.run_id).await?;
        // A first round this execution recorded is observed by this step, whether the run ended, was requeued meanwhile or the
        // step detached from a later round, so a later step or claim never has to count it.
        let is_first_recorded = beginning.run.attempts.is_empty() && !last.value.attempts.is_empty();
        if is_left {
            if is_first_recorded {
                let started = Some(beginning.at);
                let end = ExecutionEnd { started, earlier_rounds: 0.0, ended: false, first_end: false };
                self.observe_end(&last.value, end);
            }
            return contention.cloned().map_or(Ok(()), Err);
        }
        self.observe_segment(ctx, beginning, &last, is_first_recorded, is_ended_before).await;
        self.follow_outcome(ctx, segment, &last).await
    }

    /// Records how a segment failed: as a retry for later, or as the run's end. Answers whether an earlier write had already
    /// ended the run.
    async fn record_failure(&self, ctx: &Ctx, run_id: &str, failure: &Error) -> Result<bool> {
        if let Some(retry) = failure.find::<InfrastructureRetry>()
            && self.schedule_retry(ctx, run_id, *retry).await?
        {
            return Ok(false);
        }
        uncontended(ctx, || self.record_failed_end(ctx, run_id, failure)).await
    }

    /// Ends the active time of a run whose outcome left it open. Outcomes record their active time themselves. Running work
    /// here is either a later claim's after someone resumed it, or work whose outcome could not be written and is left to a
    /// later step or restart recovery.
    async fn close_active_time(&self, ctx: &Ctx, run_id: &str) -> Result<()> {
        let closed = self.change_run(ctx, run_id, |run| {
            let is_open = is_requeued(&run.value) || run.value.status == RunStatus::Running;
            if is_open || run.value.active_since.is_none() {
                return None;
            }
            let now = self.now();
            Some(ended_active_time(run.object().clone(), &run.value, now).with("updatedAt", now))
        });
        closed.await.map(drop)
    }

    /// Logs and observes where a segment left its run.
    async fn observe_segment(
        &self,
        ctx: &Ctx,
        beginning: &Beginning,
        last: &Entry<Run>,
        is_first_recorded: bool,
        is_ended_before: bool,
    ) {
        let is_ended = is_settled(&last.value);
        if is_ended {
            self.log_end(ctx, last).await;
        }
        if !is_ended && !is_first_recorded {
            return;
        }
        // The dispatcher recorded the end of this very segment as unconfirmed, and sent its span, while this step still
        // followed the work under its conductor: the step's own end of the segment then sends no second span.
        let spanned = last.value.segment_spanned.get().filter(|spanned| !spanned.is_empty());
        let conductor = beginning.run.conductor.get().map(|conductor| &conductor.id);
        let is_spanned_before = spanned.is_some() && spanned == conductor;
        let end = ExecutionEnd {
            started: (!is_spanned_before).then_some(beginning.at),
            earlier_rounds: beginning.run.attempts.len() as f64,
            ended: is_ended,
            first_end: is_ended && !is_ended_before,
        };
        self.observe_end(&last.value, end);
    }

    /// Continues what waits for the segment's recorded outcome, and publishes an ended change.
    async fn follow_outcome(&self, ctx: &Ctx, segment: &Segment, last: &Entry<Run>) -> Result<()> {
        let run = &last.value;
        if is_settled(run) {
            // Held work whose hold was released while it was still stopping continues now.
            if run.stage == "held" {
                self.continue_released(ctx, &run.id).await;
            }
            if let Some(follower) = self.follower() {
                // The next reconciliation pass follows the recorded outcome from the run: tier processing records a re-check
                // and a review, and the landing publishes a CI repair round or leaves it to people. A conflict-resolution round
                // whose follow-up was lost is resolved again by a new round.
                if is_pull_task(run.kind) {
                    observe(follower.pull_task_ended(ctx, run)).await;
                }
                // The comparison reads every replay's recorded outcome again on its next advance.
                if run.benchmark.is_some() {
                    observe(follower.benchmark_ended(ctx, run)).await;
                }
            }
        }
        // Work stopped on a conflict, such as a moved branch, keeps its changes as evidence on the run: its fixed inputs no
        // longer match the project, so even a draft would present an outdated basis. The same holds for a round that was not
        // accepted because its admission no longer held, or that crossed its isolation. A benchmark replay never publishes; its
        // outcome is recorded by the comparison it belongs to.
        if is_publishable(run) && !segment.is_unaccepted.load(Ordering::SeqCst) {
            return self.publish_change(ctx, &run.id, last).await;
        }
        Ok(())
    }
}

/// Whether the failure leaves the work as it stands for the next step: the step detached from it, or a write was lost to
/// contention.
fn is_left(failure: &Error) -> bool {
    contended(failure) || failure.has::<WorkDetached>()
}

/// Whether the run neither runs nor waits for a claim of its own: it ended, or waits for a person or a result.
fn is_settled(run: &Run) -> bool {
    !is_requeued(run) && run.status != RunStatus::Running
}

/// Stops the work of rounds the run no longer waits for: the execution they follow is cancelled whether or not they ever
/// reach it, and one they started is left to its own cancellation. Nothing of it changes the run any more; its model calls are
/// traced. This ends within [`LATE_STOP_WAIT`]. A cancellation that takes longer goes on, and what it still reports is traced
/// once it ends, for as long as this process runs.
async fn stop_unwaited(ctx: Ctx, segment: Arc<Segment>, rounds: JoinHandle<Result<()>>) {
    let mut stopping = tokio::spawn({
        let segment = segment.clone();
        async move {
            segment.cancel_followed().await;
            let _ = rounds.await;
        }
    });
    let is_stopped = timeout(LATE_STOP_WAIT, &mut stopping).await.is_ok();
    segment.trace_reported(&ctx).await;
    if !is_stopped {
        // On Lambda the step's context ends with its answer.
        let ctx = ctx.without_cancel();
        tokio::spawn(async move {
            let _ = stopping.await;
            segment.trace_reported(&ctx).await;
        });
    }
}

/// How an execution's task ended; a panic of the work is its failure.
pub(crate) fn settled(ended: std::result::Result<Result<()>, JoinError>) -> Result<()> {
    ended.unwrap_or_else(|_| Err(Panicked.into()))
}

/// Runs the operation, again after a wait while a canonical write it makes is lost to contention, up to [`CONTENDED_TRIES`]
/// times. Nothing of a lost write was stored and an external write is made under its receipt, so running the operation again
/// repeats nothing. Its last failure may still be contention.
pub(crate) async fn uncontended<T, Fut>(ctx: &Ctx, operation: impl Fn() -> Fut) -> Result<T>
where
    Fut: Future<Output = Result<T>>,
{
    let mut wait = CONTENDED_WAIT;
    for _ in 1..CONTENDED_TRIES {
        let answer = operation().await;
        if !answer.as_ref().is_err_and(contended) || ctx.sleep(wait).await.is_err() {
            return answer;
        }
        wait *= 2;
    }
    operation().await
}
