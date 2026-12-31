use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use base::Result;
use cruntime::{RuntimeCheckResult, RuntimeReviewResult, RuntimeWorkResult};
use ctx::{CancelGuard, Ctx};
use domain::{Code, fail};
use jsjson::Object;
use platform::random_uuid;
use ports::{
    CollectedRounds, InfrastructureFailure, Lifecycle, Observation, Recovery, Runner, ToolReadiness, Unsupported,
    WorkDetached, WorkResult,
};
use tokio::sync::Notify;

use crate::Hook;

/// Work that a runner answers.
#[derive(Clone)]
pub struct Work {
    pub ctx: Ctx,
    pub input: Object,
    pub work_id: String,
}

impl Work {
    /// The phase of a change run's work: `plan`, `build` or `evaluate`; empty for other work.
    pub fn phase(&self) -> String {
        self.input.text("phase")
    }
}

/// A pull request review or a check that a runner answers.
#[derive(Clone)]
pub struct Assessment {
    pub ctx: Ctx,
    pub input: Object,
    pub lifecycle: Lifecycle,
}

/// A sweep the runner was asked for.
#[derive(Clone)]
pub struct Sweep {
    /// The followed executions, in the order of their ids.
    pub followed: Vec<String>,
    pub older_than_ms: i64,
    pub collected: CollectedRounds,
}

/// A cancellation of an execution that no call follows.
#[derive(Clone)]
pub struct Cancellation {
    pub work_id: String,
    pub collected: CollectedRounds,
}

/// A runner that starts each new work as an execution of its own and answers it at once, or once the test lets it.
///
/// While the runner is held, work waits before its answer, but for a change run's plan and evaluation. Then a call ends
/// with its step, which leaves the execution running for a later step to follow, or with its cancellation, which ends the
/// execution. By itself it answers nothing (`tool_unavailable`).
#[derive(Default)]
pub struct FakeRunner {
    state: Mutex<State>,
    cancellations: Notify,
    pub performed: Hook<Work, RuntimeWorkResult>,
    pub assessed: Hook<Assessment, RuntimeReviewResult>,
    pub checked: Hook<Assessment, RuntimeCheckResult>,
    pub swept: Hook<Sweep, ()>,
    /// What comes before the answer to a cancellation, which is whether the runner heeds them.
    pub cancelling: Hook<Cancellation, ()>,
    /// By the run's id. A runner without it cannot observe.
    pub observed: Hook<String, Observation>,
}

#[derive(Default)]
struct State {
    gate: Option<(Ctx, CancelGuard)>,
    glances: bool,
    ignores_cancellations: bool,
    sweeps_nothing: bool,
    /// The executions that were neither cancelled nor forgotten, by their ids, with their inputs.
    executions: HashMap<String, Object>,
    started: Vec<Started>,
    attached: Vec<String>,
    cancelled: Vec<String>,
    sweeps: Vec<Sweep>,
}

struct Started {
    work_id: String,
    is_answered_while_held: bool,
}

/// Whether the work is a change run's plan or evaluation, which holding a runner spares.
fn is_plan_or_evaluation(input: &Object) -> bool {
    matches!(&*input.text("phase"), "plan" | "evaluate")
}

