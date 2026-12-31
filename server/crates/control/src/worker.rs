//! The resident controller of a local installation.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use base::{Result, err};
use config::Options;
use control_loop::{ControllerTimes, ControllerWork, Status, WorkerController};
use ctx::Ctx;
use domain::{Code, code_of, fail};
use persistence::Environment;
use runtime_client::AgentCoreRunner;
use services::Services;
use telemetry::Component;

use crate::flight::{Flight, fly};
use crate::jobs::{Admission, Jobs};
use crate::recovery::recovered;
use crate::times::TERMINATION_GRACE_MS;

/// What the worker drives.
#[async_trait]
pub trait WorkerParts: Send + Sync {
    async fn recover_runs(&self, ctx: &Ctx) -> Result<()>;
    async fn recover_jobs(&self, ctx: &Ctx) -> Result<()>;
    async fn tick_runs(&self, ctx: &Ctx) -> Result<()>;
    async fn tick_jobs(&self, ctx: &Ctx) -> Result<()>;
    /// A pass of the control loop.
    async fn reconcile(&self, ctx: &Ctx) -> Result<()>;
    async fn close_runs(&self, ctx: &Ctx) -> Result<()>;
    async fn close_jobs(&self, ctx: &Ctx) -> Result<()>;
    async fn close_runner(&self);
}

struct Parts {
    services: Arc<Services>,
    jobs: Arc<Jobs>,
    runner: Arc<AgentCoreRunner>,
}

#[async_trait]
impl WorkerParts for Parts {
    async fn recover_runs(&self, ctx: &Ctx) -> Result<()> {
        self.services.runs.recover(ctx).await
    }

    async fn recover_jobs(&self, ctx: &Ctx) -> Result<()> {
        self.jobs.recover(ctx).await
    }

    async fn tick_runs(&self, ctx: &Ctx) -> Result<()> {
        self.services.runs.tick(ctx).await
    }

    async fn tick_jobs(&self, ctx: &Ctx) -> Result<()> {
        self.jobs.tick(ctx, Admission::All).await
    }

    async fn reconcile(&self, ctx: &Ctx) -> Result<()> {
        self.services.reconcile(ctx).await
    }

    async fn close_runs(&self, ctx: &Ctx) -> Result<()> {
        self.services.runs.close(ctx).await
    }

    async fn close_jobs(&self, ctx: &Ctx) -> Result<()> {
        self.jobs.close(ctx, Duration::from_millis(TERMINATION_GRACE_MS as u64)).await
    }

    async fn close_runner(&self) {
        self.runner.close().await;
    }
}

/// The worker's work under its controller's lease: it recovers what an ended process left, and each tick admits runs and
/// jobs and starts a pass of the control loop unless one runs. That pass runs beside the ticks, because a remote
/// classification may take minutes and must block neither admission nor the checks for a cancellation. A failed one fails
/// the next tick.
pub struct WorkerWork {
    parts: Arc<dyn WorkerParts>,
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    reconciling: Option<Flight<()>>,
    /// Why a pass of the control loop failed.
    failure: Option<Code>,
    is_closing: bool,
}

fn locked(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

impl WorkerWork {
    #[doc(hidden)]
    pub fn new(parts: Arc<dyn WorkerParts>) -> WorkerWork {
        WorkerWork { parts, state: Arc::default() }
    }

    fn start_reconciling(&self, ctx: &Ctx) {
        // The pass takes itself out again once it ended, which waits for this lock.
        let mut state = locked(&self.state);
        if state.reconciling.is_some() {
            return;
        }
        let (parts, ended, ctx) = (self.parts.clone(), self.state.clone(), ctx.without_cancel());
        state.reconciling = Some(fly(async move {
            let reconciled = recovered(parts.reconcile(&ctx)).await;
            let mut state = locked(&ended);
            if let Err(error) = reconciled {
                state.failure = Some(code_of(&error));
            }
            state.reconciling = None;
        }));
    }
}

#[async_trait]
impl ControllerWork for WorkerWork {
    async fn recover(&self, ctx: &Ctx) -> Result<()> {
        self.parts.recover_runs(ctx).await?;
        self.parts.recover_jobs(ctx).await
    }

    async fn tick(&self, ctx: &Ctx) -> Result<()> {
        {
            let state = locked(&self.state);
            if let Some(code) = state.failure {
                return fail(code);
            }
            if state.is_closing {
                return Ok(());
            }
        }
        self.parts.tick_runs(ctx).await?;
        self.parts.tick_jobs(ctx).await?;
        self.start_reconciling(ctx);
        Ok(())
    }

    async fn stop(&self, _: &Ctx) -> Result<()> {
        self.parts.close_runner().await;
        Ok(())
    }

    /// Waits for the executions of the runs, the jobs and the pass of the control loop under way, whichever of them fail.
    async fn close(&self, ctx: &Ctx) -> Result<()> {
        let reconciling = {
            let mut state = locked(&self.state);
            state.is_closing = true;
            state.reconciling.clone()
        };
        let _ = tokio::join!(
            recovered(self.parts.close_runs(ctx)),
            recovered(self.parts.close_jobs(ctx)),
            futures::future::OptionFuture::from(reconciling),
        );
        Ok(())
    }
}

/// A running worker.
pub struct Worker(Arc<WorkerController>);

impl Worker {
    /// Starts the resident controller of a local installation: one leased process that executes admitted work and the
    /// periodic pass of the control loop. It does the dispatcher's work and stops for good on a lost lease or a failed
    /// step.
    ///
    /// On AWS nothing resident runs, so in production it is `not_ready`. The cause of any other failure stays out of the
    /// error: it may hold a detail of the environment or of a provider.
    pub async fn start(ctx: &Ctx, environment: &Environment) -> Result<Worker> {
        if environment.get("MILO_ENVIRONMENT") == Some("production") {
            return fail(Code::NotReady);
        }
        let not_started = || err!("worker initialization failed");
        let options = Options { is_controller: true, ..Options::new(Component::Dispatcher) };
        let platform = config::load(ctx, environment, options).await.map_err(|_| not_started())?;
        let jobs = Jobs::new(platform.services.clone());
        let parts = Parts { services: platform.services, jobs, runner: platform.runner };
        let work = Arc::new(WorkerWork::new(Arc::new(parts)));
        let worker = Worker(WorkerController::new(platform.store, work, ControllerTimes::default()));
        if worker.0.wake().await != Status::Running {
            worker.close().await;
            return Err(not_started());
        }
        Ok(worker)
    }

    /// Whether the controller stopped for good.
    pub fn is_stopped(&self) -> bool {
        self.0.status() == Status::Stopped
    }

    /// Stops the controller and waits until its work is settled.
    pub async fn close(&self) {
        self.0.close().await;
    }
}
