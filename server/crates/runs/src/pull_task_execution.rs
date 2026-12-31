//! The execution of an admitted pull request task.

use std::sync::{Arc, Mutex};

use base::{Error, Result};
use cstore::{Run, RunStatus};
use ctx::Ctx;
use domain::{Code, ensure};
use jsjson::{Object, Value, to_value};
use ports::infrastructure_failure;
use pull_tasks::PullTaskOutcome;
use rules::budget::{ended_active_ms, ended_active_time, run_budget};
use runs_results::used_allowance;
use store::atomic;

use crate::Runs;
use crate::callbacks::{Work, WorkCallbacks};
use crate::execution::Segment;
use crate::support::{InfrastructureRetry, modifies_pull};

impl Runs {
    /// One pull request task inside the claimed place: the executor runs it under the same admission checks, active-time timer
    /// and termination grace as workflow work.
    ///
    /// While the runner waits for a free worker the task is parked as queued in `worker_waiting` without consuming active time,
    /// and a modifying round (a conflict resolution or CI repair, which counts itself when it begins) hands its round back; it
    /// starts only after its admission holds again and, for a modifying round, a round of the request is left to take back.
    /// Work the runner confirms never started gives its round back too and is retried later. The result is accepted only while
    /// the admission still holds and the allowance is not used up, and it is recorded together with the active time that ends
    /// the execution; the audit records `run.completed`.
    pub(crate) async fn execute_pull_task(&self, segment: &Arc<Segment>) -> Result<()> {
        let (ctx, run_id) = (&segment.ctx, &*segment.run_id);
        let executor = self.executor().ok_or(Code::NotReady)?;
        let begun = self.change_run(ctx, run_id, |current| {
            let begun = current.object().clone().with("stage", current.value.kind.as_str());
            Some(begun.with("updatedAt", self.now()))
        });
        let run = begun.await?.ok_or(Code::InternalError)?.value;
        // What the task begins with, as a change run's round: an infrastructure failure gives back the active time it used, and
        // a followed execution's active period began when that execution started.
        let attach = segment.step.attach.clone();
        let active_ms = if attach.is_some() { run.active_ms } else { ended_active_ms(&run, self.now()) };
        let callbacks = WorkCallbacks {
            segment: segment.clone(),
            stage: run.kind.as_str(),
            work: Work::PullTask,
            parked: Mutex::default(),
        };
        // Every round the task's executor runs under this lifecycle reports its model calls to the task's trace; a later step's
        // executor follows the execution its earlier step started for the task.
        let lifecycle = callbacks.lifecycle(attach);
        let outcome = match executor.run(&segment.signalled(), &run, &lifecycle).await {
            Ok(outcome) => outcome,
            Err(failure) => return Err(self.failed_task(segment, &run, active_ms, failure).await?),
        };
        ensure(!segment.execution.is_aborted(), Code::Cancelled)?;
        self.accept_task(ctx, run_id, &outcome).await
    }

    /// How a task that failed goes on. The runner confirms that work it failed to start never started: a modifying round gives
    /// back the round it began with, and the task is tried again later, as a change run's round is, unless it was stopped in
    /// the meantime.
    async fn failed_task(&self, segment: &Segment, run: &Run, active_ms: f64, failure: Error) -> Result<Error> {
        let code = match infrastructure_failure(&failure) {
            Some(code) if !segment.execution.is_aborted() => code,
            _ => return Ok(failure),
        };
        let mut rounds = run.rounds;
        if modifies_pull(run.kind) {
            rounds = 0.0;
            let handing_back = self.change_run(&segment.ctx, &run.id, |current| {
                let handed_back = || current.object().clone().with("rounds", 0.0).with("updatedAt", self.now());
                (current.value.rounds > 0.0).then(handed_back)
            });
            handing_back.await?;
        }
        Ok(InfrastructureRetry { code, active_ms, rounds, is_window: false }.into())
    }

    async fn accept_task(&self, ctx: &Ctx, run_id: &str, outcome: &PullTaskOutcome) -> Result<()> {
        let store = &*self.context.store;
        let accepting = atomic(store, ctx, |ctx| async move {
            let current = self.required_run(&ctx, run_id).await?;
            let run = &current.value;
            self.check_admission(&ctx, &current, true).await?;
            ensure(run.status == RunStatus::Running, Code::Conflict)?;
            let used = used_allowance(&ctx, &self.context, run).await?;
            ensure(used.active_ms < run_budget(run).limits.active_ms, Code::BudgetExhausted)?;
            let now = self.now();
            let mut completed = ended_active_time(current.object().clone(), run, now);
            completed.extend(self.task_answer(outcome)?);
            completed
                // Only consecutive infrastructure failures count towards the next wait.
                .set("retry", Value::Null)
                .set("status", RunStatus::Completed.as_str())
                .set("stage", "completed")
                .set("reason", Value::Null)
                .set("updatedAt", now);
            self.put_run(&ctx, completed, run.revision).await?;
            store.audit(&ctx, &run.project_id, &run.actor_id, "run.completed", run_id, self.context.now())
        });
        accepting.await
    }

    /// What a task's answer sets on its run: its checks, the pull request review when there is one, the changes, model, tool
    /// version and usage, then the rounds, improvement and attempts it reports.
    fn task_answer(&self, outcome: &PullTaskOutcome) -> Result<Object> {
        if let Some(answer) = self.seams.get().and_then(|seams| seams.pull_task_object.as_ref()) {
            return Ok(answer(outcome));
        }
        let PullTaskOutcome {
            checks,
            pull_review,
            model,
            tool_version,
            usage,
            changes,
            rounds,
            improvement,
            attempts,
        } = outcome;
        let mut answer = Object::new().with("checks", to_value(checks)?);
        if let Some(pull_review) = pull_review {
            answer.set("pullReview", to_value(pull_review)?);
        }
        if let Some(changes) = changes {
            answer.set("changes", to_value(changes)?);
        }
        answer
            .set("model", Value::or_null(model.as_deref()))
            .set("toolVersion", Value::or_null(tool_version.as_deref()))
            .set("usage", to_value(usage)?);
        if let Some(rounds) = rounds {
            answer.set("rounds", *rounds);
        }
        if let Some(improvement) = improvement {
            answer.set("improvement", to_value(improvement)?);
        }
        if let Some(attempts) = attempts {
            answer.set("attempts", to_value(attempts)?);
        }
        Ok(answer)
    }
}
