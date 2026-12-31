//! What a task is, what it answers, and the task that runs each operation in a worker process.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base::Result;
use cruntime::{
    DiscardHook, HookResult, Nullable, RuntimeError, RuntimeInput, RuntimeObservationPhase, RuntimeProbeReadiness,
    RuntimeResult,
};
use ctx::{Ctx, Settled};
use rt_process::watch::Watch;
use rt_process::{RuntimeFailure, TERMINATION_GRACE};
use serde::Serialize;

use crate::discard::discard;
use crate::round::{Round, Work};
use crate::{Launch, Order};

/// Runs the runtime's rounds and probes.
#[async_trait]
pub trait Task: Send + Sync {
    /// Answers the runtime's readiness from an actual native probe.
    async fn probe(&self, ctx: &Ctx) -> Result<RuntimeProbeReadiness>;

    /// Runs one round of the input.
    async fn run(&self, ctx: &Ctx, input: RuntimeInput, hooks: Arc<dyn RoundHooks>) -> Outcome;

    /// Removes the session's cached workspace after its `before_remove` hook, if there is one, in a round's isolation.
    /// Nothing is discarded when there is none or session storage is off; a task that keeps no workspaces never has one.
    async fn discard(&self, _ctx: &Ctx, _hook: Option<DiscardHook>) -> Result<DiscardResult> {
        Ok(DiscardResult::default())
    }
}

/// What a round tells its runtime as it runs.
#[async_trait]
pub trait RoundHooks: Send + Sync {
    /// Called only after the worker's actual native probe passed; answers the loopback model gateway's base URL. The
    /// model key is resolved outside the worker. A [`RuntimeFailure`] stops the round with its code, any other failure as
    /// `tool_unavailable`. The round may end meanwhile: the answer then reaches nobody.
    async fn ready(&self, ctx: &Ctx, readiness: RuntimeProbeReadiness) -> Result<String>;

    /// Called once the work actually started, with the worker's Unix time in milliseconds.
    fn started(&self, at: i64);

    /// Receives the step the running work reports; observation only.
    fn phase(&self, _phase: RuntimeObservationPhase) {}

    /// Where the work's model processes report their quiet time, and through which a stall order the conductor step sends
    /// stops them; the task never times a stall itself.
    fn watch(&self) -> Option<&Watch> {
        None
    }
}

/// How a round ended; the default is an end that was not proven. The result and the error hold only once `terminated`
/// proves that the worker and its group ended.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    pub result: Option<RuntimeResult>,
    pub error: Option<RuntimeError>,
    pub terminated: bool,
    /// The time the work actually ran, at least what the worker reported.
    pub active_ms: i64,
}

/// A cached workspace's removal: whether one was removed, and its `before_remove` hook's result when it ran one.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct DiscardResult {
    pub discarded: bool,
    pub hook: Option<HookResult>,
}

/// What a [`ProcessTask`] starts its workers as.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// The model the work uses.
    pub model: String,
    /// The isolation the worker builds.
    pub sandbox: rt_sandbox::sandbox::Options,
    /// The runtime worker's executable and its arguments.
    pub worker: Vec<String>,
    /// The session storage where one request's modifying workspace stays between its rounds; None means session storage
    /// is off.
    pub workspace_cache: Option<PathBuf>,
}

impl Options {
    /// The order that starts a worker's operation.
    pub(crate) fn launch<'a>(
        &'a self,
        input: Option<&'a RuntimeInput>,
        discard: Nullable<&'a DiscardHook>,
    ) -> Order<'a> {
        Order::Launch(Launch {
            input,
            model: &self.model,
            sandbox: &self.sandbox,
            workspace_cache: self.workspace_cache.as_deref(),
            discard,
        })
    }
}

/// How long the task waits for a worker. Only tests wait differently.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    /// From a worker's launch to the work's actual start.
    pub startup: Duration,
    /// For a stopped worker to end on its own before its group is killed.
    pub force_after: Duration,
    /// For a stopped worker before the round settles as unknown.
    pub termination: Duration,
    /// For the sandbox probe of a worker that removes a workspace.
    pub discard_probe: Duration,
}

impl Default for Timing {
    fn default() -> Timing {
        Timing {
            startup: Duration::from_secs(60),
            force_after: Duration::from_secs(20),
            termination: TERMINATION_GRACE,
            discard_probe: Duration::from_secs(60),
        }
    }
}

impl Timing {
    /// How long a removal may take: the worker's sandbox probe, the declared language tools' installation and the hook,
    /// each within the hook's time limit, then the termination grace.
    pub fn discard(&self, hook: Option<&DiscardHook>) -> Duration {
        let steps = hook.map_or(Duration::ZERO, |hook| {
            let limit = Duration::from_millis(hook.timeout_ms.max(0) as u64);
            if hook.tools.is_some() { limit * 2 } else { limit }
        });
        self.discard_probe + steps + self.termination
    }
}

/// Runs each round, probe and removal in its own worker process. HTTP never runs work; the task owns the process and its
/// private channel. An operation runs to its own end, whether or not its caller still waits.
pub struct ProcessTask {
    options: Arc<Options>,
    timing: Timing,
}

impl ProcessTask {
    pub fn new(options: Options) -> ProcessTask {
        ProcessTask::timed(options, Timing::default())
    }

    #[doc(hidden)]
    pub fn timed(options: Options, timing: Timing) -> ProcessTask {
        ProcessTask { options: Arc::new(options), timing }
    }

    async fn execute(&self, ctx: &Ctx, work: Option<Work>) -> (Outcome, Option<RuntimeProbeReadiness>) {
        let round = Round::run(ctx.clone(), self.options.clone(), self.timing, work);
        Settled::spawn(round).join().await
    }
}

#[async_trait]
impl Task for ProcessTask {
    /// Runs a worker that only probes its isolation. It fails with the worker's error code, or as `outcome_unknown` when
    /// the worker's end was not proven.
    async fn probe(&self, ctx: &Ctx) -> Result<RuntimeProbeReadiness> {
        let (outcome, readiness) = self.execute(ctx, None).await;
        match readiness {
            Some(readiness) if outcome.terminated && outcome.error.is_none() => Ok(readiness),
            _ => Err(RuntimeFailure(outcome.error.unwrap_or(RuntimeError::OutcomeUnknown)).into()),
        }
    }

    /// Runs one round in a worker. The end of the context asks the worker to stop; a round whose worker's end is not
    /// proven settles as `outcome_unknown`.
    async fn run(&self, ctx: &Ctx, input: RuntimeInput, hooks: Arc<dyn RoundHooks>) -> Outcome {
        self.execute(ctx, Some(Work { input, hooks })).await.0
    }

    /// Removes the cached workspace in a worker, after its hook. As for a round, the answer holds only once the worker
    /// and its group, the hook's included, ended; otherwise it fails as `outcome_unknown`.
    async fn discard(&self, ctx: &Ctx, hook: Option<DiscardHook>) -> Result<DiscardResult> {
        if self.options.workspace_cache.is_none() {
            return Ok(DiscardResult::default());
        }
        if let Some(ended) = ctx.ended() {
            return Err(RuntimeFailure(RuntimeError::Cancelled).caused_by(ended));
        }
        let limit = self.timing.discard(hook.as_ref());
        Settled::spawn(discard(ctx.clone(), self.options.clone(), hook, limit)).join().await
    }
}
