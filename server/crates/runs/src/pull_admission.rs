//! The admission of pull request tasks.

use async_trait::async_trait;
use base::Result;
use cstore::{Profile, Pull, Role, Run, RunKind, RunStatus, User, WorkRequest, WorkRequestState};
use ctx::Ctx;
use delivery::pull_work_stops;
use domain::{Code, ensure};
use jsjson::{Object, Raw, Value, obj};
use platform::ensure_active;
use pull_tasks::{PullTask, PullTaskQueue};
use records::{Entry, required};
use rules::budget::{run_budget, tokens_left, used};
use tickets::passed_ticket_review;

use crate::admission::{Ended, allowance_record, request_body, request_revision, without_results};
use crate::support::{modifies_pull, named, or_null};
use crate::{Runs, is_active, values};

/// Why a queued pull request task for an older state of its pull request was cancelled.
const SUPERSEDED: &str = "PR의 현재 상태가 바뀌어 이 작업의 결과를 쓰지 않습니다.";

#[async_trait]
impl PullTaskQueue for Runs {
    /// Queues a task of one Milo pull request delivered for a request, under the actor's current authority over that request,
    /// or answers the task already queued or executing for the same remote state.
    ///
    /// The task continues the allowance of the run that delivered the pull request: a review or re-check uses active time
    /// only, while a conflict resolution or CI repair also counts as one code-modification round of the request and is
    /// admitted only while the request stands behind the pull request's change (see [`pull_work_stops`]). An exhausted
    /// allowance, for a modifying task also one whose rounds are used up, is refused with `budget_exhausted` before anything
    /// is written. A queued task for an older state of the same pull request is cancelled, since its result could never be
    /// used. The task fixes the current profile, so a re-check runs exactly the registered checks.
    async fn enqueue_pull_task(&self, ctx: &Ctx, actor: &User, project_id: &str, task: PullTask) -> Result<Raw> {
        ensure(!self.is_stopping(), Code::NotReady)?;
        let task = &task;
        let run = self.queueing(ctx, &actor.id, project_id, "run.queued", &task.pull_id, |ctx| async move {
            let ended = Ended::default();
            let run = self.admit_pull_task(&ctx, &actor.id, project_id, task, &ended).await?;
            Ok((Some(run), ended.into_runs()))
        });
        Ok(run.await?.raw().clone())
    }
}

impl Runs {
    async fn admit_pull_task(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        task: &PullTask,
        ended: &Ended,
    ) -> Result<Entry<Run>> {
        let (context, store) = (&*self.context, &*self.context.store);
        let project = context.project(ctx, actor_id, project_id, Role::Contributor).await?;
        ensure_active(&project)?;
        let pull = required::<Pull>(ctx, store, &task.pull_id).await?.value;
        ensure(pull.project_id == project_id, Code::NotFound)?;
        let delivered = self.required_run(ctx, &pull.run_id).await?;
        let request_id = named(&delivered.value.request_id).filter(|_| delivered.value.kind == RunKind::Change);
        let request = required::<WorkRequest>(ctx, store, request_id.ok_or(Code::NotReady)?).await?;
        context.own_request(ctx, actor_id, &request.value).await?;
        ensure(request.value.state != WorkRequestState::Cancelled, Code::Cancelled)?;
        // A round that commits to the pull request needs a request that still stands behind its change.
        let is_modifying = modifies_pull(task.kind);
        if is_modifying {
            let stops = pull_work_stops(ctx, store, self, &delivered.value, false).await?;
            ensure(stops.is_empty(), Code::NotReady)?;
        }

        let project_runs = self.listed_runs(ctx, Some(project_id)).await?;
        let earlier: Vec<&Entry<Run>> =
            project_runs.iter().filter(|run| is_active_task_of(&run.value, task)).collect();
        let is_same = |run: &&&Entry<Run>| {
            run.value.pull_task.as_ref().is_some_and(|earlier| earlier.fingerprint == task.fingerprint)
        };
        if let Some(same) = earlier.iter().find(is_same) {
            return Ok((*same).clone());
        }
        for stale in earlier.into_iter().filter(|run| has_not_begun(&run.value)) {
            ended.add(self.put_superseded(ctx, stale, SUPERSEDED).await?);
        }

        let limits = run_budget(&delivered.value).limits;
        let used = used(values(&project_runs), &delivered.value, self.now())?;
        let is_left = used.active_ms < limits.active_ms
            && (!is_modifying || used.rounds < limits.rounds)
            && tokens_left(values(&project_runs), &delivered.value);
        ensure(is_left, Code::BudgetExhausted)?;
        let profile = required::<Profile>(ctx, store, &project.profile_id).await?;
        ensure(profile.value.validated, Code::NotReady)?;
        ensure(task.kind != RunKind::PullCheck || !profile.value.checks.is_empty(), Code::NotReady)?;

        let entity = context.new_entity(project_id)?;
        let passed = passed_ticket_review(ctx, context, &request.value).await?;
        let snapshot = request_revision(&request, request_body(&request.value, passed.as_ref()));
        let empty = Vec::<Value>::new;
        let run = entity
            .object()
            .with("kind", task.kind.as_str())
            .with("pullTask", task_record(task))
            .with("budget", allowance_record(&delivered))
            .with("requestSnapshot", snapshot)
            .with("requestId", &request.value.id)
            .with("logicalKey", format!("pull:{}", task.pull_id))
            .with("actorId", actor_id)
            .with("originalActorId", actor_id)
            .with("resumedBy", empty())
            .with("status", RunStatus::Queued.as_str())
            .with("stage", "queued")
            .with("reason", Value::Null)
            .with("sourceSha", &task.head_sha)
            .with("baselineId", Value::or_null(project.baseline_id.as_ref()))
            .with("ontologyId", or_null(delivered.object().member("ontologyId")))
            .with("profile", profile.object())
            .with("decisionIds", empty())
            .with("decisionRevisions", empty())
            .with("basis", context.basis(ctx, &project, Some(request.object())).await?);
        self.put_run(ctx, without_results(run, None), 0.0).await
    }
}

/// Whether the run is an active task of the same kind for the same pull request.
fn is_active_task_of(run: &Run, task: &PullTask) -> bool {
    run.kind == task.kind
        && run.pull_task.as_ref().is_some_and(|earlier| earlier.pull_id == task.pull_id)
        && is_active(run.status)
}

/// Whether the task did not begin, also when it waits to be tried again after an infrastructure failure.
fn has_not_begun(run: &Run) -> bool {
    run.status == RunStatus::Queued && matches!(&*run.stage, "queued" | "retry_waiting")
}

/// The task as its run keeps it.
fn task_record(task: &PullTask) -> Object {
    let mut record = obj! {
        "pullId" => &task.pull_id,
        "headSha" => &task.head_sha,
        "baseSha" => &task.base_sha,
        "fingerprint" => &task.fingerprint,
    };
    if let Some(failures) = &task.failures {
        record.set("failures", &**failures);
    }
    record
}
