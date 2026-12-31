use base::Result;
use cruntime::RuntimeSnapshot;
use cstore::{
    BusinessVerification, BusinessVerificationVerdict, FileChange, Run, RunImprovement, RunPhase, RunStatus,
    RuntimeExecutionProcess,
};
use ctx::Ctx;
use domain::{
    CheckResult, DevelopmentCheck, FACTORY_PATH, change_checks_held, is_protected_path, registered_check,
    repeats_failure, requires_new_test,
};
use factory_loop_domain::{
    ChangeEnforcement, ImprovementChanges, batch_weakening, enforced_point, enforcement_of, improvement_changes,
    unenforced_points,
};
use jsjson::{Object, Value, obj};
use platform::Context;
use pull_tasks::{StoredHook, hook_records};
use records::put;
use review_domain::{BusinessChange, verify_business_change};
use rules::budget::{Used, ended_active_time, ended_despite_hold, run_budget};
use work_domain::runs::{MISSING_TEST_REASON, Progress, repeated_failure_reason, round_progress};

use crate::hooks::reported_hooks;
use crate::phases::{fixed_analysis, request_of, stalled_reason};
use crate::results::{Answer, SCOPE_REVIEW, return_to_decision};
use crate::screens::keep_screens;
use crate::usage::used_allowance;
use crate::values::{items, or_null, read, read_list, text};
use crate::verification::verification_record;

const CHECKS_FAILED_REASON: &str = "등록 개발 검사가 통과하지 않았습니다.";

/// Records one completed build of a change run. `recorded` is the run's record with the accounting of its result. The
/// writes are the caller's transaction's.
///
/// - A build outside the approved scope, stalled or not, keeps its changes as evidence on its attempt, leaves the
///   checkpoint where it was and returns the request to the confirmation of its decision.
/// - Any other build becomes the checkpoint. One whose registered checks all passed with changes goes on to its evaluation,
///   one without changes is done, and one that failed its checks or stalled is built again within the allowance, unless it
///   failed as the rounds just before it did. A stalled build never passes, and its reason names the process that stalled.
/// - A build that changes behavior adds a test of it. An improvement request's build stays inside the files an improvement
///   may change, and records what it weakens.
///
/// Captured preview screens are kept as records of their own, and the earlier build's UI test report leaves the run.
pub(crate) async fn accept_change(
    ctx: &Ctx,
    context: &Context,
    answer: Answer<'_>,
    recorded: Object,
    is_workflow_complete: bool,
) -> Result<()> {
    let Answer { run, result, snapshot, .. } = answer;
    let store = &*context.store;
    let hooks = reported_hooks(ctx, store, &run.value, result.member("hooks")).await?;
    let request = request_of(ctx, context, &run.value).await?;
    let build = Build::judge(answer, fixed_analysis(run, request.as_ref()), is_workflow_complete)?;
    let captures = items(result.member("screens"));
    let screens = keep_screens(ctx, context, &run.value, run.value.attempts.len() + 1, captures).await?;

    let used = used_allowance(ctx, context, &run.value).await?;
    let progress = round_progress(run.value.checkpoint.get(), &build.files, used.rounds, build.advances());
    let verified = verification_record(&build.verification, build.checks, &Value::Null);
    let attempt = build.attempt(answer, &recorded, used.rounds, &progress, &verified, &hooks);
    let mut attempts = items(run.object().member("attempts")).to_vec();
    attempts.push(attempt.into());
    let next = Next::of(&build, &run.value, used, &attempts);

    let is_continued = matches!(next, Next::Evaluation | Next::Build);
    let recorded = if is_continued {
        recorded
    } else {
        ended_despite_hold(ended_active_time(recorded, &run.value, context.now() as f64), &run.value)
    };
    let checkpoint = match progress.checkpoint.filter(|_| build.advances()) {
        Some(reached) => {
            obj! { "round" => reached.round, "digest" => reached.digest, "changes" => build.changes }.into()
        }
        None => or_null(run.object().member("checkpoint")),
    };
    let mut recorded = recorded
        .with("changes", if build.forbidden.is_empty() { build.changes } else { run.object().member("changes") })
        .with("checkpoint", checkpoint)
        .with("checks", build.checks)
        .with("businessVerification", verified);
    if !captures.is_empty() {
        recorded.set("screens", screens);
    }
    // A UI test report showed an earlier build: the new one has none until its own evaluation reports it.
    recorded.delete("uiTestReport");
    // A new attempt rendered its instructions; an earlier template error is no longer the run's.
    recorded.set("attempts", attempts).set("templateError", Value::Null);
    if let (Some(improvement), Some(kept)) = (&run.value.improvement, run.object().object("improvement")) {
        recorded.set("improvement", build.improvement_record(improvement, kept, &run.value, snapshot));
    }
    let (status, stage) = next.standing();
    let phase = if matches!(next, Next::Evaluation) { RunPhase::Evaluating } else { RunPhase::Building };
    let recorded = recorded
        .with("phase", phase.as_str())
        .with("status", status.as_str())
        .with("stage", stage)
        .with("reason", Value::or_null(build.reason(&next, &run.value)));
    put::<Run>(ctx, store, recorded, run.value.revision).await?;
    if let Some(request) = request.filter(|_| build.outcome == Outcome::OutOfScope) {
        return_to_decision(ctx, context, &request).await?;
    }
    store.audit(ctx, &run.value.project_id, &run.value.actor_id, "run.round_recorded", &run.value.id, context.now())
}

