//! The checks an admitted run passes again before each start and round, and the authority over a run's lifecycle.

use base::Result;
use cruntime::Limits;
use cstore::{
    Baseline, BaselineStatus, Project, Pull, Review, Role, Run, RunKind, RunPhase, WorkRequest, WorkRequestState,
};
use ctx::Ctx;
use delivery::{PullWorkStop, pull_work_stops};
use domain::{
    Code, DevelopmentCheck, MalformedProfile, Stage, WorkflowDefinition, WorkflowProfile, ensure, validate_workflow,
};
use jsjson::Object;
use platform::ensure_active;
use records::{Entry, required};
use review::ensure_review_admission;
use reviewtier::is_pull_task;
use rules::budget::{run_budget, tokens_left, used};
use serde::Deserialize;

use crate::support::{modifies_pull, named, refuse_by_decomposition};
use crate::{Runs, values};

/// The workflow a profile as stored permits (see [`validate_workflow`]): its explicit workflow, or its stages' built-in
/// contracts without one. A profile whose structure the contract refuses fails with [`MalformedProfile`], which is no public
/// failure.
pub(crate) fn profile_workflow(profile: &Object) -> Result<WorkflowDefinition> {
    #[derive(Deserialize)]
    #[serde(default)]
    #[derive(Default)]
    struct Judged {
        stages: Vec<Stage>,
        checks: Vec<DevelopmentCheck>,
        limits: Limits,
    }
    let judged = jsjson::from_value(profile.into());
    let Judged { stages, checks, limits } = judged.map_err(|error| MalformedProfile(error.to_string()))?;
    let workflow = profile.get("workflow").filter(|workflow| !workflow.is_undefined()).cloned();
    validate_workflow(&WorkflowProfile { stages, checks, limits, workflow })
}

/// The run's own profile as stored.
pub(crate) fn run_profile(run: &Entry<Run>) -> Object {
    run.object().object("profile").cloned().unwrap_or_default()
}

impl Runs {
    /// Checks a run's current authority, project state, budget and fixed basis: before queued work starts, before every
    /// round, when the runner parks the run for a worker and again before the model starts. A replaced input revision is
    /// refused with `conflict` at each of these points: only the model call already in progress keeps its input.
    ///
    /// `is_given` marks the two checks made around such a call, the periodic check of running work and the check before its
    /// result is accepted. Code work needs its request to be ready; a request returned to analysis or decision confirmation
    /// admits no further rounds, and neither does a CI repair or conflict-resolution round of a pull request its request no
    /// longer stands behind. The decomposition rules hold at each point too: a split request does no work of its own, an
    /// unstarted subtask of a cancelled parent is not claimed, and a subtask's code work waits for the subtasks it depends on.
    pub(crate) async fn check_admission(&self, ctx: &Ctx, run: &Entry<Run>, is_given: bool) -> Result<()> {
        let context = &*self.context;
        let kind = run.value.kind;
        // An evaluation finishes the build already admitted, on its admitted input, at every step that admits it.
        let is_in_progress = is_given || (kind == RunKind::Change && run.value.phase == Some(RunPhase::Evaluating));
        profile_workflow(&run_profile(run))?;
        let actor = context.user(ctx, &run.value.actor_id).await?;
        if let Some(request_id) = named(&run.value.request_id) {
            self.check_request(ctx, &run.value, request_id, is_in_progress).await?;
        }
        let project = self.run_authority(ctx, &actor.id, &run.value).await?;
        ensure_active(&project)?;
        // Turning the ontology off also stops generation queued, waiting or resumed before the change.
        ensure(kind != RunKind::Ontology || project.ontology_enabled, Code::NotReady)?;
        if kind == RunKind::Review {
            self.check_review(ctx, &actor.id, &run.value).await?;
        }
        ensure(!run.value.cancel_requested, Code::Cancelled)?;

        // The allowance's active time and tokens are judged from one list of the project's runs.
        let runs = self.listed_runs(ctx, Some(&run.value.project_id)).await?;
        let used = used(values(&runs), &run.value, self.now())?;
        ensure(used.active_ms < run_budget(&run.value).limits.active_ms, Code::BudgetExhausted)?;
        // New model work needs tokens left; the call in progress and its result are not cut short by them.
        ensure(is_given || tokens_left(values(&runs), &run.value), Code::BudgetExhausted)?;
        ensure(run.value.basis == context.run_basis(ctx, &project, &run.value).await?, Code::Conflict)?;
        // A pull request review judges a stale baseline itself, as unmapped business meaning.
        if !matches!(kind, RunKind::Baseline | RunKind::Review) && !is_pull_task(kind) {
            let baseline_id = named(&project.baseline_id).ok_or(Code::NotReady)?;
            let baseline = required::<Baseline>(ctx, &*context.store, baseline_id).await?;
            ensure(baseline.value.status == BaselineStatus::Adopted, Code::NotReady)?;
        }
        // A benchmark replay reuses its case's decisions as fixed history and an improvement request needs none: neither
        // implements a current ticket request.
        if kind == RunKind::Change && run.value.benchmark.is_none() && run.value.improvement.is_none() {
            return self.approvals.assert_frozen_decisions(ctx, &run.value).await;
        }
        Ok(())
    }

