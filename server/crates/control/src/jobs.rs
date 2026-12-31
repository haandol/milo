//! The control jobs: the long remote and model operations a request asked for, which only a worker or a dispatcher pass
//! runs, at most [`PROCESS_SLOTS`] at a time in one process.
//!
//! - A job's actor is authorized again before the job runs.
//! - Its outcome lands only on the running record this process claimed. An outcome the process cannot confirm, because it
//!   closed before the job ended or the store stopped admitting, is recorded as unknown, never as done.
//! - A rubric validation records its progress on its job and continues in a later pass. No other job is ever run again.

mod actions;
mod close;
mod run;
mod standing;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use base::{Error, Result};
use cstore::{ControlAction, ControlJob, ControlJobState};
use ctx::{CancelGuard, Ctx};
use domain::{Code, code_of};
use futures::future::join_all;
use platform::Context;
use records::{Entry, listed, put, required};
use services::Services;
use store::atomic;

use crate::flight::{Flight, fly};
pub use crate::jobs::actions::JobActions;
use crate::recovery::recovered;

/// How many jobs one process runs at a time. The runner bounds the executions of all work together.
pub const PROCESS_SLOTS: usize = 2;

/// Which queued jobs a tick admits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admission {
    All,
    /// Only those that can continue in a later pass, for a pass that must hand over in time. The others stay queued for a
    /// pass of their own (see [`own_pass_waits`]).
    Detachable,
}

/// The control jobs of one process.
pub struct Jobs {
    context: Arc<Context>,
    actions: Arc<dyn JobActions>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    active: HashMap<String, Active>,
    /// The jobs whose outcome this process cannot confirm, as it last knew them.
    uncertain: HashMap<String, Arc<Entry<ControlJob>>>,
    /// The running validations that recovery left to this process to continue.
    resumed: HashSet<String>,
    is_stopping: bool,
    is_recovering: bool,
    ticking: Option<Flight<()>>,
    closing: Option<Flight<Result<(), Code>>>,
    /// Why this process admits no more jobs.
    failure: Option<Code>,
}

/// A job this process runs.
struct Active {
    job: Arc<ActiveJob>,
    finished: Flight<()>,
}

struct ActiveJob {
    /// The job as this process last wrote it.
    record: Mutex<Arc<Entry<ControlJob>>>,
    /// Whether this process let the job go: nothing it still answers is recorded.
    is_abandoned: AtomicBool,
    /// Ends this process's part of a job that can continue in a later pass.
    detach: Ctx,
    stop: CancelGuard,
}

impl ActiveJob {
    fn new(claimed: Arc<Entry<ControlJob>>) -> ActiveJob {
        let (detach, stop) = Ctx::background().with_cancel();
        ActiveJob { record: Mutex::new(claimed), is_abandoned: AtomicBool::new(false), detach, stop }
    }

    fn record(&self) -> Arc<Entry<ControlJob>> {
        self.record.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn set_record(&self, record: Entry<ControlJob>) {
        *self.record.lock().unwrap_or_else(PoisonError::into_inner) = Arc::new(record);
    }

    fn is_abandoned(&self) -> bool {
        self.is_abandoned.load(Ordering::SeqCst)
    }

    fn abandon(&self) {
        self.is_abandoned.store(true, Ordering::SeqCst);
    }
}

impl State {
    /// Stops this process's admission for good.
    fn fail(&mut self, error: &Error) {
        self.failure.get_or_insert(code_of(error));
        self.is_stopping = true;
    }

    fn is_full(&self) -> bool {
        self.active.len() >= PROCESS_SLOTS
    }

    fn admits(&self, job: &ControlJob, admission: Admission) -> bool {
        match job.state {
            ControlJobState::Queued => admission == Admission::All || is_detachable(job.action),
            ControlJobState::Running => self.resumed.contains(&job.id) && !self.active.contains_key(&job.id),
            _ => false,
        }
    }
}

/// Whether a process may let the job go to continue in a later pass. Only a validation goes by that signal.
fn is_detachable(action: ControlAction) -> bool {
    action == ControlAction::PolicyValidate
}

/// Whether a queued job waits that only a pass of its own runs, which is any job but a validation, whichever process holds
/// the work beside the ticks now.
#[doc(hidden)]
pub async fn own_pass_waits(ctx: &Ctx, context: &Context) -> Result<bool> {
    let jobs = listed::<ControlJob>(ctx, &*context.store, None).await?;
    let waits = |job: &ControlJob| job.state == ControlJobState::Queued && !is_detachable(job.action);
    Ok(jobs.iter().any(|job| waits(&job.value)))
}

impl Jobs {
    /// The jobs of the services. Nothing runs before the first [`tick`](Self::tick).
    pub fn new(services: Arc<Services>) -> Arc<Jobs> {
        Jobs::with_actions(services.context.clone(), services)
    }

