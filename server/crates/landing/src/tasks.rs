//! Runs the pull request tasks the run scheduler admits. The modifying rounds are in [`crate::rounds`].

use std::sync::Arc;

use async_trait::async_trait;
use base::Result;
use cruntime::RuntimeSnapshot;
use cstore::{
    BusinessScenario, BusinessVerificationScenarioEvidence, HookResultStatus, Profile, Project, Pull, RemotePull,
    ReviewRevision, Run, RunAttempt, RunKind, RunPullReview, Usage,
};
use ctx::Ctx;
use delivery::reviewed_pull;
use domain::{Code, ensure};
use jsjson::{Object, Value, from_value, obj, to_value};
use platform::Context;
use ports::{Lifecycle, Runner};
use pull_tasks::{PullTaskExecutor, PullTaskOutcome, round_hooks};
use records::required;
use rules::budget::run_budget;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::repository::Repository;

/// What a pull request review reads from the review feature, which owns rubrics and the adopted model's review input.
#[async_trait]
pub trait PullReviewInputs: Send + Sync {
    /// The rubric of the project's active review policy; null when none is active.
    async fn active_rubric(&self, ctx: &Ctx, project_id: &str) -> Result<Value>;
    /// The adopted model's input for reviewing the pull request; null for none.
    async fn ontology(&self, ctx: &Ctx, project: &Project, remote: &RemotePull) -> Result<Value>;
}

/// Runs the pull request tasks the run scheduler admits: reviews, re-checks, required-CI repair rounds and
/// conflict-resolution rounds.
pub struct PullTasks {
    pub(crate) context: Arc<Context>,
    inputs: Arc<dyn PullReviewInputs>,
}

impl PullTasks {
    pub fn new(context: Arc<Context>, inputs: Arc<dyn PullReviewInputs>) -> PullTasks {
        PullTasks { context, inputs }
    }

    pub(crate) fn runner(&self) -> Result<&dyn Runner> {
        Ok(self.context.runner.as_deref().ok_or(Code::ToolUnavailable)?)
    }

    /// Runs the registered checks on the task's head with the language tools the pinned profile declares, as a round's
    /// checks do. The tools' installation is repository output, kept as the task's one attempt only redacted and cut.
    async fn check(
        &self,
        ctx: &Ctx,
        run: &Run,
        head: &RuntimeSnapshot,
        lifecycle: &Lifecycle,
    ) -> Result<PullTaskOutcome> {
        let mut input = obj! { "snapshot" => to_value(head)?, "checks" => to_value(&run.profile.checks)? };
        add_tools(&mut input, &run.profile)?;
        input.set("remainingMs", run_budget(run).limits.active_ms).set("scope", scope(run));
        let result = self.runner()?.check(ctx, input, lifecycle).await?;

        let checks: Vec<_> = converted(&result.checks)?;
        let reported = result.hooks.as_deref().unwrap_or_default();
        let hooks = round_hooks(ctx, &*self.context.store, &run.project_id, reported).await?;
        let attempts = (!hooks.is_empty()).then(|| {
            let is_installed = hooks.iter().all(|hook| hook.status == HookResultStatus::Passed);
            let summary = if is_installed {
                "Installed the declared language tools and ran the registered checks."
            } else {
                "The declared language tools could not be installed; no registered check ran."
            };
            vec![RunAttempt {
                round: run.rounds,
                checks: checks.clone(),
                summary: summary.to_owned(),
                hooks: Some(hooks.into_iter().map(Into::into).collect()),
                ..RunAttempt::default()
            }]
        });
        Ok(PullTaskOutcome { checks, attempts, ..PullTaskOutcome::default() })
    }

