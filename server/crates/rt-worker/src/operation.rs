//! Performs the operation a launch names.

use std::fs::Permissions;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use base::Result;
use cruntime::{DiscardHook, HookResult, Kind, RuntimeError, RuntimeInput, RuntimeProbeReadiness, RuntimeResult};
use ctx::Ctx;
use jsjson::Object;
use rt_process::RuntimeFailure;
use rt_runner::{Hooks, IMAGE_ONTOLOGY_VALIDATOR, RoundResult, Runner};
use rt_sandbox::languagetools::{Removal, declared, run_removal_hook};
use rt_sandbox::sandbox::{Isolation, Sandbox};
use rt_task::{DiscardResult, Message, Outcome};
use rt_workspace::{BeforeRemoval, Discarded, discard_cache};
use tempfile::TempDir;
use tokio::time::Instant;

use crate::launch::{Launch, Operation};
use crate::worker::Worker;

/// When the work started; it is empty until then.
type Start = Arc<OnceLock<Instant>>;

/// Performs the launch and reports its answer or its outcome, the worker's last message.
pub(crate) async fn operate(worker: Arc<Worker>, launch: Object) {
    let start = Start::default();
    let message = perform(&worker, launch, &start).await.unwrap_or_else(|error| {
        // No parse or file system detail becomes a code.
        let code = RuntimeFailure::code_of(&error).unwrap_or(RuntimeError::InvalidInput);
        Message::Completed {
            outcome: Outcome {
                result: None,
                error: Some(code),
                terminated: code != RuntimeError::OutcomeUnknown,
                active_ms: active_ms(&start),
            },
        }
    });
    worker.outbox.deliver(&message).await;
}

/// How long the work has run, a started millisecond counting whole; 0 before it started.
fn active_ms(start: &Start) -> i64 {
    start.get().map_or(0, |start| start.elapsed().as_nanos().div_ceil(1_000_000) as i64)
}

async fn perform(worker: &Worker, launch: Object, start: &Start) -> Result<Message> {
    let Launch { operation, model, sandbox, workspace_cache } = Launch::read(launch)?;
    let isolation = Sandbox::new(sandbox);
    let readiness = isolation.probe(&worker.work).await?;
    match operation {
        Operation::Probe => Ok(Message::Probed { readiness }),
        Operation::Discard(hook) => discard(&worker.work, &isolation, workspace_cache.as_deref(), hook).await,
        Operation::Work(input) => {
            let gateway_url = gateway(worker, &readiness).await?;
            let runner = Runner::new(rt_runner::Options {
                isolation: Arc::new(isolation),
                readiness,
                model,
                gateway_url,
                network: None,
                workspace_cache,
                verification_check_timeout: None,
                // The image's own, never one that the launch names.
                ontology_validator: Some(IMAGE_ONTOLOGY_VALIDATOR.into()),
            });
            work(worker, &runner, &input, start).await
        }
    }
}

/// Tells the task that the isolation is ready and waits for the model gateway it answers with.
async fn gateway(worker: &Worker, readiness: &RuntimeProbeReadiness) -> Result<String> {
    let gateway = worker.expect_gateway();
    worker.outbox.deliver(&Message::Ready { readiness: readiness.clone() }).await;
    let answer = worker.work.run(gateway).await.ok().and_then(std::result::Result::ok);
    Ok(answer.ok_or(RuntimeFailure(RuntimeError::Cancelled))?)
}

/// Runs the round and reports its start, its steps and its model processes as they happen.
async fn work(worker: &Worker, runner: &Runner, input: &RuntimeInput, start: &Start) -> Result<Message> {
    let hooks = Hooks {
        started: Some(Box::new({
            let (outbox, start) = (worker.outbox.clone(), start.clone());
            move |at| {
                start.get_or_init(Instant::now);
                outbox.send(&Message::Started { at });
            }
        })),
        phase: Some(Box::new({
            let outbox = worker.outbox.clone();
            move |phase| outbox.send(&Message::Phase { phase })
        })),
        watch: Some(worker.watch.clone()),
    };
    let result = runner.run(&worker.work, input, hooks).await?;
    let active_ms = active_ms(start);
    let error = round_error(worker.work.is_ended(), active_ms, input, &result);
    let result = Some(runtime_result(&result)?);
    Ok(Message::Completed { outcome: Outcome { result, error, terminated: true, active_ms } })
}

/// The round's result in the form the channel carries.
pub(crate) fn runtime_result(result: &RoundResult) -> Result<RuntimeResult> {
    Ok(jsjson::from_value(jsjson::to_value(result)?)?)
}

/// The error a round that returned a result reports: cancelled once it was stopped, an exhausted budget once it ran its
/// whole allowance, and invalid input for interrupted work.
pub(crate) fn round_error(
    stopped: bool,
    active_ms: i64,
    input: &RuntimeInput,
    result: &RoundResult,
) -> Option<RuntimeError> {
    // An input without an allowance never exhausts it.
    let allowance = match input.kind {
        Kind::Perform => input.work.as_ref().map(|work| work.remaining_ms),
        Kind::Assess | Kind::Check => input.remaining_ms,
    };
    if stopped {
        Some(RuntimeError::Cancelled)
    } else if allowance.is_some_and(|allowance| active_ms as f64 >= allowance) {
        Some(RuntimeError::BudgetExhausted)
    } else if matches!(result, RoundResult::Work(work) if work.interrupted == Some(true)) {
        Some(RuntimeError::InvalidInput)
    } else {
        None
    }
}

/// Removes the cached workspace after its hook.
async fn discard(
    ctx: &Ctx,
    isolation: &Sandbox,
    cache: Option<&Path>,
    hook: Option<DiscardHook>,
) -> Result<Message> {
    let before_remove = hook.map(|hook| -> BeforeRemoval<'_, HookResult> {
        Box::new(move |ctx, workspace| Box::pin(removal_hook(ctx, isolation, workspace, hook)))
    });
    let Discarded { discarded, hook } = discard_cache(ctx, cache, before_remove).await?;
    Ok(Message::Discarded(DiscardResult { discarded, hook }))
}

/// Runs the hook with a task directory of its own.
async fn removal_hook(ctx: Ctx, isolation: &Sandbox, workspace: PathBuf, hook: DiscardHook) -> Result<HookResult> {
    let root = removal_root(isolation)?;
    let removal = Removal {
        root: root.path().to_owned(),
        workspace,
        script: hook.script,
        timeout: Duration::from_millis(hook.timeout_ms.max(0) as u64),
        tools: hook.tools.as_ref().map(declared).unwrap_or_default(),
        network: None,
    };
    let ended = run_removal_hook(&ctx, isolation, removal).await;
    leave(root, &ended);
    ended
}

/// Removes the task directory of an operation that ended so, unless the end is unknown: what may still run in it keeps
/// it.
pub(crate) fn leave<T>(root: TempDir, ended: &Result<T>) {
    let code = ended.as_ref().err().and_then(RuntimeFailure::code_of);
    if code == Some(RuntimeError::OutcomeUnknown) {
        let _ = root.keep();
    }
}

/// Makes the task directory of a removal's hook under the work root.
fn removal_root(isolation: &Sandbox) -> io::Result<TempDir> {
    let parent = isolation.options().work_root.clone().unwrap_or_else(std::env::temp_dir);
    tempfile::Builder::new().prefix("discard-").permissions(Permissions::from_mode(0o700)).tempdir_in(parent)
}
