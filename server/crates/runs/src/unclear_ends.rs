//! Work whose end could not be confirmed: reads establish its end, or an administrator settles it.

use std::slice::from_ref;

use base::Result;
use cstore::{Project, ProjectStatus, Role, Run, RunStatus, WorkRequest};
use ctx::Ctx;
use domain::{Code, ensure, fail};
use jsjson::{Object, Value, obj};
use ports::{Observation, Unsupported};
use records::{Entry, listed_objects, stored};
use rules::budget::{ended_active_time, run_budget, tokens_reached};
use runs_results::used_allowance;
use store::{Kind, atomic};

use crate::round_ends::{TIME_EXHAUSTED_REASON, TOKENS_EXHAUSTED_REASON, is_cancelled};
use crate::support::{Collecting, ENDED_REASON, HELD_REASON, named, stopped_held};
use crate::{Runs, values};

/// An administrator's settlement of an unconfirmed end: the run revision they reviewed and why.
#[derive(Clone, Debug, PartialEq)]
pub struct Settlement {
    pub revision: f64,
    pub reason: String,
}

impl Runs {
    /// Reads again, by status and output only, the executions of work whose end could not be confirmed (unknown in stage
    /// `termination_unknown`); nothing is started, cancelled or stopped. Work whose every execution is confirmed ended leaves
    /// unknown as that end says (see [`ended_record`](Runs::ended_record)) and frees its place and repository write
    /// reservation; work that cannot be confirmed keeps both. Work the confirmation ends counts as finished once; reading it
    /// again counts nothing. Without a runner that can read executions again nothing changes.
    pub async fn confirm_ends(&self, ctx: &Ctx) -> Result<()> {
        if self.context.runner.is_none() || self.is_stopping() {
            return Ok(());
        }
        for run in self.listed_runs(ctx, None).await? {
            if !is_unconfirmed(&run.value) || self.running_work(&run.value.id).is_some() {
                continue;
            }
            // An execution whose output the read collected is closed whatever the run's end: its round is traced.
            let collected = Collecting::default();
            let confirmed = self.confirm_end(ctx, &run.value, &collected).await;
            self.trace_collected(ctx, &collected).await;
            if !confirmed? {
                break;
            }
        }
        Ok(())
    }

    /// Confirms one unclear end when its executions are read as ended. Answers false when the runner cannot read executions
    /// again at all.
    async fn confirm_end(&self, ctx: &Ctx, run: &Run, collected: &Collecting) -> Result<bool> {
        match self.observed(ctx, &run.id, collected).await {
            Ok(None) => return Ok(false),
            Ok(Some(Observation::Ended)) => {}
            // A read that fails, or finds no end, confirms nothing; a later pass reads again.
            Ok(Some(_)) | Err(_) => return Ok(true),
        }
        let store = &*self.context.store;
        let confirming = atomic(store, ctx, |ctx| async move {
            let current = self.required_run(&ctx, &run.id).await?;
            if current.value.revision != run.revision {
                return Ok(None);
            }
            let mut ended = self.ended_record(&ctx, &current).await?;
            ended.set("settlement", Value::Null).set("updatedAt", self.now());
            let ended = self.put_run(&ctx, ended, current.value.revision).await?;
            let Run { project_id, actor_id, id, .. } = &current.value;
            store.audit(&ctx, project_id, actor_id, "run.end_confirmed", id, self.context.now())?;
            Ok(Some(ended))
        });
        if let Some(ended) = confirming.await? {
            self.observe_ends(from_ref(&ended));
        }
        // Held work whose hold was released before its end showed continues now.
        self.continue_released(ctx, &run.id).await;
        Ok(true)
    }

    /// Reads the run's executions again through the runner; None when it cannot read executions again.
    async fn observed(&self, ctx: &Ctx, run_id: &str, collected: &Collecting) -> Result<Option<Observation>> {
        let Some(runner) = &self.context.runner else { return Ok(None) };
        match runner.observe(ctx, run_id, collected.reporter()).await {
            Err(error) if error.has::<Unsupported>() => Ok(None),
            observed => observed.map(Some),
        }
    }

    /// The record of stopped work whose end is now established, ended as its execution would have ended it: cancelled, or held
    /// when only its request's hold stopped it (released since or not), when its cancellation is recorded, its project is no
    /// longer active or its request was cancelled; `budget_exhausted` once its active-time allowance is used up or its
    /// allowance recorded its token limit; and otherwise waiting for its owner in stage `interrupted`, as restart recovery
    /// leaves it. Its recorded active time and rounds stay as they are.
    async fn ended_record(&self, ctx: &Ctx, current: &Entry<Run>) -> Result<Object> {
        let (run, store) = (&current.value, &*self.context.store);
        let request = match named(&run.request_id) {
            Some(id) => stored::<WorkRequest>(ctx, store, id).await?.map(|request| request.value),
            None => None,
        };
        let project = stored::<Project>(ctx, store, &run.project_id).await?;
        let is_active = project.is_some_and(|project| project.value.status == ProjectStatus::Active);
        let (status, stage, reason) = if stopped_held(run, request.as_ref(), is_active) {
            (RunStatus::Cancelled, "held", HELD_REASON)
        } else if is_cancelled(run, request.as_ref(), is_active) {
            (RunStatus::Cancelled, "cancelled", "cancelled")
        } else if let Some(reason) = self.spent_allowance(ctx, run).await {
            (RunStatus::Failed, "budget_exhausted", reason)
        } else {
            (RunStatus::AwaitingUser, "interrupted", ENDED_REASON)
        };
        let ended = current.object().clone();
        let ended = ended.with("status", status.as_str()).with("stage", stage).with("reason", reason);
        Ok(ended_active_time(ended, run, self.now()))
    }

