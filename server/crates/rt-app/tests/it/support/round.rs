//! A task whose rounds and probes do what a test chose.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use base::{Result, system_now};
use bytes::Bytes;
use cruntime::{
    DiscardHook, HookResult, HookResultStatus, RuntimeError, RuntimeInput, RuntimeObservationPhase,
    RuntimeProbeReadiness, RuntimeResult, RuntimeWorkResultStalledProcess,
};
use ctx::Ctx;
use http::header::CONTENT_TYPE;
use http::{Request, Response};
use rt_process::RuntimeFailure;
use rt_task::{DiscardResult, Outcome, RoundHooks, Task};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::{MODEL, ready, send};

/// What a round does once it was given its input.
#[derive(Clone, Copy, PartialEq)]
pub enum Round {
    /// Reports ready, starts, makes its model calls, and waits until it is released or cancelled.
    Works,
    /// Starts a model process that writes nothing until a stall order stops it.
    WaitsForTheModel,
    /// Starts and ignores that it is cancelled: its end is never proven.
    IgnoresCancel,
    /// Fails before it reports any readiness, as without namespace tooling. Its probe fails alike.
    CannotStart,
    /// Panics once it started.
    Panics,
}

pub type Probe = Box<dyn Fn() -> Result<RuntimeProbeReadiness> + Send + Sync>;

pub struct Work {
    pub round: Round,
    /// What a probe answers.
    pub probe: Probe,
    /// The readiness the round reports.
    pub reported: RuntimeProbeReadiness,
    /// The round reports its readiness only after this is cancelled.
    pub hold: CancellationToken,
    /// A removal ends only after this is cancelled.
    pub removal: CancellationToken,
    /// How many model requests the round makes once it started.
    pub requests: usize,
    /// The step the round reports once it made them.
    pub phase: Option<RuntimeObservationPhase>,
    /// How the round ends when it is released.
    pub outcome: Outcome,
    pub so_far: SoFar,
}

/// What the test told the round and what happened.
#[derive(Default)]
pub struct SoFar {
    release: CancellationToken,
    probes: AtomicUsize,
    inputs: Mutex<Vec<RuntimeInput>>,
    discards: Mutex<Vec<Option<DiscardHook>>>,
    answers: Mutex<Vec<Response<Bytes>>>,
    stalls: AtomicUsize,
    cancels: AtomicUsize,
}

impl Default for Work {
    fn default() -> Work {
        let open = CancellationToken::new();
        open.cancel();
        Work {
            round: Round::Works,
            probe: Box::new(|| Ok(ready())),
            reported: ready(),
            hold: open.clone(),
            removal: open,
            requests: 0,
            phase: None,
            outcome: Work::ended(Work::result(json!({}))),
            so_far: SoFar::default(),
        }
    }
}

impl Work {
    /// A task whose rounds do this.
    pub fn of(round: Round) -> Arc<Work> {
        Arc::new(Work { round, ..Work::default() })
    }

    /// The result of a finished round, with these members.
    pub fn result(members: Value) -> RuntimeResult {
        let mut result = json!({
            "candidate": {
                "kind": "change", "changes": [], "checks": [], "summary": "Verified candidate.",
                "scopeChanged": false,
            },
            "model": MODEL, "toolVersion": cruntime::CODEX_VERSION,
            "usage": { "inputTokens": 1, "outputTokens": 2 },
        });
        result.as_object_mut().unwrap().extend(members.as_object().unwrap().clone());
        serde_json::from_value(result).unwrap()
    }

    /// The proven end of a round with this result.
    pub fn ended(result: RuntimeResult) -> Outcome {
        Outcome { result: Some(result), error: None, terminated: true, active_ms: 10 }
    }

    /// Lets the round finish.
    pub fn release(&self) {
        self.so_far.release.cancel();
    }

    pub fn probes(&self) -> usize {
        self.so_far.probes.load(Ordering::SeqCst)
    }

    /// The inputs of the rounds that ran.
    pub fn inputs(&self) -> Vec<RuntimeInput> {
        self.so_far.inputs.lock().unwrap().clone()
    }

    /// The hooks of the removals that ran.
    pub fn discards(&self) -> Vec<Option<DiscardHook>> {
        self.so_far.discards.lock().unwrap().clone()
    }

    /// The statuses the round's model requests were answered with.
    pub fn answered(&self) -> Vec<u16> {
        self.so_far.answers.lock().unwrap().iter().map(|answer| answer.status().as_u16()).collect()
    }

    /// How often a stall order stopped the model process.
    pub fn stalls(&self) -> usize {
        self.so_far.stalls.load(Ordering::SeqCst)
    }

