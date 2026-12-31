//! A runner whose executions end when the test lets them.

use std::collections::HashSet;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use base::{Error, Result};
use cruntime::{RuntimeCheckResult, RuntimeOutput, RuntimeReviewResult};
use ctx::Ctx;
use domain::{Code, fail};
use jsjson::{Object, Value};
use ports::{
    CollectedRounds, InfrastructureFailure, Lifecycle, ModelCallRound, Recovery, Runner, ToolReadiness,
    Unsupported, WorkDetached, WorkResult,
};
use tokio::sync::watch;
use tokio::time::timeout;

use crate::recording::work_result;

/// Starts each new execution once, as `work-<n>`, and answers every call that started or follows one with its result once
/// the runner is opened; until then a call ends with its step (detached) or its cancellation. An execution beyond the results
/// fails, and to follow one it never started is an infrastructure failure.
pub struct GatedRunner {
    state: Mutex<State>,
    is_open: watch::Sender<bool>,
    /// How many calls started, followed or only cancelled an execution.
    calls: watch::Sender<usize>,
}

#[derive(Default)]
struct State {
    /// What each execution answers, in the order started.
    results: Vec<Value>,
    started: Vec<String>,
    attached: Vec<String>,
    /// The executions cancelled, by the call that followed them or without one.
    cancelled: Vec<String>,
    /// The executions that a recovery left running.
    followed: Vec<String>,
    /// The inputs of the executions, each with the run as the step recorded it.
    inputs: Vec<Object>,
}

impl GatedRunner {
    pub fn answering(results: Vec<Value>) -> GatedRunner {
        GatedRunner {
            state: Mutex::new(State { results, ..State::default() }),
            is_open: watch::Sender::new(false),
            calls: watch::Sender::new(0),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Lets every execution end.
    pub fn open(&self) {
        self.is_open.send_replace(true);
    }

    pub fn set_results(&self, results: Vec<Value>) {
        self.state().results = results;
    }

    /// What the executions answer in the order started.
    pub fn results(&self) -> Vec<Value> {
        self.state().results.clone()
    }

    /// How many executions it started.
    pub fn started(&self) -> usize {
        self.state().started.len()
    }

    /// How many calls followed an execution of an earlier one.
    pub fn attached(&self) -> usize {
        self.state().attached.len()
    }

    pub fn cancelled(&self) -> Vec<String> {
        self.state().cancelled.clone()
    }

    pub fn followed(&self) -> Vec<String> {
        self.state().followed.clone()
    }

    pub fn inputs(&self) -> Vec<Object> {
        self.state().inputs.clone()
    }

    /// Waits until this many calls started, followed or only cancelled an execution.
    pub async fn called(&self, calls: usize) {
        let mut made = self.calls.subscribe();
        let waited = timeout(Duration::from_secs(30), made.wait_for(|made| *made >= calls)).await;
        waited.expect("the runner starts an execution").expect("the runner");
    }

    /// Starts an execution and answers its identity.
    async fn start(&self, ctx: &Ctx, mut input: Object, lifecycle: &Lifecycle) -> Result<String> {
        if ctx.is_ended() {
            return fail(Code::Cancelled);
        }
        let step = lifecycle.callbacks.as_ref().expect("the step's callbacks");
        step.waiting(ctx).await?;
        let id = format!("work-{}", self.started() + 1);
        if let Some(run) = step.started(ctx, &id).await?.run {
            input.set("run", run);
        }
        let mut state = self.state();
        state.started.push(id.clone());
        state.inputs.push(input);
        Ok(id)
    }

    fn attach(&self, id: &str) -> Result<()> {
        let mut state = self.state();
        if !state.started.iter().any(|started| started == id) {
            Err(InfrastructureFailure::new(Code::NotReady))?;
        }
        state.attached.push(id.to_owned());
        Ok(())
    }
}

#[async_trait]
impl Runner for GatedRunner {
    async fn readiness(&self, _: &Ctx) -> Result<ToolReadiness> {
        Ok(ToolReadiness::default())
    }

    async fn perform(&self, ctx: &Ctx, input: Object, lifecycle: &Lifecycle) -> Result<WorkResult> {
        let id = match &lifecycle.attach {
            Some(id) => {
                self.attach(id)?;
                id.clone()
            }
            None => self.start(ctx, input, lifecycle).await?,
        };
        self.calls.send_modify(|calls| *calls += 1);
        let detached = async {
            match &lifecycle.detach {
                Some(detach) => drop(detach.done().await),
                None => std::future::pending().await,
            }
        };
        let mut is_open = self.is_open.subscribe();
        tokio::select! {
            biased;
            _ = is_open.wait_for(|is_open| *is_open) => {}
            () = detached => Err(WorkDetached)?,
            _ = ctx.done() => {
                self.state().cancelled.push(id);
                return fail(Code::Cancelled);
            }
        }
        let answer = {
            let state = self.state();
            let at = state.started.iter().position(|started| *started == id);
            at.and_then(|at| state.results.get(at)).cloned().ok_or(Error::msg("a result for the execution"))?
        };
        let result = work_result(&answer).map_err(Error::msg)?;
        Ok(WorkResult { work_id: id, ..result })
    }

    async fn assess(&self, _: &Ctx, _: Object, _: &Lifecycle) -> Result<RuntimeReviewResult> {
        Err(Unsupported)?
    }

    async fn check(&self, _: &Ctx, _: Object, _: &Lifecycle) -> Result<RuntimeCheckResult> {
        Err(Unsupported)?
    }

    /// Leaves the named executions it started running; every other one ended.
    async fn recover(&self, _: &Ctx, followed: &HashSet<String>, _: CollectedRounds) -> Result<Recovery> {
        let mut state = self.state();
        let live: Vec<String> = state.started.iter().filter(|id| followed.contains(*id)).cloned().collect();
        state.followed.extend(live.iter().cloned());
        Ok(Recovery { terminated: true, followed: live })
    }

    async fn cancel(&self, _: &Ctx, work_id: &str, collected: CollectedRounds) -> Result<bool> {
        self.state().cancelled.push(work_id.to_owned());
        self.calls.send_modify(|calls| *calls += 1);
        collected(ModelCallRound::of(work_id, &RuntimeOutput::default(), true), None);
        Ok(true)
    }
}
