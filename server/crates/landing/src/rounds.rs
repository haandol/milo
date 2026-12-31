//! The counted rounds of a pull request that modify code: the repair of its required CI and the resolution of its
//! conflicts with the target.

use base::Result;
use cruntime::{
    RuntimeReviewEvidenceSessionProfileStage as Stage, RuntimeSnapshot, RuntimeWorkResult,
    RuntimeWorkResultStalledProcess as StalledProcess,
};
use cstore::{FileChange, Project, Pull, Run, RunKind, RunPullTask, WorkRequest};
use ctx::Ctx;
use delivery::{CONFLICT_END, CONFLICT_MIDDLE, CONFLICT_START, conflict_workspace};
use domain::{Code, ci_repair_evidence, ensure};
use jsjson::{Object, Value, obj, to_value};
use liquid::{TemplateRequest, work_instructions};
use ports::Lifecycle;
use pull_tasks::{PullTaskOutcome, hook_records, round_hooks};
use records::{Entry, listed, put, required};
use rules::budget::{run_budget, used};
use serde::Serialize;
use store::atomic;

use crate::repository::Repository;
use crate::tasks::{PullTasks, converted, recorded_usage};

/// What a CI repair round's runner reads as its request.
const REPAIR_TITLE: &str = "필수 CI 실패 수정";
const REPAIR_BODY: &str = "Required CI failed on this pull request's current head and still failed after its re-run. The \
    workspace is that head. Fix the cause the repair evidence shows without widening the change and \
    without removing, skipping or weakening any CI step, check or test. The registered checks must pass.";

/// What a conflict-resolution round's runner reads as its request.
const CONFLICT_TITLE: &str = "대상 브랜치 통합 충돌 해결";

fn conflict_body() -> String {
    format!(
        "The target branch moved after this pull request was published. The workspace is the current target \
         with the pull request's changes applied. Files containing \"{CONFLICT_START}\" show the pull request's \
         version first and the target's version after \"{CONFLICT_MIDDLE}\", ending at \"{CONFLICT_END}\". \
         Merge each such file so it keeps the intent of both versions, remove every marker, and change \
         nothing else. The registered checks must pass on the result."
    )
}

/// The summary a round's attempt keeps when the round ended without a change result.
const ENDED_WITHOUT_RESULT: &str = "The round ended without a change result.";

/// One modifying round of a pull request task.
struct Round<'a> {
    /// The commit it works from, and its tree.
    source_sha: &'a str,
    snapshot: &'a RuntimeSnapshot,
    /// What is applied on that commit before the round starts.
    changes: Vec<FileChange>,
    /// What its runner reads as the request.
    title: &'static str,
    body: String,
    repair_evidence: Option<Object>,
}

impl PullTasks {
    /// A counted repair round on the verified head whose required CI still fails. The workspace is that head; the repair
    /// evidence is the control service's record of the failing CI, provider text marked as data.
    pub(crate) async fn repair_ci(
        &self,
        ctx: &Ctx,
        run: &Run,
        task: &RunPullTask,
        project: &Project,
        head: &RuntimeSnapshot,
        lifecycle: &Lifecycle,
    ) -> Result<PullTaskOutcome> {
        ensure(head.complete, Code::NotReady)?;
        let round = Round {
            source_sha: &task.head_sha,
            snapshot: head,
            changes: Vec::new(),
            title: REPAIR_TITLE,
            body: REPAIR_BODY.to_owned(),
            repair_evidence: Some(ci_repair_evidence(task.failures.as_deref().unwrap_or_default())),
        };
        self.modify(ctx, run, task, project, &round, lifecycle).await
    }

    /// A conflict-resolution round: the code-modification runner works on the target tip with the pull request's clean
    /// changes applied and each overlapping file marked with both versions, then runs the registered checks. The round
    /// counts against the request's allowance like any other round.
    pub(crate) async fn resolve_conflicts(
        &self,
        ctx: &Ctx,
        run: &Run,
        task: &RunPullTask,
        repository: &Repository<'_>,
        lifecycle: &Lifecycle,
    ) -> Result<PullTaskOutcome> {
        let store = &*self.context.store;
        let pull = required::<Pull>(ctx, store, &task.pull_id).await?.value;
        let delivered = required::<Run>(ctx, store, &pull.run_id).await?.value;
        let base = pull.integrated_base.get().unwrap_or(&delivered.source_sha);
        let [base, head, tip] = repository.snapshots(ctx, [base, &task.head_sha, &task.base_sha]).await?;
        let round = Round {
            source_sha: &task.base_sha,
            snapshot: &tip,
            changes: conflict_workspace(&head, &tip, &base).ok_or(Code::NotReady)?,
            title: CONFLICT_TITLE,
            body: conflict_body(),
            repair_evidence: None,
        };
        self.modify(ctx, run, task, repository.project, &round, lifecycle).await
    }