    /// Why the run's allowance leaves nothing; None while it leaves something. Usage that cannot be read ends nothing.
    async fn spent_allowance(&self, ctx: &Ctx, run: &Run) -> Option<&'static str> {
        let used = used_allowance(ctx, &self.context, run).await;
        if used.is_ok_and(|used| used.active_ms >= run_budget(run).limits.active_ms) {
            return Some(TIME_EXHAUSTED_REASON);
        }
        let runs = self.listed_runs(ctx, Some(&run.project_id)).await.ok()?;
        tokens_reached(values(&runs), run).then_some(TOKENS_EXHAUSTED_REASON)
    }

    /// An administrator's settlement of work whose end reads could not confirm (unknown in stage `termination_unknown`), after
    /// the administrator checked the provider: the work ends as its established end says, its unfinished execution records are
    /// closed, and its place and repository write reservation are freed.
    ///
    /// Only a current project administrator may settle it, at the revision they reviewed, with a reason. Right before, its
    /// executions are read once more: one seen still running refuses the settlement (`conflict`), and so does a read that fails
    /// (`provider_unavailable`); either changes nothing. The settlement keeps who, when and why on the run, and the audit
    /// records it. Work the settlement ends counts as finished once. Work that ends held after its hold was released resumes at
    /// once. Answers the run as stored afterwards.
    pub async fn settle_end(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        run_id: &str,
        settlement: &Settlement,
    ) -> Result<Entry<Run>> {
        self.context.project(ctx, actor_id, project_id, Role::Admin).await?;
        let target = self.required_run(ctx, run_id).await?.value;
        ensure(target.project_id == project_id, Code::NotFound)?;
        ensure(is_unconfirmed(&target), Code::NotReady)?;
        ensure(target.revision == settlement.revision, Code::Conflict)?;
        // An execution whose output the last read collected is closed whether or not the settlement holds.
        let collected = Collecting::default();
        let settled = self.settle_observed(ctx, actor_id, &target, settlement, &collected).await;
        self.trace_collected(ctx, &collected).await;
        settled
    }

    /// Settles the end once the run's admission is checked.
    async fn settle_observed(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        target: &Run,
        settlement: &Settlement,
        collected: &Collecting,
    ) -> Result<Entry<Run>> {
        let (context, store) = (&*self.context, &*self.context.store);
        let (project_id, run_id) = (&*target.project_id, &*target.id);
        match self.observed(ctx, run_id, collected).await {
            Ok(Some(Observation::Running)) => return fail(Code::Conflict),
            Ok(_) => {}
            Err(_) => return fail(Code::ProviderUnavailable),
        }
        let reason = &store.redact(ctx, project_id, &settlement.reason).await?;
        let settling = context.write(ctx, actor_id, project_id, "run.end_settled", run_id, |ctx| async move {
            context.project(&ctx, actor_id, project_id, Role::Admin).await?;
            let current = self.required_run(&ctx, run_id).await?;
            ensure(current.value.revision == settlement.revision, Code::Conflict)?;
            self.close_executions(&ctx, project_id, run_id).await?;
            let settled = self
                .ended_record(&ctx, &current)
                .await?
                .with("settlement", obj! { "actorId" => actor_id, "at" => self.now(), "reason" => reason });
            self.put_run(&ctx, settled.with("updatedAt", self.now()), current.value.revision).await
        });
        let settled = settling.await?;
        self.observe_ends(from_ref(&settled));
        // Held work whose hold was released meanwhile continues as the release would have continued it.
        self.continue_released(ctx, run_id).await;
        self.required_run(ctx, run_id).await
    }

    /// Records the run's executions as finished: they no longer hold a runtime session's place once its end is settled.
    async fn close_executions(&self, ctx: &Ctx, project_id: &str, run_id: &str) -> Result<()> {
        let store = &*self.context.store;
        for execution in listed_objects(ctx, store, Kind::RuntimeExecutions, Some(project_id)).await? {
            let is_own = execution.string("runId").is_some_and(|recorded| recorded == run_id);
            let is_finished = execution.string("state").is_some_and(|state| state == "finished");
            if !is_own || (is_finished && execution.truthy("terminated")) {
                continue;
            }
            let revision = execution.number("revision").unwrap_or_default() as i64;
            let closed = execution.with("state", "finished").with("terminated", true).with("updatedAt", self.now());
            store.put(ctx, Kind::RuntimeExecutions, closed.to_json().into(), revision).await?;
        }
        Ok(())
    }
}

/// Whether the run's end could not be confirmed.
fn is_unconfirmed(run: &Run) -> bool {
    run.status == RunStatus::Unknown && run.stage == "termination_unknown"
}