    #[doc(hidden)]
    pub fn with_actions(context: Arc<Context>, actions: Arc<dyn JobActions>) -> Arc<Jobs> {
        Arc::new(Jobs { context, actions, state: Mutex::default() })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn is_stopping(&self) -> bool {
        self.state().is_stopping
    }

    fn outcome(&self) -> Result<()> {
        self.state().failure.map_or(Ok(()), |code| Err(code.into()))
    }

    /// Admits queued jobs while this process has a free slot, and continues the validations recovery left to it. It answers
    /// once each admitted job started. A tick while one runs waits for that one. A failure stops this process's admission
    /// for good, and every later tick answers it.
    pub async fn tick(self: &Arc<Self>, ctx: &Ctx, admission: Admission) -> Result<()> {
        let ticking = {
            let mut state = self.state();
            if let Some(code) = state.failure {
                return Err(code.into());
            }
            if state.is_stopping || state.is_recovering {
                return Ok(());
            }
            let tick = || fly(self.clone().run_tick(ctx.clone(), admission));
            state.ticking.get_or_insert_with(tick).clone()
        };
        ticking.await;
        self.outcome()
    }

    async fn run_tick(self: Arc<Self>, ctx: Ctx, admission: Admission) {
        let admitted = recovered(self.admit(&ctx, admission)).await;
        let mut state = self.state();
        if let Err(error) = admitted {
            state.fail(&error);
        }
        state.ticking = None;
    }

    async fn admit(self: &Arc<Self>, ctx: &Ctx, admission: Admission) -> Result<()> {
        if self.state().is_full() {
            return Ok(());
        }
        let jobs = listed::<ControlJob>(ctx, &*self.context.store, None).await?;
        let mut waiting: Vec<_> = {
            let state = self.state();
            jobs.into_iter().map(|job| job.value).filter(|job| state.admits(job, admission)).collect()
        };
        waiting.sort_by(|a, b| a.created_at.total_cmp(&b.created_at));
        for job in waiting {
            {
                let state = self.state();
                if state.is_stopping || state.is_full() {
                    break;
                }
            }
            let claimed = self.claim(ctx, &job.id).await?;
            self.state().resumed.remove(&job.id);
            let Some(claimed) = claimed.map(Arc::new) else { continue };
            if self.is_stopping() {
                self.state().uncertain.insert(job.id, claimed.clone());
                self.mark_unknown(ctx, &claimed).await?;
            } else {
                self.start(ctx, claimed);
            }
        }
        Ok(())
    }

    /// The job as this process runs it: a queued one marked running, and a validation an earlier pass left running with the
    /// progress it recorded. None for a job another process took or once this one stops.
    async fn claim(&self, ctx: &Ctx, id: &str) -> Result<Option<Entry<ControlJob>>> {
        let store = &*self.context.store;
        let claiming = atomic(store, ctx, |ctx| async move {
            if self.is_stopping() {
                return Ok(None);
            }
            let job = required::<ControlJob>(&ctx, store, id).await?;
            let is_resumed = self.state().resumed.contains(id);
            if job.value.state == ControlJobState::Running && is_resumed {
                return Ok(Some(job));
            }
            if self.is_stopping() || job.value.state != ControlJobState::Queued {
                return Ok(None);
            }
            let now = self.context.now();
            let running = job.object().clone().with("state", ControlJobState::Running.as_str());
            let running = running.with("startedAt", now).with("updatedAt", now);
            put(&ctx, store, running, job.value.revision).await.map(Some)
        });
        claiming.await
    }

    fn start(self: &Arc<Self>, ctx: &Ctx, claimed: Arc<Entry<ControlJob>>) {
        let id = claimed.value.id.clone();
        let job = Arc::new(ActiveJob::new(claimed.clone()));
        // The task takes itself out again once it ended, which waits for this lock.
        let mut state = self.state();
        let finished = fly(self.clone().run(ctx.without_cancel(), job.clone(), claimed));
        state.active.insert(id, Active { job, finished });
    }

    /// Whether no job of this process runs now.
    pub fn is_quiet(&self) -> bool {
        self.state().active.is_empty()
    }

    /// Waits until every job this process runs ended, and answers the failure that stopped its admission.
    pub async fn idle(&self) -> Result<()> {
        self.drain().await;
        self.outcome()
    }

    async fn drain(&self) {
        loop {
            let running: Vec<_> = self.state().active.values().map(|active| active.finished.clone()).collect();
            if running.is_empty() {
                return;
            }
            join_all(running).await;
        }
    }

    /// Ends this process's part of every job that can continue later, such as a validation following a review, and waits
    /// until every job ended: the others run to their end.
    pub async fn detach(&self) {
        self.stop_all();
        self.drain().await;
    }

    /// Ends this process's part of every job that can continue later, and waits only for those. Their progress is kept for
    /// the next process, and the other jobs go on.
    pub async fn hand_over(&self) {
        self.stop_all();
        let is_detached = |active: &&Active| is_detachable(active.job.record().value.action);
        let detached: Vec<_> = {
            let state = self.state();
            state.active.values().filter(is_detached).map(|active| active.finished.clone()).collect()
        };
        join_all(detached).await;
    }

    fn stop_all(&self) {
        for active in self.state().active.values() {
            active.job.stop.cancel();
        }
    }

    /// Prepares this process to run the jobs an ended one left. It never runs an interrupted operation again, nor overwrites
    /// an outcome recorded meanwhile, so each job left running is recorded as unknown. Only a validation with recorded
    /// progress is left to continue: its judged cases stay judged, and the review it started is followed, never started
    /// again.
    ///
    /// It refuses (`not_ready`) while this process runs a job or a tick.
    pub async fn recover(&self, ctx: &Ctx) -> Result<()> {
        {
            let mut state = self.state();
            if !state.active.is_empty() || state.ticking.is_some() || state.is_recovering {
                return Err(Code::NotReady.into());
            }
            state.is_recovering = true;
        }
        let recovering = recovered(self.recover_running(ctx)).await;
        self.state().is_recovering = false;
        recovering
    }

    async fn recover_running(&self, ctx: &Ctx) -> Result<()> {
        for job in listed::<ControlJob>(ctx, &*self.context.store, None).await? {
            if job.value.state != ControlJobState::Running {
                continue;
            }
            if job.value.progress.get().is_some() {
                self.state().resumed.insert(job.value.id);
            } else {
                self.mark_unknown(ctx, &job).await?;
            }
        }
        Ok(())
    }
}
