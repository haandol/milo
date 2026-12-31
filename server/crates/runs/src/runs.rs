//! The service: what this process runs, who follows the runs, and how the records of runs are read and written.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};

use async_trait::async_trait;
use base::{Error, Result};
use cstore::{Run, RunStatus};
use ctx::{CancelGuard, Ctx};
use domain::Code;
use jsjson::Object;
use platform::Context;
use ports::{ModelCallRound, WorkResult};
use projects::DecisionApprovals;
use pull_tasks::{PullTaskExecutor, PullTaskOutcome};
use records::Entry;
use review::sync_review_targets;
use runs_results::CandidateResults;
use store::atomic;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::snapshot_cache::SnapshotCache;
use crate::support::ExecutionStep;

/// What follows what becomes of a run. Each receives the run as stored when it is told and, unless it says otherwise, does
/// nothing by default.
#[async_trait]
pub trait RunFollower: Send + Sync {
    /// Publishes a change run whose work ended with changes.
    async fn change_ended(&self, _ctx: &Ctx, _run: &Run) -> Result<()> {
        Ok(())
    }

    /// Records a benchmark replay's outcome in its comparison once it ended, whatever the outcome.
    async fn benchmark_ended(&self, _ctx: &Ctx, _run: &Run) -> Result<()> {
        Ok(())
    }

    /// Continues review-tier processing once a pull request task ended, whatever its outcome.
    async fn pull_task_ended(&self, _ctx: &Ctx, _run: &Run) -> Result<()> {
        Ok(())
    }

    /// Starts or continues the benchmark comparison that an improvement request's evaluation is. A follower that has none
    /// answers `not_ready`, which ends the run.
    async fn evaluate_improvement(&self, _ctx: &Ctx, _run_id: &str) -> Result<()> {
        domain::fail(Code::NotReady)
    }

    /// Reads the ticket of a due retry its conductor is about to claim again and applies its state; false when the read
    /// failed.
    async fn before_retry(&self, _ctx: &Ctx, _run: &Run) -> Result<bool> {
        Ok(true)
    }

    /// Observes where a run's execution stopped. Observation only: it never fails the run.
    fn execution_ended(&self, _run: &Run, _end: ExecutionEnd) {}

    /// Receives the model calls of each execution a run's work made, from a workflow round, a pull request task or an
    /// improvement batch, once the round's outcome is recorded, for the round's agent trace.
    async fn round_recorded(&self, _ctx: &Ctx, _run: &Run, _round: ModelCallRound) -> Result<()> {
        Ok(())
    }

    /// Receives a review round of no run, a rubric validation's case review, whose output a call collected without
    /// following it, for its validation's agent trace.
    async fn review_collected(&self, _ctx: &Ctx, _round: ModelCallRound) -> Result<()> {
        Ok(())
    }
}

/// Where a run's execution stopped.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ExecutionEnd {
    /// When this execution segment began, an earlier step's claim included; None for a run that ended without executing
    /// again.
    pub started: Option<f64>,
    /// How many rounds the run had when the observing step began.
    pub earlier_rounds: f64,
    /// Whether the run ended or waits: false when it was requeued meanwhile or the step detached after recording the
    /// first round.
    pub ended: bool,
    /// Whether this write ended the run: false when an earlier one already did and counted that end.
    pub first_end: bool,
}

/// A project's runs: their admission, claim, steps, execution, stops and recovery.
///
/// Its public methods are what other features, the routes and the control service call. Work a call started is awaited to
/// its end by that call or by [`idle`](Runs::idle); a call given up between a write and the next leaves the run to the
/// next step or dispatcher pass.
pub struct Runs {
    pub(crate) context: Arc<Context>,
    pub(crate) approvals: Arc<DecisionApprovals>,
    pub(crate) candidates: CandidateResults,
    /// The service itself, for the executions it starts.
    this: Weak<Runs>,
    process: Mutex<Process>,
    /// Serializes the judgements of stops in this process (see [`Runs::judge_stops`]).
    pub(crate) judging: tokio::sync::Mutex<()>,
    /// The source snapshots this process read, for the steps that follow a running round.
    pub(crate) snapshots: SnapshotCache,
    follower: OnceLock<Weak<dyn RunFollower>>,
    executor: OnceLock<Arc<dyn PullTaskExecutor>>,
    #[doc(hidden)]
    pub seams: OnceLock<Seams>,
}

/// What this process executes and whether it still admits work.
#[derive(Default)]
struct Process {
    running: HashMap<String, Arc<Execution>>,
    is_stopping: bool,
    failure: Option<Error>,
}