    /// Works one counted modifying round of a pull request task.
    ///
    /// Its work instructions are rendered first, as a change round's are, over the request and its ticket with the
    /// request's earlier rounds as the attempt (see [`work_instructions`]): a template error ends the task before the round
    /// counts or Codex starts. The round then counts as one of the request's rounds, whatever it ends with.
    ///
    /// Whatever it ended with, it is recorded on the task as one attempt (see [`record`](Self::record)). Only a complete
    /// result within the round's isolation becomes the task's result; any other round fails the task (`tool_unavailable`),
    /// and the run scheduler stops one the runner saw cross its isolation for manual review.
    async fn modify(
        &self,
        ctx: &Ctx,
        run: &Run,
        task: &RunPullTask,
        project: &Project,
        round: &Round<'_>,
        lifecycle: &Lifecycle,
    ) -> Result<PullTaskOutcome> {
        let (store, runner) = (&*self.context.store, self.runner()?);
        let pull = required::<Pull>(ctx, store, &task.pull_id).await?.value;
        let delivered = required::<Run>(ctx, store, &pull.run_id).await?;
        let instructions = self.instructions(ctx, run).await?;
        self.count_round(ctx, run).await?;
        let input = round_input(run, project, round, &delivered, instructions)?;
        let result = runner.perform(ctx, input, lifecycle).await?.result;
        self.record(ctx, run, &result).await?;

        let candidate = &result.candidate;
        let is_usable = candidate.kind == Stage::Change
            && result.interrupted != Some(true)
            && result.isolation_violated != Some(true);
        ensure(is_usable, Code::ToolUnavailable)?;
        Ok(PullTaskOutcome {
            checks: converted(candidate.checks.as_deref().unwrap_or_default())?,
            changes: Some(converted(candidate.changes.as_deref().unwrap_or_default())?),
            usage: result.usage.as_ref().map(recorded_usage).transpose()?,
            model: Some(result.model),
            tool_version: Some(result.tool_version),
            ..PullTaskOutcome::default()
        })
    }

    async fn instructions(&self, ctx: &Ctx, run: &Run) -> Result<String> {
        let context = &*self.context;
        let store = &*context.store;
        let request = match run.request_id.as_deref().filter(|id| !id.is_empty()) {
            Some(request_id) => Some(required::<WorkRequest>(ctx, store, request_id).await?.value),
            None => None,
        };
        // The request's rounds before this one: a later step that follows the round finds it counted already.
        let earlier = self.earlier_rounds(ctx, &required::<Run>(ctx, store, &run.id).await?).await?;
        work_instructions(run, request.as_ref().map(TemplateRequest::from), earlier, &|| context.now())
    }

    /// How many rounds of the task's allowance other work than the task used.
    async fn earlier_rounds(&self, ctx: &Ctx, current: &Entry<Run>) -> Result<f64> {
        let current = &current.value;
        let runs = listed::<Run>(ctx, &*self.context.store, Some(&current.project_id)).await?;
        let used = used(runs.iter().map(|run| &run.value), current, self.context.now() as f64)?;
        Ok(used.rounds - current.rounds)
    }

    /// Counts the task's round as one of the request's rounds; none begins once those are used up (`budget_exhausted`). A
    /// later step that follows the round's execution counts nothing again.
    async fn count_round(&self, ctx: &Ctx, run: &Run) -> Result<()> {
        let context = &*self.context;
        let store = &*context.store;
        let transaction = atomic(store, ctx, |ctx| async move {
            let current = required::<Run>(&ctx, store, &run.id).await?;
            if current.value.rounds > 0.0 {
                return Ok(());
            }
            let earlier = self.earlier_rounds(&ctx, &current).await?;
            ensure(earlier < run_budget(&current.value).limits.rounds, Code::BudgetExhausted)?;
            let record = current.object().clone().with("rounds", 1).with("updatedAt", context.now());
            put::<Run>(&ctx, store, record, current.value.revision).await?;
            Ok(())
        });
        transaction.await
    }