/// What a build came to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    /// It left the approved scope.
    OutOfScope,
    /// It held all its conditions and changed nothing, so nothing is left to evaluate.
    Unchanged,
    /// It held all its conditions; its evaluation decides whether it passes.
    Built,
    /// It stalled, or failed its checks or another of its conditions.
    Rejected,
}

/// A completed build and what the control service finds of it.
struct Build<'a> {
    changes: &'a Value,
    checks: &'a Value,
    files: Vec<FileChange>,
    /// The process that wrote nothing for the stall time, when one did.
    stalled: Option<String>,
    verification: BusinessVerification,
    /// What an improvement request's build alters that an improvement must not, or leaves unenforced.
    forbidden: Vec<String>,
    enforcement: ChangeEnforcement,
    is_untested: bool,
    outcome: Outcome,
}

impl<'a> Build<'a> {
    /// Judges the build's own conditions: its scope, its checks and the workflow it ran. Its evaluation comes next.
    fn judge(answer: Answer<'a>, analysis: &Value, is_workflow_complete: bool) -> Result<Build<'a>> {
        let Answer { run, candidate, result, snapshot } = answer;
        let (changes, checks) = (candidate.member("changes"), candidate.member("checks"));
        let files: Vec<FileChange> = read_list(changes)?;
        let results: Vec<CheckResult> = read_list(checks)?;
        let registered: Vec<DevelopmentCheck> = run.value.profile.checks.iter().map(registered_check).collect();
        let stalled = stalled_process(result);
        // A bootstrap change has no registered check to pass: its build goes on to its evaluation on its own.
        let is_checked = change_checks_held(&registered, &results);
        let is_complete = stalled.is_none() && is_checked && is_workflow_complete;
        let mut verification = verify_business_change(&BusinessChange {
            analysis,
            profile: run.object().member("profile"),
            snapshot,
            changes,
            checks,
            workflow_complete: is_workflow_complete,
            assessment: &Value::Undefined,
            probes: &Value::Undefined,
            plan_revision: None,
            accepted: false,
        });
        // An improvement request's scope is the files an improvement may change: a build outside it is built again, as one
        // whose checks failed, since no person reviews an improvement's scope.
        let (forbidden, enforcement) = match &run.value.improvement {
            Some(improvement) => judge_improvement(improvement, &run.value, snapshot, &files),
            None => Default::default(),
        };
        verification.reasons.extend(forbidden.iter().cloned());

        // A stalled build becomes the next build's start point, so it is judged by the scope conditions its changes decide
        // on their own, as an interrupted round is. Only what the stall left unestablished, no completed workflow, does not
        // take it out of the scope.
        let changes_protected =
            || run.value.decision_ids.is_empty() && files.iter().any(|change| is_protected_path(&change.path));
        let is_outside = run.value.benchmark.is_none()
            && run.value.improvement.is_none()
            && (candidate.truthy("scopeChanged")
                || verification.verdict == BusinessVerificationVerdict::Violated
                || changes_protected()
                || (stalled.is_none() && is_checked && !is_workflow_complete));
        // A build that changes the behavior of code leaves a test of it in the repository; a change of documentation alone
        // executes nothing a test could hold. An improvement is judged by its comparison instead.
        let is_untested = is_complete
            && !is_outside
            && run.value.improvement.is_none()
            && requires_new_test(read(analysis.member("workScope")).as_ref(), snapshot, &files);
        if is_untested {
            verification.reasons.push(MISSING_TEST_REASON.to_owned());
        }
        let outcome = if is_outside {
            Outcome::OutOfScope
        } else if !is_complete || is_untested || !forbidden.is_empty() {
            Outcome::Rejected
        } else if files.is_empty() {
            Outcome::Unchanged
        } else {
            Outcome::Built
        };
        Ok(Build { changes, checks, files, stalled, verification, forbidden, enforcement, is_untested, outcome })
    }

    /// Whether the next build starts from this one. One outside an improvement's allowed files is kept on its round only:
    /// the request's progress stays the last accepted build, so nothing outside those files is ever built on or published.
    fn advances(&self) -> bool {
        self.outcome != Outcome::OutOfScope && self.forbidden.is_empty()
    }

    /// The build as its round's attempt keeps it.
    fn attempt(
        &self,
        answer: Answer<'_>,
        recorded: &Object,
        round: f64,
        progress: &Progress,
        verified: &Object,
        hooks: &[StoredHook],
    ) -> Object {
        let Answer { run, candidate, result, .. } = answer;
        let when = |condition: bool, value: Value| if condition { value } else { Value::Undefined };
        let (workspace, work_id) = (result.member("workspace"), result.member("workId"));
        obj! {
            "round" => round,
            "checks" => self.checks,
            "summary" => candidate.member("summary"),
            "workflowObservations" => recorded.member("workflowObservations"),
            "businessVerification" => verified,
            "stalled" => when(self.stalled.is_some(), true.into()),
            "stalledProcess" => Value::or_undefined(self.stalled.as_deref()),
            "start" => obj! {
                "round" => Value::or_null(progress.start.round),
                "digest" => &progress.start.digest,
            },
            "roundPaths" => progress.round_paths.as_slice(),
            "workspace" => when(workspace.truthy(), workspace.clone()),
            "workId" => when(work_id.truthy(), work_id.clone()),
            "planRevision" => Value::or_undefined(run.value.plans.iter().flatten().last().map(|plan| plan.revision)),
            // Changes that do not advance the run stay reviewable after a later round replaces the run's changes.
            "changes" => when(!self.advances(), self.changes.clone()),
            // The workspace hooks the trusted runner executed for this round, with redacted, truncated output.
            "hooks" => when(!hooks.is_empty(), hook_records(hooks)),
        }
    }

    /// The improvement request's record with what this build enforces and weakens against its base, or leaves only a person
    /// to judge, and the definition the request started from, which is never held as its change.
    fn improvement_record(
        &self,
        improvement: &RunImprovement,
        kept: &Object,
        run: &Run,
        snapshot: &RuntimeSnapshot,
    ) -> Object {
        let weakening = batch_weakening(snapshot, &self.files, &run.profile.checks);
        let definition = || snapshot.files.iter().find(|file| file.path == FACTORY_PATH).map(|file| &file.digest);
        let base = kept.get("baseDefinition").filter(|base| !base.is_undefined());
        // Each point is enforced as this build's changes show: a point records the kind once it reads otherwise.
        let mut points = items(kept.member("points")).to_vec();
        for (point, recorded) in points.iter_mut().filter_map(Value::as_object_mut).zip(&improvement.points) {
            let kind = enforced_point(recorded, &self.enforcement);
            if kind != enforcement_of(recorded) {
                point.set("enforcement", kind.as_str());
            }
        }
        let mut record = kept
            .clone()
            .with("weakening", weakening.weakening)
            .with("unconfirmed", weakening.unconfirmed)
            .with("baseDefinition", base.cloned().unwrap_or_else(|| Value::or_null(definition())))
            .with("points", points);
        // The batch answers for the checks the changes enforce, none when it lists none.
        let checks = self.enforcement.checks();
        if checks.is_empty() {
            record.delete("enforcingChecks");
        } else {
            record.set("enforcingChecks", checks);
        }
        record
    }

    /// Why the run stands where it does after the build; None when the build did all that was asked of it.
    fn reason(&self, next: &Next, run: &Run) -> Option<String> {
        match (self.outcome, next) {
            (Outcome::OutOfScope, _) => Some(SCOPE_REVIEW.to_owned()),
            (Outcome::Unchanged | Outcome::Built, _) => None,
            (Outcome::Rejected, Next::Failed { is_repeated: true }) => Some(repeated_failure_reason()),
            (Outcome::Rejected, _) => Some(if let Some(process) = &self.stalled {
                stalled_reason(run, process)
            } else if self.is_untested {
                MISSING_TEST_REASON.to_owned()
            } else if !self.forbidden.is_empty() {
                self.forbidden.join(" ")
            } else {
                CHECKS_FAILED_REASON.to_owned()
            }),
        }
    }
}

/// What follows a build.
enum Next {
    ScopeReview,
    Done,
    Evaluation,
    Build,
    Failed {
        /// The build failed as the rounds just before it did: another round would repeat it.
        is_repeated: bool,
    },
}

impl Next {
    /// `attempts` are the run's rounds with this build's.
    fn of(build: &Build<'_>, run: &Run, used: Used, attempts: &[Value]) -> Next {
        let limits = run_budget(run).limits;
        let has_time = used.active_ms < limits.active_ms;
        match build.outcome {
            Outcome::OutOfScope => Next::ScopeReview,
            Outcome::Unchanged => Next::Done,
            // An evaluation needs no round of its own, only active time; another build needs both.
            Outcome::Built if has_time => Next::Evaluation,
            Outcome::Rejected if has_time && used.rounds < limits.rounds => {
                if repeats_failure(attempts) {
                    Next::Failed { is_repeated: true }
                } else {
                    Next::Build
                }
            }
            Outcome::Built | Outcome::Rejected => Next::Failed { is_repeated: false },
        }
    }

