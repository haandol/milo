//! The runner of isolated work.

use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use base::Result;
use cruntime::{RuntimeCheckResult, RuntimeDiscard, RuntimeReviewResult, RuntimeWorkResult};
use ctx::Ctx;
use jsjson::Object;
use observability_domain::ModelCallRound;

use crate::Unsupported;

/// The port the control service runs isolated work through. Inputs are JSON the control service built, of which the
/// runner is sent only what the runtime contract defines ([`contract_work`](crate::contract_work) and its siblings).
///
/// A runner need not do all of it: what it cannot do answers [`Unsupported`], which its caller tells apart from a
/// failure.
#[async_trait]
pub trait Runner: Send + Sync {
    /// What the runtime reports about its tools.
    async fn readiness(&self, ctx: &Ctx) -> Result<ToolReadiness>;

    /// Runs one code work round and answers its result with the execution that produced it. A runner with a queue of
    /// its own reports waiting before it, and started only once it has a place.
    async fn perform(&self, ctx: &Ctx, input: Object, lifecycle: &Lifecycle) -> Result<WorkResult>;

    /// Runs the isolated review of one pull request within its remaining time. The output is candidate evidence: the
    /// control service validates it and synthesizes the tier itself.
    async fn assess(&self, ctx: &Ctx, input: Object, lifecycle: &Lifecycle) -> Result<RuntimeReviewResult>;

    /// Runs the registered development checks on a fixed snapshot without network or credentials.
    async fn check(&self, ctx: &Ctx, input: Object, lifecycle: &Lifecycle) -> Result<RuntimeCheckResult>;

    /// Recovers fixed identities after a restart. A live execution in `followed` is left running for its run to follow
    /// and named in the answer; every other unfinished execution is collected or stopped.
    async fn recover(&self, ctx: &Ctx, followed: &HashSet<String>, collected: CollectedRounds) -> Result<Recovery>;

    /// Ends every unfinished execution started more than `older_than_ms` ago that no step follows, those in `followed`
    /// excepted.
    async fn sweep(
        &self,
        _ctx: &Ctx,
        _followed: &HashSet<String>,
        _older_than_ms: i64,
        _collected: CollectedRounds,
    ) -> Result<()> {
        Err(Unsupported)?
    }

    /// Reads every unfinished execution of a run again by its output and exact status only; it never sends start,
    /// cancel or stop.
    async fn observe(&self, _ctx: &Ctx, _run_id: &str, _collected: CollectedRounds) -> Result<Observation> {
        Err(Unsupported)?
    }

    /// Cancels execution `work_id`, which an earlier step started, without following it, and answers whether its end is
    /// confirmed. It works for a caller that stopped, too, and needs nothing of the work but its identity. An execution that
    /// a call of this process follows is left to that call.
    async fn cancel(&self, _ctx: &Ctx, _work_id: &str, _collected: CollectedRounds) -> Result<bool> {
        Err(Unsupported)?
    }

    /// The readiness last recorded for the current runtime image, without probing; None when none was recorded for it.
    async fn recorded_readiness(&self, _ctx: &Ctx) -> Result<Option<CheckedReadiness>> {
        Err(Unsupported)?
    }

    /// Removes the cached workspace of a request that ended, after the adopted profile's removal hook when it has one.
    /// It is refused while work of the request may still run.
    async fn discard_workspace(
        &self,
        _ctx: &Ctx,
        _owner: &WorkspaceOwner,
        _hook: Option<Object>,
    ) -> Result<RuntimeDiscard> {
        Err(Unsupported)?
    }
}

