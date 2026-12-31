//! Admits a round, bounds it and cleans up after it.

use std::fs::{DirBuilder, Permissions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use cruntime::{
    Kind, RuntimeCheckResult, RuntimeError, RuntimeInput, RuntimeObservationPhase, RuntimeProbeReadiness,
    RuntimeReviewResult, RuntimeWorkInput, RuntimeWorkResult,
};
use ctx::Ctx;
use rt_egress::Network;
use rt_process::RuntimeFailure;
use rt_process::watch::Watch;
use rt_sandbox::sandbox::CodexIsolation;
use serde::Serialize;
use tempfile::TempDir;
use tokio::time::{Instant, sleep};
use tokio_util::task::AbortOnDropHandle;

use crate::round::{Round, milliseconds};

/// Where the runtime image places the runner's ontology candidate validator, `packages/runner/assets/ontology-check.mjs`
/// of the source tree.
pub const IMAGE_ONTOLOGY_VALIDATOR: &str = "/opt/milo/packages/runner/assets/ontology-check.mjs";

/// What a [`Runner`] works with. It is made only inside the task process, after the actual sandbox probe whose readiness
/// it carries.
pub struct Options {
    pub isolation: Arc<dyn CodexIsolation>,
    pub readiness: RuntimeProbeReadiness,
    pub model: String,
    /// The loopback model gateway's base URL.
    pub gateway_url: String,
    /// Replaces the hooks' egress proxy resolution and connection; None is the system's.
    pub network: Option<Arc<dyn Network>>,
    /// The session storage that keeps one request's modifying workspace between its rounds; None means session storage is
    /// off.
    pub workspace_cache: Option<PathBuf>,
    /// The time limit of a factory definition's check that declares none; None is
    /// [`crate::DEFAULT_CHECK_TIMEOUT`].
    pub verification_check_timeout: Option<Duration>,
    /// The host path of the ontology candidate validator script (the runner's `ontology-check.mjs` asset), mounted
    /// read-only into the validation's isolation; without it no ontology can be completed.
    pub ontology_validator: Option<PathBuf>,
}

/// What a round tells its caller as it runs; every one is optional.
#[derive(Default)]
pub struct Hooks {
    /// Called once the work actually started, with the Unix time in milliseconds.
    pub started: Option<Box<dyn FnOnce(i64) + Send>>,
    /// Receives the step the running work reports; display only, it never changes the work.
    pub phase: Option<Box<dyn Fn(RuntimeObservationPhase) + Send + Sync>>,
    /// Where the work's model processes report their quiet time, and through which a stall order stops them.
    pub watch: Option<Watch>,
}

/// A round's result: a work result, a pull request review or a head re-check. It is written as the runtime contract's
/// `runtimeResult`.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum RoundResult {
    Work(RuntimeWorkResult),
    Review(RuntimeReviewResult),
    Check(RuntimeCheckResult),
}

/// Carries rounds of work. It holds no state between rounds.
pub struct Runner {
    options: Options,
    /// The monotonic clock in milliseconds that deadlines and durations are measured with.
    now: Box<dyn Fn() -> f64 + Send + Sync>,
}

impl Runner {
    pub fn new(options: Options) -> Runner {
        let start = Instant::now();
        Runner::with_clock(options, move || start.elapsed().as_secs_f64() * 1000.0)
    }

    /// A runner that measures its deadlines and durations with `now`.
    #[doc(hidden)]
    pub fn with_clock(options: Options, now: impl Fn() -> f64 + Send + Sync + 'static) -> Runner {
        Runner { options, now: Box::new(now) }
    }

