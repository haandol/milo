//! The slot's round of work, from its input object to its uploaded output.

use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use base::{Error, Result, system_now};
use cruntime::{
    CODEX_VERSION, Kind, ModelCall, RuntimeError, RuntimeInput, RuntimeObservationPhase, RuntimeOutput,
    RuntimeProbeReadiness, RuntimeResult, RuntimeResultUsage, RuntimeStart,
};
use ctx::Ctx;
use futures::FutureExt;
use rt_gateway::Gateway;
use rt_grants::{download_input, upload_output};
use rt_process::RuntimeFailure;
use rt_process::watch::Watch;
use rt_task::{Outcome, RoundHooks};
use tokio::task::JoinHandle;
use tokio_util::sync::DropGuard;

use crate::errors::code_of;
use crate::model_calls::with_model_calls;
use crate::runtime::{Runtime, fail};
use crate::slot::Slot;

impl Runtime {
    /// Runs the slot's round: it downloads and verifies the input, runs it behind the model gateway, and uploads its
    /// output once. `running` tells the slot that its job ended.
    ///
    /// A panic ends the round as a restart of the runtime would: its outcome is unknown and nothing is uploaded again.
    pub(crate) async fn run_round(self: Arc<Self>, slot: Arc<Slot>, start: RuntimeStart, running: DropGuard) {
        if AssertUnwindSafe(self.complete_round(&slot, &start)).catch_unwind().await.is_err() {
            slot.stop();
            slot.mark_unknown();
            // The journal of an unfinished job reads as unknown as well.
            let _ = self.persist().await;
        }
        drop(running);
    }

    /// Only a round whose end the task proved has an output, and its state becomes final only once the upload of the
    /// output is confirmed.
    async fn complete_round(self: &Arc<Self>, slot: &Arc<Slot>, start: &RuntimeStart) {
        let (outcome, hooks) = match self.prepare(slot, start).await {
            Ok(work) => {
                let hooks = Arc::new(Hooks::new(self.clone(), slot.clone(), work.allowance));
                let outcome = self.options.task.run(&slot.ctx, work.input, hooks.clone()).await;
                (judge(slot, outcome, hooks.gateway.get()), Some(hooks))
            }
            Err(error) => (refused(slot, &error), None),
        };
        slot.conclude(&outcome);
        let calls = match hooks {
            Some(hooks) => hooks.finish().await,
            None => Vec::new(),
        };
        let output = outcome.terminated.then(|| {
            let output = RuntimeOutput {
                version: 1,
                work_id: start.work_id.clone(),
                input_digest: start.input.sha256.clone(),
                revision: self.options.revision.clone(),
                active_ms: outcome.active_ms,
                terminated: true,
                result: outcome.result,
                error: outcome.error,
                model_calls: None,
            };
            with_model_calls(output, calls, start.output.max_bytes)
        });
        if self.publish(slot, start, output).await.is_err() {
            slot.mark_unknown();
        }
        if self.persist().await.is_err() {
            slot.mark_unknown();
        }
    }

    /// Uploads the output, if there is one, after the journal states how the work ended. The upload is never repeated and
    /// nothing cancels it.
    async fn publish(&self, slot: &Slot, start: &RuntimeStart, output: Option<RuntimeOutput>) -> Result<()> {
        self.persist().await?;
        if let Some(output) = output {
            slot.complete(upload_output(&Ctx::background(), start, &output, &self.options.grants).await?);
        }
        Ok(())
    }

    /// Reads the job's input and checks that this runtime may run it within its allowance.
    async fn prepare(&self, slot: &Slot, start: &RuntimeStart) -> Result<Work> {
        let input = download_input(&slot.ctx, start, &self.options.grants).await?;
        if slot.ctx.is_ended() {
            return Err(fail(RuntimeError::Cancelled));
        }
        if self.options.model.trim().is_empty() {
            return Err(fail(RuntimeError::NotReady));
        }
        let allowance = match &input.work {
            Some(work) if input.kind == Kind::Perform => {
                let is_ours =
                    |pinned: &Option<String>, own: &str| pinned.as_ref().is_none_or(|pinned| pinned == own);
                if !is_ours(&work.run.model, &self.options.model) || !is_ours(&work.run.tool_version, CODEX_VERSION)
                {
                    return Err(fail(RuntimeError::NotReady));
                }
                Allowance { active_ms: work.remaining_ms, tokens: work.remaining_tokens }
            }
            _ => Allowance { active_ms: input.remaining_ms.unwrap_or(0.0), tokens: None },
        };
        // The output's grant must outlive the work and its termination.
        let latest_end = system_now() as f64 + allowance.active_ms + domain::TERMINATION_GRACE_MS as f64;
        if start.output.expires_at as f64 <= latest_end {
            return Err(fail(RuntimeError::InvalidInput));
        }
        Ok(Work { input, allowance })
    }
}

/// A round's verified input and what it may use.
struct Work {
    input: RuntimeInput,
    allowance: Allowance,
}

#[derive(Clone, Copy)]
struct Allowance {
    active_ms: f64,
    /// The tokens its model calls may use; None is no limit.
    tokens: Option<f64>,
}

/// How a round ended whose input never became work: with a proven end, as nothing ran.
fn refused(slot: &Slot, error: &Error) -> Outcome {
    let code = if slot.ctx.is_ended() {
        RuntimeError::Cancelled
    } else {
        code_of(error).unwrap_or(RuntimeError::ProviderUnavailable)
    };
    Outcome { error: Some(code), terminated: code != RuntimeError::OutcomeUnknown, ..Outcome::default() }
}