    /// The status and stage the run takes.
    fn standing(&self) -> (RunStatus, &'static str) {
        match self {
            Next::ScopeReview => (RunStatus::AwaitingUser, "scope_review"),
            Next::Done => (RunStatus::Completed, "checks_passed"),
            Next::Evaluation => (RunStatus::Running, "evaluating"),
            Next::Build => (RunStatus::Running, "repairing"),
            Next::Failed { .. } => (RunStatus::Failed, "checks_failed"),
        }
    }
}

/// The process of a stalled build: the modifying one unless the result names another.
fn stalled_process(result: &Object) -> Option<String> {
    let process = result.member("stalledProcess");
    let is_stalled = result.bool("stalled") == Some(true);
    is_stalled.then(|| {
        if process.is_nullish() { RuntimeExecutionProcess::Modifying.as_str().to_owned() } else { text(process) }
    })
}

/// What an improvement's changes alter that they must not, and what they enforce. A point whose cause recurred after its
/// guidance was fixed is built again until a check enforces it.
fn judge_improvement(
    improvement: &RunImprovement,
    run: &Run,
    snapshot: &RuntimeSnapshot,
    files: &[FileChange],
) -> (Vec<String>, ChangeEnforcement) {
    let ImprovementChanges { mut violations, enforcement } =
        improvement_changes(snapshot, files, &run.profile.checks);
    violations.extend(unenforced_points(&improvement.points, &enforcement));
    (violations, enforcement)
}
