use base::Result;
use cruntime::RuntimeSnapshot;
use cstore::{
    BenchmarkArmResultStatus, BusinessVerification, BusinessVerificationVerdict, Run, RunKind, RunPhase, RunStatus,
    RuntimeExecutionProcess,
};
use ctx::Ctx;
use domain::{Code, REPLAN_LIMIT, ensure, repeats_failure, without_probe_text};
use jsjson::{JsStr, Object, Value, obj};
use platform::Context;
use pull_tasks::{StoredHook, hook_records};
use records::{put, required};
use review_domain::{BusinessChange, verify_business_change};
use rules::budget::{ended_active_time, ended_despite_hold, run_budget};
use store::{Redactor, atomic};
use work_domain::runs::repeated_failure_reason;

use crate::hooks::reported_hooks;
use crate::phases::{fixed_analysis, replans_used, request_of, stalled_reason, with_consumed};
use crate::results::{CandidateResults, SCOPE_REVIEW, return_to_decision};
use crate::ui_report::record_ui_test_report;
use crate::usage::{rate_limits_after, round_usage, used_allowance};
use crate::values::{is_text, items, object, text};
use crate::verification::verification_record;
use crate::workflow::completes_workflow;

/// Starts the reason of a verification whose assessment is not of the same change and plan.
const UNBOUND_EVALUATION: &str = "같은 변경과 계획으로 실행한 평가 근거";
const UNJUDGED_REPLAN_FEEDBACK: &str = "평가가 판단을 남기지 않았고 실행 근거가 없는 시나리오가 있습니다. 시나리오를 실행할 시험 방법을 다시 찾습니다.";
const UNJUDGED_FEEDBACK: &str = "평가가 판단을 남기지 않았습니다. 확정한 실패 근거로 구현을 고칩니다.";
const EVALUATION_FAILED_REASON: &str = "평가가 통과하지 않았고 남은 한도가 없습니다.";

impl CandidateResults {
    /// Records an evaluation phase of a change run (`invalid_input` for another run) against its latest plan (`not_ready`
    /// without one).
    ///
    /// Only the receipts of the fixed probes and the registered checks decide that the build passed; the evaluator's choice
    /// decides only what follows a result that did not pass:
    ///
    /// - A failed scenario is built again, or planned again when the evaluator chose a re-plan and re-plans and a round are
    ///   left.
    /// - Scenarios no plan could execute are planned again, or accepted as unexecuted, which does not keep the change from
    ///   passing.
    /// - An evaluation that did not conclude (it stalled or gave no assessment of this change and plan) is followed by a
    ///   build.
    /// - A result whose other conditions keep it from passing although its scenarios hold goes to scope review. A benchmark
    ///   replay, which no person reviews, is built again instead.
    ///
    /// A build needs a round left and is not made again when it failed as the rounds just before it did; without one the run
    /// fails and its changes stay for a draft.
    ///
    /// The first evaluation of a plan revision fixes its probes and its UI tests. Probe output is redacted before it is
    /// stored, and whatever the evaluator's feedback quotes of the probes is withheld (see [`without_probe_text`]). The UI
    /// test report of the plan revision is kept as review evidence and never reaches the verification, what follows or the
    /// round's attempt.
    pub async fn accept_evaluation(
        &self,
        ctx: &Ctx,
        id: &str,
        result: &Object,
        snapshot: &RuntimeSnapshot,
    ) -> Result<()> {
        let context = &*self.context;
        atomic(&*context.store, ctx, |ctx| async move {
            Box::pin(accept_evaluation(&ctx, context, id, result, snapshot)).await
        })
        .await
    }
}