/// What the task's outcome comes to for the round. Work whose allowance was used up is `budget_exhausted`; an outcome
/// that names no error but was cancelled, was interrupted or has no result gets the error it leaves out. The result of a
/// failed work that has a candidate is marked interrupted.
fn judge(slot: &Slot, outcome: Outcome, gateway: Option<&Gateway>) -> Outcome {
    if !outcome.terminated {
        return outcome;
    }
    let (mut result, mut error) = (outcome.result, outcome.error);
    if slot.is_exhausted() {
        error = Some(RuntimeError::BudgetExhausted);
        if let (Some(result), Some(gateway)) = (&mut result, gateway) {
            count_usage(result, gateway.tokens());
        }
    }
    let error = error.or_else(|| match &result {
        _ if slot.ctx.is_ended() => Some(RuntimeError::Cancelled),
        None => Some(RuntimeError::InternalError),
        Some(result) if result.candidate.is_some() && result.interrupted == Some(true) => {
            Some(RuntimeError::InvalidInput)
        }
        Some(_) => None,
    });
    if let (Some(_), Some(result)) = (error, &mut result)
        && result.candidate.is_some()
    {
        result.interrupted = Some(true);
    }
    Outcome { result, error, ..outcome }
}

/// Gives a candidate whose work its allowance stopped the usage the model gateway counted when that is more than Codex
/// reported, or when Codex reported none: a stopped work's tokens are never counted as fewer than its model calls used.
fn count_usage(result: &mut RuntimeResult, (input_tokens, output_tokens): (i64, i64)) {
    let counted = input_tokens.saturating_add(output_tokens);
    if result.candidate.is_none() || counted == 0 {
        return;
    }
    let reported = result.usage.get();
    let total = |usage: &RuntimeResultUsage| {
        usage.total_tokens.unwrap_or(usage.input_tokens.saturating_add(usage.output_tokens))
    };
    if reported.is_some_and(|usage| total(usage) >= counted) {
        return;
    }
    let total_tokens = Some(counted);
    result.usage =
        RuntimeResultUsage { input_tokens, output_tokens, total_tokens, ..reported.cloned().unwrap_or_default() }
            .into();
}

/// What the round's task tells the runtime, and what that started.
struct Hooks {
    runtime: Arc<Runtime>,
    slot: Arc<Slot>,
    allowance: Allowance,
    /// The round's model gateway, once the worker was ready. One that opens after the round ended goes with the hooks.
    gateway: OnceLock<Gateway>,
    started: Mutex<Option<Started>>,
}

/// What the start of the work set off.
struct Started {
    deadline: JoinHandle<()>,
    recorded: JoinHandle<()>,
}

impl Hooks {
    fn new(runtime: Arc<Runtime>, slot: Arc<Slot>, allowance: Allowance) -> Hooks {
        Hooks { runtime, slot, allowance, gateway: OnceLock::new(), started: Mutex::default() }
    }

    fn started_mut(&self) -> MutexGuard<'_, Option<Started>> {
        self.started.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Ends what the round set off once its work is over and answers the model calls its gateway forwarded.
    async fn finish(&self) -> Vec<ModelCall> {
        let started = self.started_mut().take();
        if let Some(started) = started {
            started.deadline.abort();
            // It fails only by a panic, and then the later journal writes tell whether the journal can be written.
            let _ = started.recorded.await;
        }
        let Some(gateway) = self.gateway.get() else { return Vec::new() };
        gateway.close().await;
        gateway.calls()
    }
}

#[async_trait]
impl RoundHooks for Hooks {
    async fn ready(&self, _: &Ctx, readiness: RuntimeProbeReadiness) -> Result<String> {
        let ctx = &self.slot.ctx;
        let gateway = self.runtime.open_gateway(ctx, readiness).await.map_err(|error| {
            // What the stop cut short is no tool that failed.
            let code = if ctx.is_ended() { Some(RuntimeError::Cancelled) } else { code_of(&error) };
            RuntimeFailure(code.unwrap_or(RuntimeError::ToolUnavailable)).caused_by(error)
        })?;
        let gateway = self.gateway.get_or_init(|| gateway);
        if let Some(tokens) = self.allowance.tokens {
            // The work stops once its model calls used the tokens left in its allowance, as it does at the end of its
            // active time.
            let slot = self.slot.clone();
            gateway.limit_tokens(tokens.floor() as i64, move || slot.exhaust());
        }
        Ok(gateway.base_url().to_owned())
    }

    fn started(&self, at: i64) {
        if !self.slot.begin(at) {
            return;
        }
        let active = Duration::try_from_secs_f64(self.allowance.active_ms / 1000.0).unwrap_or_default();
        let deadline = {
            let slot = self.slot.clone();
            async move {
                tokio::time::sleep(active).await;
                slot.exhaust();
            }
        };
        let recorded = {
            let (runtime, slot) = (self.runtime.clone(), self.slot.clone());
            async move {
                // Work a restart could not account for does not go on.
                if runtime.persist().await.is_err() {
                    slot.stop();
                }
            }
        };
        *self.started_mut() = Some(Started { deadline: tokio::spawn(deadline), recorded: tokio::spawn(recorded) });
    }

    fn phase(&self, phase: RuntimeObservationPhase) {
        self.slot.report(phase);
    }

    fn watch(&self) -> Option<&Watch> {
        Some(&self.slot.watch)
    }
}