    /// How often a removal was cancelled, or a round that ignores it.
    pub fn cancels(&self) -> usize {
        self.so_far.cancels.load(Ordering::SeqCst)
    }

    async fn request_model(&self, base_url: &str) {
        let content = json!([{ "type": "input_text", "text": "Fix the guide." }]);
        let body = json!({
            "model": MODEL, "input": [{ "type": "message", "role": "user", "content": content }], "tools": [],
        });
        for _ in 0..self.requests {
            // Codex reads each answer to its end before its next call.
            let request = Request::post(format!("{base_url}/responses")).header(CONTENT_TYPE, "application/json");
            let answer = send(request, body.to_string()).await.unwrap();
            self.so_far.answers.lock().unwrap().push(answer);
        }
    }

    /// Waits until the round is released, and answers how it ends.
    async fn work(&self, ctx: &Ctx, base_url: &str, hooks: &dyn RoundHooks) -> Outcome {
        self.request_model(base_url).await;
        if let Some(phase) = self.phase {
            hooks.phase(phase);
        }
        let _ = ctx.run(self.so_far.release.cancelled()).await;
        if ctx.is_ended() {
            Outcome { error: Some(RuntimeError::Cancelled), ..self.outcome.clone() }
        } else {
            self.outcome.clone()
        }
    }

    async fn wait_for_the_model(&self, ctx: &Ctx, hooks: &dyn RoundHooks) -> Outcome {
        let stopped = CancellationToken::new();
        let _wait = hooks.watch().unwrap().begin({
            let stopped = stopped.clone();
            move |_, _| stopped.cancel()
        });
        if ctx.run(stopped.cancelled()).await.is_err() {
            return Outcome { error: Some(RuntimeError::Cancelled), terminated: true, ..Outcome::default() };
        }
        self.so_far.stalls.fetch_add(1, Ordering::SeqCst);
        let result = RuntimeResult {
            stalled: Some(true),
            stalled_process: Some(RuntimeWorkResultStalledProcess::Modifying),
            ..Work::result(json!({}))
        };
        Work::ended(result)
    }
}

/// The task of a runtime, which the test keeps a hold of.
#[async_trait]
impl Task for Work {
    async fn probe(&self, _: &Ctx) -> Result<RuntimeProbeReadiness> {
        self.so_far.probes.fetch_add(1, Ordering::SeqCst);
        if self.round == Round::CannotStart {
            return Err(RuntimeFailure(RuntimeError::ToolUnavailable).into());
        }
        (self.probe)()
    }

    async fn run(&self, ctx: &Ctx, input: RuntimeInput, hooks: Arc<dyn RoundHooks>) -> Outcome {
        self.so_far.inputs.lock().unwrap().push(input);
        let failed = |code| Outcome { error: Some(code), terminated: true, ..Outcome::default() };
        if self.round == Round::CannotStart {
            return failed(RuntimeError::ToolUnavailable);
        }
        self.hold.cancelled().await;
        let base_url = match hooks.ready(ctx, self.reported.clone()).await {
            Ok(base_url) => base_url,
            Err(error) => return failed(RuntimeFailure::code_of(&error).unwrap()),
        };
        if ctx.is_ended() {
            return failed(RuntimeError::Cancelled);
        }
        hooks.started(system_now());
        match self.round {
            Round::WaitsForTheModel => self.wait_for_the_model(ctx, &*hooks).await,
            Round::IgnoresCancel => {
                ctx.done().await;
                self.so_far.cancels.fetch_add(1, Ordering::SeqCst);
                self.so_far.release.cancelled().await;
                Outcome::default()
            }
            Round::Panics => panic!("the round's task has a defect"),
            Round::Works | Round::CannotStart => self.work(ctx, &base_url, &*hooks).await,
        }
    }

    async fn discard(&self, ctx: &Ctx, hook: Option<DiscardHook>) -> Result<DiscardResult> {
        let result = hook.as_ref().map(|_| HookResult {
            hook: cruntime::HookResultHook::BeforeRemove,
            status: HookResultStatus::Passed,
            duration_ms: 3,
            output: "stopped".to_owned(),
            not_run: None,
        });
        self.so_far.discards.lock().unwrap().push(hook);
        if ctx.run(self.removal.cancelled()).await.is_err() {
            self.so_far.cancels.fetch_add(1, Ordering::SeqCst);
            return Err(RuntimeFailure(RuntimeError::OutcomeUnknown).into());
        }
        Ok(DiscardResult { discarded: true, hook: result })
    }
}