impl FakeRunner {
    pub fn new() -> FakeRunner {
        FakeRunner::default()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Lets work that comes from now on run until [`FakeRunner::release`].
    pub fn hold(&self) {
        self.state().gate = Some(Ctx::background().with_cancel());
    }

    /// Lets the work that is held end, and answers other work at once again.
    pub fn release(&self) {
        self.state().gate = None;
    }

    /// Lets a step that starts or follows held work end as soon as that work runs, as the status reads of the real runner
    /// let it, or no more. Otherwise held work answers no status read, so a step follows it for as long as a step may.
    pub fn glance(&self, glances: bool) {
        self.state().glances = glances;
    }

    /// Lets held work run on when it is cancelled.
    pub fn ignore_cancellations(&self) {
        self.state().ignores_cancellations = true;
    }

    /// Makes it a runner that cannot sweep.
    pub fn refuse_sweeps(&self) {
        self.state().sweeps_nothing = true;
    }

    /// The executions started, in order.
    pub fn started(&self) -> Vec<String> {
        self.state().started.iter().map(|started| started.work_id.clone()).collect()
    }

    /// The executions started but for the plans and evaluations of change runs, in order.
    pub fn builds(&self) -> Vec<String> {
        let state = self.state();
        let builds = state.started.iter().filter(|started| !started.is_answered_while_held);
        builds.map(|started| started.work_id.clone()).collect()
    }

    /// The executions that later steps followed, in order.
    pub fn attached(&self) -> Vec<String> {
        self.state().attached.clone()
    }

    /// The executions it was asked to cancel without a call that follows them, in order.
    pub fn cancelled(&self) -> Vec<String> {
        self.state().cancelled.clone()
    }

    /// Waits until it is asked to cancel an execution, or was before. One waits at a time.
    pub async fn cancellation(&self) {
        self.cancellations.notified().await;
    }

    /// Whether the execution was started and neither cancelled nor forgotten.
    pub fn is_running(&self, work_id: &str) -> bool {
        self.state().executions.contains_key(work_id)
    }

    /// Ends the execution, so that no later step or process finds it.
    pub fn forget(&self, work_id: &str) {
        self.state().executions.remove(work_id);
    }

    /// The input of such an execution.
    pub fn input(&self, work_id: &str) -> Option<Object> {
        self.state().executions.get(work_id).cloned()
    }

    pub fn sweeps(&self) -> Vec<Sweep> {
        self.state().sweeps.clone()
    }

    /// Starts an execution as a queue without other work does, and answers its id.
    async fn start(&self, ctx: &Ctx, input: &mut Object, lifecycle: &Lifecycle) -> Result<String> {
        if ctx.is_ended() {
            return fail(Code::Cancelled);
        }
        if let Some(callbacks) = &lifecycle.callbacks {
            callbacks.waiting(ctx).await?;
        }
        if lifecycle.detach.as_ref().is_some_and(Ctx::is_ended) {
            return Err(WorkDetached.into());
        }
        let work_id = random_uuid()?;
        if let Some(callbacks) = &lifecycle.callbacks
            && let Some(run) = callbacks.started(ctx, &work_id).await?.run
        {
            input.set("run", run);
        }
        let mut state = self.state();
        state.executions.insert(work_id.clone(), input.clone());
        let is_answered_while_held = is_plan_or_evaluation(input);
        state.started.push(Started { work_id: work_id.clone(), is_answered_while_held });
        Ok(work_id)
    }

    fn attach(&self, work_id: &str) -> Result<String> {
        let mut state = self.state();
        if !state.executions.contains_key(work_id) {
            return Err(InfrastructureFailure::new(Code::NotReady).into());
        }
        state.attached.push(work_id.to_owned());
        Ok(work_id.to_owned())
    }

    /// Waits while the runner is held.
    async fn pass_gate(&self, ctx: &Ctx, work_id: &str, lifecycle: &Lifecycle) -> Result<()> {
        let (gate, glances, ignores_cancellations) = {
            let state = self.state();
            (state.gate.as_ref().map(|(gate, _)| gate.clone()), state.glances, state.ignores_cancellations)
        };
        let Some(gate) = gate else { return Ok(()) };
        if glances && lifecycle.glance && lifecycle.detach.is_some() && !ctx.is_ended() {
            return Err(WorkDetached.into());
        }
        let never = Ctx::background();
        let detached = async {
            lifecycle.detach.as_ref().unwrap_or(&never).done().await;
            // The end of its step leaves work running, but work that was asked to stop is still being stopped.
            if ctx.is_ended() {
                std::future::pending::<()>().await;
            }
        };
        tokio::select! {
            biased;
            _ = gate.done() => Ok(()),
            _ = ctx.done(), if !ignores_cancellations => {
                self.state().executions.remove(work_id);
                fail(Code::Cancelled)
            }
            () = detached => Err(WorkDetached.into()),
        }
    }
}

#[async_trait]
impl Runner for FakeRunner {
    async fn readiness(&self, _: &Ctx) -> Result<ToolReadiness> {
        Ok(ToolReadiness::default())
    }