    /// Checks that the run's request still admits its work.
    async fn check_request(&self, ctx: &Ctx, run: &Run, request_id: &str, is_in_progress: bool) -> Result<()> {
        let (context, store) = (&*self.context, &*self.context.store);
        let request = required::<WorkRequest>(ctx, store, request_id).await?.value;
        ensure(request.state != WorkRequestState::Cancelled, Code::Cancelled)?;
        if !is_in_progress && run.kind != RunKind::Review {
            ensure(requests::successor_revision(ctx, store, &request).await?.is_none(), Code::Conflict)?;
        }
        ensure(run.kind != RunKind::Change || request.state == WorkRequestState::Ready, Code::NotReady)?;
        refuse_by_decomposition(ctx, context, &request, run.kind, is_in_progress).await?;
        // A CI repair or conflict-resolution round commits to the pull request only while its request stands behind the
        // change. A hold is not refused here: held work is not claimed, and running work it stopped ends held.
        if let Some(task) = run.pull_task.as_ref().filter(|_| modifies_pull(run.kind)) {
            let pull = required::<Pull>(ctx, store, &task.pull_id).await?.value;
            let delivered = self.required_run(ctx, &pull.run_id).await?.value;
            let stops = pull_work_stops(ctx, store, self, &delivered, false).await?;
            ensure(stops.iter().all(|stop| *stop == PullWorkStop::Held), Code::NotReady)?;
        }
        Ok(())
    }

    /// Checks that the review the run works still is the run's, and that the actor may still review it.
    async fn check_review(&self, ctx: &Ctx, actor_id: &str, run: &Run) -> Result<()> {
        let review_id = named(&run.review_id).filter(|_| run.review_snapshot.is_some());
        let review = required::<Review>(ctx, &*self.context.store, review_id.ok_or(Code::NotReady)?).await?.value;
        let is_own = review.run_id.as_ref() == Some(&run.id) && Some(review.generation) == run.review_generation;
        ensure(is_own, Code::Conflict)?;
        ensure_review_admission(ctx, &self.context, actor_id, &review).await
    }

    /// The run's project under the actor's current authority over the run's lifecycle: queueing, starting, every round,
    /// resuming and cancelling. Business-model generation belongs to an administrator or a designated domain expert, who must
    /// also own the request when the generation is tied to one; other request work belongs to the request's owner and other
    /// project preparation to an administrator.
    pub(crate) async fn run_authority(&self, ctx: &Ctx, actor_id: &str, run: &Run) -> Result<Project> {
        let context = &*self.context;
        let request = match named(&run.request_id) {
            Some(id) => Some(required::<WorkRequest>(ctx, &*context.store, id).await?.value),
            None => None,
        };
        if run.kind == RunKind::Ontology {
            let project = context.business_model_owner(ctx, actor_id, &run.project_id).await?;
            if let Some(request) = &request {
                context.own_request(ctx, actor_id, request).await?;
            }
            return Ok(project);
        }
        match &request {
            Some(request) => context.own_request(ctx, actor_id, request).await,
            None => context.project(ctx, actor_id, &run.project_id, Role::Admin).await,
        }
    }
}