/// What a test replaces to compare with a recorded execution: its order of members, and the spawn of an execution.
#[doc(hidden)]
#[derive(Default)]
pub struct Seams {
    /// Starts a run's execution in this process.
    pub spawn: Option<Box<dyn Fn(&str, ExecutionStep) + Send + Sync>>,
    /// A runner's work result as the object the candidate results read.
    pub result_object: Option<Box<dyn Fn(&WorkResult) -> Object + Send + Sync>>,
    /// A pull request task's answer as the object set over its run.
    pub pull_task_object: Option<Box<dyn Fn(&PullTaskOutcome) -> Object + Send + Sync>>,
}

/// One execution of a run in this process.
#[doc(hidden)]
pub struct Execution {
    /// Ends when the execution is asked to stop; its cause is a [`Stop`](crate::Stop) that says when the termination grace
    /// began, or none.
    pub(crate) signal: Ctx,
    guard: CancelGuard,
    is_done: watch::Sender<bool>,
    /// The stop of work whose end was recorded as unconfirmed.
    late_stop: Mutex<Option<JoinHandle<()>>>,
}

impl Execution {
    /// An execution whose signal has the context's values, but not its cancellation.
    pub fn new(ctx: &Ctx) -> Arc<Execution> {
        let (signal, guard) = ctx.without_cancel().with_cancel();
        Arc::new(Execution { signal, guard, is_done: watch::Sender::new(false), late_stop: Mutex::default() })
    }

    /// Asks the execution to stop; the first cause it is given stays.
    pub fn abort(&self, cause: impl Into<Error>) {
        self.guard.cancel_because(cause);
    }

    /// Asks the execution to stop without saying since when: its termination grace counts from now.
    pub(crate) fn cancel(&self) {
        self.guard.cancel();
    }

    pub fn is_aborted(&self) -> bool {
        self.signal.is_ended()
    }

    /// The execution's end is recorded as unconfirmed, and its work is being stopped by this task.
    pub(crate) fn sends_stop(&self, stop: JoinHandle<()>) {
        *self.late_stop.lock().unwrap_or_else(PoisonError::into_inner) = Some(stop);
    }

    /// Waits until such work was asked to stop, for as long as that may take; at once when there is none.
    pub(crate) async fn stop_sent(&self) {
        let stop = self.late_stop.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(stop) = stop {
            let _ = stop.await;
        }
    }

    pub(crate) fn finish(&self) {
        self.is_done.send_replace(true);
    }

    async fn done(&self) {
        // The sender lives as long as this borrow, so the wait only ends with the value.
        let _ = self.is_done.subscribe().wait_for(|is_done| *is_done).await;
    }
}

impl Runs {
    pub fn new(context: Arc<Context>, approvals: Arc<DecisionApprovals>) -> Arc<Runs> {
        Arc::new_cyclic(|this| Runs {
            candidates: CandidateResults::new(context.clone(), approvals.clone()),
            context,
            approvals,
            this: this.clone(),
            process: Mutex::default(),
            judging: tokio::sync::Mutex::new(()),
            snapshots: SnapshotCache::default(),
            follower: OnceLock::new(),
            executor: OnceLock::new(),
            seams: OnceLock::new(),
        })
    }

    /// Tells the follower what becomes of every run from now on; only the first follower is kept. The runs do not keep it
    /// alive: whoever connects the services holds it.
    pub fn follow(&self, follower: Weak<dyn RunFollower>) {
        self.follower.get_or_init(|| follower);
    }

    pub(crate) fn follower(&self) -> Option<Arc<dyn RunFollower>> {
        self.follower.get()?.upgrade()
    }

    /// Has the executor run admitted pull request tasks; only the first one is kept. Without one they fail with `not_ready`.
    pub fn run_pull_tasks_with(&self, executor: Arc<dyn PullTaskExecutor>) {
        self.executor.get_or_init(|| executor);
    }

    pub(crate) fn executor(&self) -> Option<&Arc<dyn PullTaskExecutor>> {
        self.executor.get()
    }

    /// The service as an owned handle, which a spawned execution keeps; None while the last one is being dropped.
    pub(crate) fn owned(&self) -> Option<Arc<Runs>> {
        self.this.upgrade()
    }

    fn process(&self) -> MutexGuard<'_, Process> {
        self.process.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits until no execution of this process runs, answers the failure that stopped its admission, and then lets
    /// review targets follow their runs.
    pub async fn idle(&self, ctx: &Ctx) -> Result<()> {
        loop {
            let waiting: Vec<_> = self.process().running.values().cloned().collect();
            if waiting.is_empty() {
                break;
            }
            for execution in waiting {
                execution.done().await;
            }
        }
        self.ensure_admitting()?;
        sync_review_targets(ctx, &self.context, None).await
    }