/// How the step that runs work takes part in it: whom the runner tells, when the step ends, and which execution it
/// follows. The default starts new work, tells nobody and follows it to its end.
#[derive(Clone, Default)]
pub struct Lifecycle {
    /// Whom the runner tells about new work. Without it the work has the time its input states, no token limit, and
    /// only its record and the step decide whether it is still sent.
    pub callbacks: Option<Arc<dyn StepCallbacks>>,
    /// Ends with the caller's step; None never ends. Once it ends the runner stops waiting for a session or following
    /// a started execution and fails with [`WorkDetached`](crate::WorkDetached); a started execution keeps running and
    /// is neither cancelled nor stopped. Work not yet sent is not started.
    pub detach: Option<Ctx>,
    /// Ends the caller's step sooner, with `detach`: once the work is sent and a status read answered that it is
    /// running with nothing for the step to see through (no output to collect, no stop or stall order under way, no
    /// read the session left unanswered), the runner fails with [`WorkDetached`](crate::WorkDetached) as if `detach`
    /// had ended, and the work keeps running for the next step, which the state machine's wait between steps brings
    /// without holding any compute. Without `detach` it changes nothing.
    pub glance: bool,
    /// The execution an earlier step started for this call: the runner follows it to its result instead of starting
    /// new work, without new grants or a resent start. A call whose recorded execution was never sent fails as an
    /// infrastructure failure, so the work starts again from the same point. None starts new work.
    pub attach: Option<String>,
}

/// What a runner tells the step that runs work, and asks it before the work starts. A callback runs to its own end even
/// when the runner no longer waits for it.
#[async_trait]
pub trait StepCallbacks: Send + Sync {
    /// The work waits before the runner's queue.
    async fn waiting(&self, _ctx: &Ctx) -> Result<()> {
        Ok(())
    }

    /// The runner is about to start the work as execution `work_id`. The caller records the identity before anything
    /// is sent, so a later step can follow the same execution, and answers what the execution may use.
    async fn started(&self, ctx: &Ctx, work_id: &str) -> Result<Allowance>;

    /// Asked right after `started`: the tokens left in the caller's allowance, which a work execution stops at (its
    /// model gateway refuses further calls); None sets no limit.
    async fn tokens(&self, _ctx: &Ctx) -> Result<Option<f64>> {
        Ok(None)
    }

    /// Checks, inside the transaction that records execution `work_id` as sent, that the caller still waits for it
    /// (its run still runs it, as the current step's check sees it). An error sends nothing and fails the call with
    /// [`StartRefused`](crate::StartRefused).
    async fn sending(&self, _ctx: &Ctx, _work_id: &str) -> Result<()> {
        Ok(())
    }

    /// Receives the model calls of each execution the call runs once its output is collected, whatever that output
    /// holds. Agent-trace evidence only: it is called before the call answers or fails and never changes the answer.
    fn model_calls(&self, _round: ModelCallRound) {}
}

/// What an execution that is about to start may use.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Allowance {
    /// The remaining time in milliseconds.
    pub remaining_ms: f64,
    /// The run as it is recorded now, with which the runner replaces the `run` of a work input before it sends the
    /// input; None sends the input as it was given. Of the run, too, only what the runtime contract defines is sent
    /// ([`contract_runtime_input`](crate::contract_runtime_input)).
    pub run: Option<Object>,
}

/// Receives the model calls of each output a runner collects, with the run it belongs to (None for work of no run).
pub type CollectedRounds = Arc<dyn Fn(ModelCallRound, Option<&str>) + Send + Sync>;

/// A code work round's result with the execution that produced it.
#[derive(Clone, Debug, PartialEq)]
pub struct WorkResult {
    pub result: RuntimeWorkResult,
    pub work_id: String,
}

/// What recovering after a restart did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Recovery {
    /// Whether every unfinished execution that is not followed ended.
    pub terminated: bool,
    /// The followed executions still running.
    pub followed: Vec<String>,
}

/// What reading a run's executions again established.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Observation {
    Ended,
    Running,
    Unknown,
}

/// The request whose cached workspace a discard removes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceOwner {
    pub project_id: String,
    pub request_id: String,
}

/// Whom an execution is for: its project, the actor and, for a run's work, the run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scope {
    pub project_id: String,
    pub actor_id: String,
    pub run_id: Option<String>,
}

/// What the runtime reports about its tools. The default is a runtime that cannot be reached: nothing is ready.
pub type ToolReadiness = cruntime::RuntimeProbeReadiness;

/// A readiness a probe reported: for which runtime image revision and when.
#[derive(Clone, Debug, PartialEq)]
pub struct CheckedReadiness {
    pub readiness: ToolReadiness,
    pub image_revision: String,
    pub observed_at: i64,
}