    /// Carries one round: source preparation, model work, validation and cleanup all consume the input's active
    /// allowance, which starts once the input is admitted. The task root is removed afterwards unless the round ended
    /// with an unconfirmed outcome. A failure is only its code, so it never carries process output, model text or paths.
    /// One that ended because the context or the allowance did is `cancelled` or `budget_exhausted`.
    ///
    /// The round is awaited to its end; cancelling the context ends it early.
    pub async fn run(&self, ctx: &Ctx, input: &RuntimeInput, hooks: Hooks) -> Result<RoundResult, RuntimeFailure> {
        self.admit(input)?;
        if ctx.is_ended() {
            return Err(RuntimeFailure(RuntimeError::Cancelled));
        }
        let allowance = match &input.work {
            Some(work) if input.kind == Kind::Perform => work.remaining_ms,
            _ => input.remaining_ms.unwrap_or(0.0),
        };
        let deadline = (self.now)() + allowance;
        let Hooks { started, phase, watch } = hooks;
        if let Some(started) = started {
            started(base::system_now());
        }
        // At its deadline the round ends as when it is cancelled.
        let (round_ctx, stop) = ctx.with_cancel();
        let _timer = AbortOnDropHandle::new(tokio::spawn(async move {
            sleep(milliseconds(allowance)).await;
            stop.cancel();
        }));

        let root = self.task_root().map_err(|_| RuntimeFailure(RuntimeError::InternalError))?;
        let mut round =
            Round::new(&self.options, &*self.now, root.path(), input, deadline, phase.as_deref(), watch);
        let result = round.run(&round_ctx, input).await;
        result.map_err(|error| {
            RuntimeFailure(match RuntimeFailure::code_of(&error).unwrap_or(RuntimeError::InvalidInput) {
                RuntimeError::OutcomeUnknown => {
                    // What may still run in it keeps the task root.
                    let _ = root.keep();
                    RuntimeError::OutcomeUnknown
                }
                // Whatever the end cut short, the end is why the round failed.
                _ if ctx.is_ended() => RuntimeError::Cancelled,
                _ if round_ctx.is_ended() => RuntimeError::BudgetExhausted,
                code => code,
            })
        })
    }

    /// Refuses work the runtime is not ready for, and work fixed for another model, tool version or source.
    fn admit(&self, input: &RuntimeInput) -> Result<(), RuntimeFailure> {
        let readiness = &self.options.readiness;
        let tools = [&readiness.codex, &readiness.adr_writer, &readiness.ontology_writer];
        if !readiness.runtime || tools.iter().any(|tool| tool.as_deref().unwrap_or_default().is_empty()) {
            return Err(RuntimeFailure(RuntimeError::ToolUnavailable));
        }
        if input.kind == Kind::Perform {
            let work = input.work.as_ref().ok_or(RuntimeFailure(RuntimeError::InvalidInput))?;
            if !self.is_ready_for(work) {
                return Err(RuntimeFailure(RuntimeError::NotReady));
            }
        }
        Ok(())
    }

    fn is_ready_for(&self, work: &RuntimeWorkInput) -> bool {
        let run = &work.run;
        run.model.as_ref().is_none_or(|model| *model == self.options.model)
            && (run.tool_version.is_none() || run.tool_version == self.options.readiness.codex)
            && work.snapshot.sha == run.source_sha
            && !run.cancel_requested
    }

    /// Makes the task root, which holds everything the round writes outside session storage.
    fn task_root(&self) -> io::Result<TempDir> {
        let parent = self.options.isolation.options().work_root.clone().unwrap_or_else(std::env::temp_dir);
        DirBuilder::new().recursive(true).mode(OWNER).create(&parent)?;
        private_directory(&parent, "milo-work-")
    }
}

/// Only the runtime's own user may enter what the runner makes.
pub(crate) const OWNER: u32 = 0o700;

/// A new directory in `parent` whose name starts with `prefix`; it is removed with everything in it when it is dropped.
pub(crate) fn private_directory(parent: &Path, prefix: &str) -> io::Result<TempDir> {
    tempfile::Builder::new().prefix(prefix).permissions(Permissions::from_mode(OWNER)).tempdir_in(parent)
}