async fn accept_evaluation(
    ctx: &Ctx,
    context: &Context,
    id: &str,
    result: &Object,
    snapshot: &RuntimeSnapshot,
) -> Result<()> {
    let store = &*context.store;
    let run = required::<Run>(ctx, store, id).await?;
    ensure(run.value.kind == RunKind::Change, Code::InvalidInput)?;
    let actor = context.user(ctx, &run.value.actor_id).await?;
    let request = request_of(ctx, context, &run.value).await?;
    let plan = items(run.object().member("plans")).last().ok_or(Code::NotReady)?;
    let revision = plan.member("revision").as_number().unwrap_or_default();

    let tests = FixedTests::of(run.object(), result, revision);
    let is_stalled = result.truthy("stalled");
    let returned = result.member("businessAssessment");
    let assessment = if is_stalled || !returned.truthy() {
        Value::Null
    } else {
        let redactor = store.redactor(ctx, &run.value.project_id).await?;
        withheld_assessment(returned, &tests.probes, &redactor)?.into()
    };
    let profile = run.object().member("profile");
    let probes = Value::from(tests.probes.as_slice());
    let change = BusinessChange {
        analysis: fixed_analysis(&run, request.as_ref()),
        profile,
        snapshot,
        changes: run.object().member("changes"),
        checks: run.object().member("checks"),
        workflow_complete: completes_workflow(profile, run.value.kind, run.object().member("workflowObservations")),
        assessment: &assessment,
        probes: &probes,
        plan_revision: Some(revision),
        accepted: false,
    };
    let used = used_allowance(ctx, context, &run.value).await?;
    let limits = run_budget(&run.value).limits;
    // A plan or a build after this evaluation needs a round to build in and active time.
    let has_round = used.rounds < limits.rounds && used.active_ms < limits.active_ms;
    let is_replay = run.value.benchmark.is_some();
    let can_replan = !is_replay && has_round && {
        let attempts = run.value.plan_attempts.unwrap_or_default();
        replans_used(ctx, context, &run.value, attempts).await? < REPLAN_LIMIT as f64
    };
    let (verification, next) = judge(&change, can_replan);
    // A benchmark replay implements no request, so nothing of it waits for a person's scope review: it is built again
    // within its allowance, as a failed result would be.
    let next = if is_replay && next == Next::ScopeReview { Next::Build } else { next };

    let verified = verification_record(&verification, change.checks, &assessment);
    // The evaluation's own preparation, the installation of the declared language tools its probes ran with, joins the
    // build's record on the round it judged.
    let prepared = reported_hooks(ctx, store, &run.value, result.member("hooks")).await?;
    let mut attempts = items(run.object().member("attempts")).to_vec();
    let round = attempts.last_mut().and_then(Value::as_object_mut).map(|attempt| {
        record_judgment(attempt, &verified, &prepared, is_stalled);
        attempt.number("round").unwrap_or_default()
    });
    let next = match next {
        Next::Build if !has_round => Next::Failed { is_repeated: false },
        // A new plan may still change how a build that repeats its failure is evaluated; another build would not.
        Next::Build if round.is_some() && repeats_failure(&attempts) => Next::Failed { is_repeated: true },
        next => next,
    };

    let now = context.now();
    let stalled = is_stalled.then(|| stalled_reason(&run.value, &text(result.member("stalledProcess"))));
    let chosen = assessment.member("verdict");
    let recorded = run
        .object()
        .clone()
        .with("model", result.member("model"))
        .with("toolVersion", result.member("toolVersion"))
        .with("usage", round_usage(&run, result))
        .with("rateLimits", rate_limits_after(&run, result.member("rateLimits")));
    let recorded = if next.is_continued() {
        recorded
    } else {
        ended_despite_hold(ended_active_time(recorded, &run.value, now as f64), &run.value)
    };
    let mut recorded = recorded.with("businessVerification", verified);
    if !tests.probes.is_empty() {
        recorded.set("evaluationProbes", tests.probes);
    }
    if !tests.ui_tests.is_empty() {
        recorded.set("evaluationUiTests", tests.ui_tests);
    }
    recorded.set("attempts", attempts);
    // The run shows the UI test report of its latest evaluation only, with the round it judged; an evaluation without one
    // leaves the run none, so no earlier report is read as this evaluation's.
    if let (Some(report), Some(round)) = (tests.ui_report, round) {
        let summary = Box::pin(record_ui_test_report(ctx, context, &run.value, round, revision, report)).await?;
        recorded.set("uiTestReport", summary);
    } else {
        recorded.delete("uiTestReport");
    }
    // A passing evaluation leaves nothing for a next phase unless the evaluator still said something.
    let evaluation = if matches!(next, Next::Passed { .. }) && !chosen.truthy() {
        Value::Null
    } else {
        obj! {
            "round" => used.rounds,
            "planRevision" => revision,
            "verdict" => if chosen.truthy() { chosen.clone() } else { own_verdict(&next, stalled.as_deref()).into() },
            "followed" => next.followed(),
        }
        .into()
    };
    // The phase the next execution works, also when a person resumes the run later: a re-plan plans, anything else builds
    // from the checkpoint.
    let phase = if next == Next::Plan { RunPhase::Planning } else { RunPhase::Building };
    let (status, stage) = next.standing();
    let recorded = with_consumed(recorded, &run.value, result)
        .with("evaluation", evaluation)
        .with("phase", phase.as_str())
        .with("status", status.as_str())
        .with("stage", stage)
        .with("reason", Value::or_null(next.reason(stalled)))
        .with("updatedAt", now);
    put::<Run>(ctx, store, recorded, run.value.revision).await?;
    if let Some(request) = request.filter(|_| next == Next::ScopeReview) {
        return_to_decision(ctx, context, &request).await?;
    }
    store.audit(ctx, &run.value.project_id, &actor.id, "run.evaluation_recorded", id, now)
}