    /// Stops this process's admission, asks every execution it runs to stop and waits for them (see
    /// [`idle`](Runs::idle)).
    pub async fn close(&self, ctx: &Ctx) -> Result<()> {
        {
            let mut process = self.process();
            process.is_stopping = true;
            for execution in process.running.values() {
                execution.cancel();
            }
        }
        self.idle(ctx).await
    }

    /// Fails with the failure that stopped this process's admission, when one did.
    #[doc(hidden)]
    pub fn ensure_admitting(&self) -> Result<()> {
        self.process().failure.clone().map_or(Ok(()), Err)
    }

    /// Whether this process admits no more work.
    pub(crate) fn is_stopping(&self) -> bool {
        self.process().is_stopping
    }

    /// Stops this process's admission because of a failure that leaves an execution's outcome unclear; the first one
    /// stays.
    pub(crate) fn stop_admitting(&self, failure: Error) {
        let mut process = self.process();
        process.is_stopping = true;
        process.failure.get_or_insert(failure);
    }

    /// The execution of the run this process runs.
    #[doc(hidden)]
    pub fn running_work(&self, run_id: &str) -> Option<Arc<Execution>> {
        self.process().running.get(run_id).cloned()
    }

    /// The executions this process runs now with their runs, in no particular order.
    pub(crate) fn running_now(&self) -> Vec<(String, Arc<Execution>)> {
        self.process().running.iter().map(|(run_id, execution)| (run_id.clone(), execution.clone())).collect()
    }

    /// Makes the execution the one this process runs for the run.
    #[doc(hidden)]
    pub fn register(&self, run_id: &str, execution: Arc<Execution>) {
        self.process().running.insert(run_id.to_owned(), execution);
    }

    /// Forgets the run's execution, which ended.
    pub(crate) fn unregister(&self, run_id: &str, execution: &Arc<Execution>) {
        let mut process = self.process();
        if process.running.get(run_id).is_some_and(|current| Arc::ptr_eq(current, execution)) {
            process.running.remove(run_id);
        }
        drop(process);
        execution.finish();
    }

    /// The context's clock as a record holds it.
    pub(crate) fn now(&self) -> f64 {
        self.context.now() as f64
    }

    pub(crate) async fn required_run(&self, ctx: &Ctx, id: &str) -> Result<Entry<Run>> {
        records::required(ctx, &*self.context.store, id).await
    }

    pub(crate) async fn stored_run(&self, ctx: &Ctx, id: &str) -> Result<Option<Entry<Run>>> {
        records::stored(ctx, &*self.context.store, id).await
    }

    /// Writes the run at the expected revision and answers it as stored.
    pub(crate) async fn put_run(&self, ctx: &Ctx, run: Object, expected: f64) -> Result<Entry<Run>> {
        records::put(ctx, &*self.context.store, run, expected).await
    }

    /// Writes what `change` makes of the run as it stands, in one transaction, and answers it as stored; None when it makes
    /// nothing of it.
    pub(crate) async fn change_run(
        &self,
        ctx: &Ctx,
        id: &str,
        change: impl Fn(&Entry<Run>) -> Option<Object> + Send + Sync,
    ) -> Result<Option<Entry<Run>>> {
        let change = &change;
        let transaction = atomic(&*self.context.store, ctx, |ctx| async move {
            let current = self.required_run(&ctx, id).await?;
            match change(&current) {
                Some(next) => self.put_run(&ctx, next, current.value.revision).await.map(Some),
                None => Ok(None),
            }
        });
        transaction.await
    }

    /// The project's runs, every project's for None, in the store's order.
    pub(crate) async fn listed_runs(&self, ctx: &Ctx, project_id: Option<&str>) -> Result<Vec<Entry<Run>>> {
        records::listed(ctx, &*self.context.store, project_id).await
    }
}

/// The contract values of runs, in order.
pub(crate) fn values(runs: &[Entry<Run>]) -> impl Iterator<Item = &Run> + Clone {
    runs.iter().map(|run| &run.value)
}

/// The statuses of work that has not ended: it may still be claimed, run or resumed.
pub(crate) fn is_active(status: RunStatus) -> bool {
    use RunStatus::{AwaitingExternal, AwaitingUser, Queued, Running, Unknown};
    matches!(status, Queued | Running | AwaitingUser | AwaitingExternal | Unknown)
}