    /// Assesses the task's head with the active rubric, the adopted model's input, the request and the scenarios of the
    /// delivered run. Those its evaluation accepted without execution evidence are the review's to judge from the code.
    async fn review(
        &self,
        ctx: &Ctx,
        run: &Run,
        pull_id: &str,
        project: &Project,
        head: &RuntimeSnapshot,
        lifecycle: &Lifecycle,
    ) -> Result<PullTaskOutcome> {
        let store = &*self.context.store;
        let pull = required::<Pull>(ctx, store, pull_id).await?.value;
        let delivered = required::<Run>(ctx, store, &pull.run_id).await?.value;
        let rubric = self.inputs.active_rubric(ctx, &project.id).await?;
        let ontology = self.inputs.ontology(ctx, project, &pull.remote).await?;
        let request = run.request_snapshot.get();
        let request = request.map(|request| obj! { "title" => &request.title, "body" => &request.body });
        let input = obj! {
            "snapshot" => to_value(head)?,
            "pull" => to_value(&reviewed_pull(&pull.remote))?,
            "rubric" => rubric,
            "ontology" => ontology,
            "request" => Value::or_null(request),
            "behaviors" => behaviors(&delivered),
            "remainingMs" => run_budget(run).limits.active_ms,
            "scope" => scope(run),
        };
        let result = self.runner()?.assess(ctx, input, lifecycle).await?;
        let revision = ReviewRevision {
            profile_id: run.profile.id.clone(),
            profile_revision: run.profile.revision,
            model: result.model.clone(),
        };
        Ok(PullTaskOutcome {
            pull_review: Some(RunPullReview { review: converted(&result.review)?, revision }),
            usage: result.usage.as_ref().map(recorded_usage).transpose()?,
            model: Some(result.model),
            tool_version: Some(result.tool_version),
            ..PullTaskOutcome::default()
        })
    }
}

#[async_trait]
impl PullTaskExecutor for PullTasks {
    /// Runs one admitted task. The head is read first and must be the task's exact head (`conflict`).
    async fn run(&self, ctx: &Ctx, run: &Run, lifecycle: &Lifecycle) -> Result<PullTaskOutcome> {
        let task = run.pull_task.as_ref().ok_or(Code::InvalidInput)?;
        let project = &required::<Project>(ctx, &*self.context.store, &run.project_id).await?.value;
        let repository = &Repository::open(ctx, &self.context, project).await?;
        let head = &repository.snapshot(ctx, &task.head_sha).await?;
        ensure(head.sha == task.head_sha, Code::Conflict)?;
        match run.kind {
            RunKind::PullCheck => self.check(ctx, run, head, lifecycle).await,
            RunKind::PullLand => self.resolve_conflicts(ctx, run, task, repository, lifecycle).await,
            RunKind::PullRepair => self.repair_ci(ctx, run, task, project, head, lifecycle).await,
            _ => self.review(ctx, run, &task.pull_id, project, head, lifecycle).await,
        }
    }
}

/// Adds the declared language tools and how long their installation may take.
fn add_tools(input: &mut Object, profile: &Profile) -> Result<()> {
    let Some(factory) = &profile.factory else { return Ok(()) };
    if let Some(tools) = &factory.tools {
        input.set("tools", to_value(tools)?);
    }
    if let Some(timeout_ms) = factory.hooks.as_ref().and_then(|hooks| hooks.timeout_ms) {
        input.set("toolsTimeoutMs", timeout_ms);
    }
    Ok(())
}

/// Who a runtime execution belongs to.
fn scope(run: &Run) -> Object {
    obj! { "projectId" => &run.project_id, "actorId" => &run.actor_id, "runId" => &run.id }
}

/// The delivered run's scenarios as a review judges them, naming those accepted without execution evidence.
fn behaviors(delivered: &Run) -> Value {
    let work = delivered.analysis_snapshot.get().and_then(|analysis| analysis.work_scope.as_ref());
    let verified = delivered.business_verification.as_ref().map(|verification| &*verification.scenarios);
    let is_unexecuted = |scenario: &BusinessScenario| {
        let verified = verified.unwrap_or_default().iter().find(|verified| verified.id == scenario.id);
        verified.and_then(|verified| verified.evidence) == Some(BusinessVerificationScenarioEvidence::Unexecuted)
    };
    let behavior = |scenario: &BusinessScenario| {
        let mut behavior = obj! {
            "scenarioId" => &scenario.id,
            "criterion" => &scenario.criterion,
            "expectedOutcome" => &scenario.expected_outcome,
        };
        if is_unexecuted(scenario) {
            behavior.set("unexecuted", true);
        }
        behavior
    };
    work.map(|work| &*work.scenarios).unwrap_or_default().iter().map(behavior).collect()
}

/// A runtime's value as the same value of the record contract.
pub(crate) fn converted<T: DeserializeOwned>(value: &(impl Serialize + ?Sized)) -> Result<T> {
    Ok(from_value(to_value(value)?)?)
}

/// A task's reported usage with its cached input kept only as a part of its input: a report of more cached input than
/// input is not counted as cached.
pub(crate) fn recorded_usage(reported: &impl Serialize) -> Result<Usage> {
    let mut usage: Usage = converted(reported)?;
    usage.cached_input_tokens = usage.cached_input_tokens.filter(|cached| *cached <= usage.input_tokens);
    Ok(usage)
}