    /// Keeps the round's record on its task as the task's one attempt, numbered among the request's rounds: the trusted
    /// runner's report of the cache use and of the workspace hooks, redacted against the project's secrets and cut, the
    /// actual checks, the summary and the round's actual changes.
    ///
    /// It is written before the round's outcome is judged, so a round that ended without a result, crossed its isolation or
    /// was not accepted keeps it too; its changes stay evidence there, since only a completed task's own changes are ever
    /// published or integrated. It names no execution: the task accepts the result only when it completes, and until then a
    /// later step may still follow the execution for it.
    async fn record(&self, ctx: &Ctx, run: &Run, result: &RuntimeWorkResult) -> Result<()> {
        let context = &*self.context;
        let store = &*context.store;
        let hooks = round_hooks(ctx, store, &run.project_id, result.hooks.as_deref().unwrap_or_default()).await?;
        let hooks = &(!hooks.is_empty()).then(|| hook_records(&hooks));
        let transaction = atomic(store, ctx, |ctx| async move {
            let current = required::<Run>(&ctx, store, &run.id).await?;
            let mut attempt = attempt(self.earlier_rounds(&ctx, &current).await? + 1.0, result)?;
            if let Some(hooks) = hooks {
                attempt.set("hooks", hooks);
            }
            let record = current.object().clone();
            let record = record.with("attempts", vec![attempt]).with("updatedAt", context.now());
            put::<Run>(&ctx, store, record, current.value.revision).await?;
            Ok(())
        });
        transaction.await
    }
}

/// What the runner is asked. Its run is one of the runtime contract's change runs: the task's own control records stay
/// out of it, and so does the project's connection.
fn round_input(
    run: &Run,
    project: &Project,
    round: &Round<'_>,
    delivered: &Entry<Run>,
    instructions: String,
) -> Result<Object> {
    let mut visible = json_object(run)?;
    for control in ["pullTask", "evaluationProbes", "evaluationUiTests", "uiTestReport"] {
        visible.delete(control);
    }
    if let Some(profile) = visible.object_mut("profile") {
        profile.set("harnessInstructions", instructions);
    }
    // Only that the request's earlier rounds ran matters to the runner, as for a change run's rounds: it then knows that a
    // missing cached workspace of the request was removed rather than never made.
    let ran = delivered.object().array("attempts").unwrap_or_default().iter().map(|attempt| {
        let [round, checks, summary] = ["round", "checks", "summary"].map(|member| attempt.member(member));
        obj! { "round" => round, "checks" => checks, "summary" => summary }
    });
    visible
        .set("kind", RunKind::Change.as_str())
        .set("sourceSha", round.source_sha)
        .set("changes", to_value(&round.changes)?)
        .set("checks", Vec::<Value>::new())
        .set("attempts", ran.collect::<Value>())
        .set("analysisSnapshot", Value::Null);
    let mut visible_project = json_object(project)?;
    visible_project.delete("connection");
    Ok(obj! {
        "run" => visible,
        "remainingMs" => run_budget(run).limits.active_ms,
        "project" => visible_project,
        "snapshot" => to_value(round.snapshot)?,
        "request" => obj! { "title" => round.title, "body" => &round.body },
        "analysis" => Value::Null,
        "decisions" => Vec::<Value>::new(),
        "ontology" => Value::Null,
        "previousFailure" => Value::Null,
        "repairEvidence" => Value::or_null(round.repair_evidence.as_ref()),
    })
}

fn json_object(record: &impl Serialize) -> Result<Object> {
    let Value::Object(object) = to_value(record)? else { return Err(Code::InternalError.into()) };
    Ok(object)
}

/// The attempt a round of this number leaves, without its workspace hooks.
fn attempt(number: f64, result: &RuntimeWorkResult) -> Result<Object> {
    let candidate = &result.candidate;
    let change = Some(candidate).filter(|candidate| candidate.kind == Stage::Change);
    let checks = change.and_then(|change| change.checks.as_deref()).unwrap_or_default();
    let summary = change.and_then(|change| change.summary.as_deref()).unwrap_or(ENDED_WITHOUT_RESULT);
    let mut attempt = obj! { "round" => number, "checks" => to_value(checks)?, "summary" => summary };
    if let Some(changes) = change.and_then(|change| change.changes.as_ref()) {
        attempt.set("changes", to_value(changes)?);
    }
    if result.stalled == Some(true) {
        let process = result.stalled_process.unwrap_or(StalledProcess::Modifying);
        attempt.set("stalled", true).set("stalledProcess", process.as_str());
    }
    if result.isolation_violated == Some(true) {
        attempt.set("isolationViolated", true);
    }
    if let Some(workspace) = &result.workspace {
        attempt.set("workspace", to_value(workspace)?);
    }
    Ok(attempt)
}