/// The tests the plan revision's evaluations are judged by, fixed by its first evaluation, also when its judge then
/// stalled.
struct FixedTests<'a> {
    probes: Vec<Value>,
    ui_tests: Vec<Value>,
    /// The evaluation's UI test report of the plan revision. It is review evidence only: nothing but the record of it
    /// reads it.
    ui_report: Option<&'a Object>,
}

impl<'a> FixedTests<'a> {
    fn of(run: &Object, result: &'a Object, revision: f64) -> FixedTests<'a> {
        let is_of_plan = |returned: &Value| returned.member("planRevision").as_number() == Some(revision);
        let fixed_or = |member: &str, written: &[Value]| match items(run.member(member)) {
            [] => written.to_vec(),
            fixed => fixed.to_vec(),
        };
        let returned = result.member("businessAssessment");
        let written = if is_of_plan(returned) { items(returned.member("probes")) } else { &[] };
        let probes = fixed_or("evaluationProbes", written);
        let ui_report =
            Some(result.member("uiReport")).filter(|report| is_of_plan(report)).and_then(Value::as_object);
        // The runner runs a revision's fixed UI tests only with its fixed probes, so an evaluation that fixed no probe
        // fixes no UI test either, and the next one's writer writes both anew.
        let ui_tests = if probes.is_empty() {
            Vec::new()
        } else {
            fixed_or("evaluationUiTests", ui_report.map_or(&[], |report| items(report.member("tests"))))
        };
        FixedTests { probes, ui_tests, ui_report }
    }
}

/// The assessment as the run may keep it. Probe output is untrusted repository output: it is redacted before it is stored
/// or shown to anyone. The evaluator held the probes, and its feedback goes to the next build or plan, which never learn
/// the tests: whatever it quotes of them is withheld before the feedback is recorded anywhere.
fn withheld_assessment(returned: &Value, probes: &[Value], redactor: &Redactor) -> Result<Object> {
    let redacted = |outcome: &Value| -> Result<Object> {
        let output = redactor.redact(&text(outcome.member("output")));
        Ok(object(outcome)?.clone().with("output", output))
    };
    let receipts = items(returned.member("receipts")).iter().map(|receipt| -> Result<Object> {
        Ok(object(receipt)?
            .clone()
            .with("base", redacted(receipt.member("base"))?)
            .with("candidate", redacted(receipt.member("candidate"))?))
    });
    let mut assessment = object(returned)?.clone().with("receipts", receipts.collect::<Result<Vec<_>>>()?);
    let verdict = returned.member("verdict");
    if verdict.truthy() {
        let feedback = verdict.member("feedback").as_js().unwrap_or(JsStr::new(""));
        let feedback = without_probe_text(feedback, probes.iter().chain(items(returned.member("probes"))));
        assessment.set("verdict", object(verdict)?.clone().with("feedback", feedback));
    }
    Ok(assessment)
}

/// The verification the change is recorded with and what follows it, a build without regard to what is left for one.
/// `can_replan` says whether the request may plan again.
fn judge(change: &BusinessChange<'_>, can_replan: bool) -> (BusinessVerification, Next) {
    let strict = verify_business_change(change);
    let has = |status| strict.scenarios.iter().any(|scenario| scenario.status == status);
    let is_bound = !strict.reasons.iter().any(|reason| reason.starts_with(UNBOUND_EVALUATION));
    let chosen = change.assessment.member("verdict").member("next");
    let next = if change.assessment.is_null() || !is_bound {
        Next::Build
    } else if strict.verdict == BusinessVerificationVerdict::Passed {
        Next::Passed { is_accepted: false }
    } else if strict.verdict == BusinessVerificationVerdict::Violated {
        Next::ScopeReview
    } else if has(BenchmarkArmResultStatus::Failed) {
        if can_replan && is_text(chosen, "replan") { Next::Plan } else { Next::Build }
    } else if !has(BenchmarkArmResultStatus::Unknown) {
        Next::ScopeReview
    } else if can_replan && !is_text(chosen, "accept") {
        // Only an explicit acceptance takes unexecuted scenarios early; otherwise a plan that can execute them is sought
        // while re-plans and rounds are left.
        Next::Plan
    } else {
        let accepted = verify_business_change(&BusinessChange { accepted: true, ..*change });
        let next = if accepted.verdict == BusinessVerificationVerdict::Passed {
            Next::Passed { is_accepted: true }
        } else {
            Next::ScopeReview
        };
        return (accepted, next);
    };
    (strict, next)
}

/// Adds what the evaluation found to the attempt of the round it judged.
fn record_judgment(attempt: &mut Object, verified: &Object, prepared: &[StoredHook], is_stalled: bool) {
    attempt.set("businessVerification", verified);
    if !prepared.is_empty() {
        let hooks = items(attempt.member("hooks")).iter().chain(items(&hook_records(prepared))).collect::<Value>();
        attempt.set("hooks", hooks);
    }
    if is_stalled {
        attempt.set("stalled", true).set("stalledProcess", RuntimeExecutionProcess::Evaluating.as_str());
    }
}

/// What the run records in place of a choice the evaluator did not make: the control service's own reason for what follows.
fn own_verdict(next: &Next, stalled: Option<&str>) -> Object {
    let (choice, feedback) = match next {
        Next::Plan => ("replan", UNJUDGED_REPLAN_FEEDBACK),
        _ => ("rebuild", UNJUDGED_FEEDBACK),
    };
    obj! { "next" => choice, "feedback" => stalled.unwrap_or(feedback) }
}

/// What follows an evaluation.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Next {
    Passed {
        /// The change passed with scenarios accepted as unexecuted.
        is_accepted: bool,
    },
    ScopeReview,
    Plan,
    Build,
    Failed {
        /// The build failed as the rounds just before it did: another round would repeat it.
        is_repeated: bool,
    },
}