    async fn perform(&self, ctx: &Ctx, mut input: Object, lifecycle: &Lifecycle) -> Result<WorkResult> {
        let work_id = match &lifecycle.attach {
            Some(work_id) => self.attach(work_id)?,
            None => self.start(ctx, &mut input, lifecycle).await?,
        };
        if !is_plan_or_evaluation(&input) {
            self.pass_gate(ctx, &work_id, lifecycle).await?;
        }
        let work = || Work { ctx: ctx.clone(), input, work_id: work_id.clone() };
        match self.performed.asked(work) {
            Some(answer) => Ok(WorkResult { result: answer.await?, work_id }),
            None => Err(InfrastructureFailure::new(Code::ToolUnavailable).into()),
        }
    }

    async fn assess(&self, ctx: &Ctx, input: Object, lifecycle: &Lifecycle) -> Result<RuntimeReviewResult> {
        let lifecycle = lifecycle.clone();
        match self.assessed.asked(|| Assessment { ctx: ctx.clone(), input, lifecycle }) {
            Some(answer) => answer.await,
            None => fail(Code::ToolUnavailable),
        }
    }

    async fn check(&self, ctx: &Ctx, input: Object, lifecycle: &Lifecycle) -> Result<RuntimeCheckResult> {
        let lifecycle = lifecycle.clone();
        match self.checked.asked(|| Assessment { ctx: ctx.clone(), input, lifecycle }) {
            Some(answer) => answer.await,
            None => fail(Code::ToolUnavailable),
        }
    }

    async fn recover(&self, _: &Ctx, followed: &HashSet<String>, _: CollectedRounds) -> Result<Recovery> {
        let state = self.state();
        let mut followed: Vec<String> =
            followed.iter().filter(|work_id| state.executions.contains_key(*work_id)).cloned().collect();
        followed.sort_unstable();
        Ok(Recovery { terminated: true, followed })
    }

    async fn sweep(
        &self,
        _: &Ctx,
        followed: &HashSet<String>,
        older_than_ms: i64,
        collected: CollectedRounds,
    ) -> Result<()> {
        let mut followed: Vec<String> = followed.iter().cloned().collect();
        followed.sort_unstable();
        let sweep = Sweep { followed, older_than_ms, collected };
        {
            let mut state = self.state();
            if state.sweeps_nothing {
                return Err(Unsupported.into());
            }
            state.sweeps.push(sweep.clone());
        }
        match self.swept.asked(|| sweep) {
            Some(answer) => answer.await,
            None => Ok(()),
        }
    }

    async fn observe(&self, _: &Ctx, run_id: &str, _: CollectedRounds) -> Result<Observation> {
        match self.observed.asked(|| run_id.to_owned()) {
            Some(answer) => answer.await,
            None => Err(Unsupported.into()),
        }
    }

    async fn cancel(&self, _: &Ctx, work_id: &str, collected: CollectedRounds) -> Result<bool> {
        self.cancellations.notify_one();
        self.state().cancelled.push(work_id.to_owned());
        if let Some(cancelling) = self.cancelling.asked(|| Cancellation { work_id: work_id.to_owned(), collected })
        {
            cancelling.await?;
        }
        let mut state = self.state();
        if !state.ignores_cancellations {
            state.executions.remove(work_id);
        }
        Ok(!state.ignores_cancellations)
    }
}