impl Next {
    fn is_continued(self) -> bool {
        matches!(self, Next::Plan | Next::Build)
    }

    /// What the run's record says it followed of the evaluation.
    fn followed(self) -> &'static str {
        match self {
            Next::Passed { is_accepted: true } => "accept",
            Next::Passed { is_accepted: false } => "pass",
            Next::Plan => "replan",
            Next::Build => "rebuild",
            Next::ScopeReview | Next::Failed { .. } => "stop",
        }
    }

    /// The status and stage the run takes.
    fn standing(self) -> (RunStatus, &'static str) {
        match self {
            Next::Passed { .. } => (RunStatus::Completed, "checks_passed"),
            Next::ScopeReview => (RunStatus::AwaitingUser, "scope_review"),
            Next::Plan => (RunStatus::Running, "replanning"),
            Next::Build => (RunStatus::Running, "repairing"),
            Next::Failed { .. } => (RunStatus::Failed, "checks_failed"),
        }
    }

    /// Why the run stopped; None when it passed or goes on. `stalled` is why the evaluation stopped, when it stalled.
    fn reason(self, stalled: Option<String>) -> Option<String> {
        match self {
            Next::Passed { .. } | Next::Plan | Next::Build => None,
            Next::ScopeReview => Some(SCOPE_REVIEW.to_owned()),
            Next::Failed { is_repeated: true } => Some(repeated_failure_reason()),
            Next::Failed { is_repeated: false } => {
                Some(stalled.unwrap_or_else(|| EVALUATION_FAILED_REASON.to_owned()))
            }
        }
    }
}
