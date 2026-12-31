//! The round with the UI test lane on, and what the lane must and must never do.

use base::Result;
use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use cruntime::{
    HookResultStatus, PREVIEW_MAX_BYTES, RuntimeWorkResultUiReport as UiReport,
    RuntimeWorkResultUiReportResultBase as Outcome, RuntimeWorkResultUiReportResultBaseStep as Step,
    RuntimeWorkResultUiReportSidesBase as Side, RuntimeWorkResultUiReportStatus as ReportStatus,
    UI_LOGIN_STEPS_MAX, UiTest,
};
use domain::account_placeholder;
use jsjson::{Object, from_value, obj, to_value};
use rt_browser::uitest::{ScreenStatus, StepFailure, StepPhase, StepStatus, TestStatus};
use sha2::{Digest, Sha256};

use crate::expectation::{ensure, expected};
use crate::provider::Job;
use crate::rounds::{Rounds, receipt_statuses};
use crate::scripts::{UI_ACCOUNT, UI_PASSWORD, UI_USERNAME, ui_test};

/// The steps of the written UI test, which follow those of the declared sign-in.
const TEST_STEPS: usize = 4;

/// The test's step that looks for the "New order" button.
const NEW_ORDER_STEP: usize = UI_LOGIN_STEPS_MAX + 2;

const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

/// Runs the evaluation with the UI test lane on. Both sides prepare with `afterCreate` alone; the seed gets the account
/// once the app answers and the app never does; the declared sign-in comes before the test's steps; the base fails the step
/// that only the candidate passes, and is captured; no account value is in the result; and the probes, receipts, verdict
/// and model calls are those of an evaluation without the lane. Answers what the gate reports of the lane.
pub async fn verify_ui_lane(rounds: &Rounds<'_>, evaluation: &Object) -> Result<Object> {
    let others = [Job::Plan, Job::Probes, Job::Judge].map(|job| (job, rounds.provider.asked(job)));
    let result = rounds.perform(rounds.ctx, evaluation).await?;
    ensure(result.interrupted.is_none(), "The UI lane's evaluation must not be interrupted.")?;
    let assessment = expected(
        result.business_assessment.as_ref().filter(|assessment| assessment.probes.len() == 1),
        "The UI lane's evaluation must write one probe.",
    )?;
    ensure(
        receipt_statuses(&assessment.receipts) == ["failed/passed"],
        "The UI lane's probe must fail at the base and pass on the candidate.",
    )?;
    ensure(assessment.verdict.is_none(), "Proving receipts need no verdict with the UI lane either.")?;
    // One probe writer ran its command and answered, as in the evaluation without the lane; nothing else ran.
    ensure(
        rounds.provider.asked(Job::UiProbes) == 2,
        "The UI lane's probe writer must make the calls of a probe writer without it.",
    )?;
    for (job, asked) in others {
        ensure(rounds.provider.asked(job) == asked, format!("The UI lane must not run another {}.", job.name()))?;
    }
    let text = jsjson::encode(&result)?;
    let report = expected(result.ui_report, "The UI lane must report.")?;
    ensure(!text.contains(UI_USERNAME) && !text.contains(UI_PASSWORD), "No account value may leave the runner.")?;
    let browser = verify_report(&report)?;
    Ok(obj! {
        "status" => "passed",
        "browser" => browser,
        "screens" => report.screens.len(),
        "steps" => "the declared sign-in then the test's steps on both sides; New order not_found on the base and captured",
        "accounts" => "seed got MILO_UI_ACCOUNTS once the app answered; the app never did; no account value in the result",
    })
}

/// Verifies the report of both sides and answers the browser it names.
fn verify_report(report: &UiReport) -> Result<String> {
    ensure(report.status == ReportStatus::Ran, "The UI lane must run both sides.")?;
    ensure(report.plan_revision == 1, "The UI report must name the plan revision.")?;
    ensure(report.refused.is_empty(), "The written UI test must be accepted.")?;
    let written: UiTest = from_value(ui_test().into())?;
    ensure(report.tests == [written], "The report must carry the written UI test.")?;
    let sides = expected(report.sides.as_ref(), "The UI lane must report both sides.")?;
    verify_side("base", &sides.base)?;
    let candidate: Side = from_value(to_value(&sides.candidate)?)?;
    let browser = verify_side("candidate", &candidate)?;
    ensure(report.results.len() == 1, "The report must have one result.")?;
    for result in &report.results {
        verify_candidate(&from_value(to_value(&result.candidate)?)?)?;
        verify_base(&result.base)?;
    }
    ensure(report.screens.len() >= 2, "The report must carry the base's failure and the candidate's screenshot.")?;
    for screen in &report.screens {
        let png = BASE64_STANDARD.decode(&screen.png).unwrap_or_default();
        ensure(
            png.starts_with(PNG_SIGNATURE) && png.len() <= PREVIEW_MAX_BYTES,
            "Every carried capture must be a bounded PNG.",
        )?;
        ensure(screen.digest == hex::encode(Sha256::digest(&png)), "Every carried capture must have its digest.")?;
    }
    Ok(browser)
}

/// Verifies how a side prepared, was seeded and ran, and answers the browser it names.
fn verify_side(name: &str, side: &Side) -> Result<String> {
    // The reason is the contract's own word for why a side stopped, never process output.
    let reason = side.reason.map_or("none", |reason| reason.as_str());
    ensure(
        side.ran && side.reason.is_none(),
        format!(
            "The {name} side must run; its app started only prepared and without the accounts (reason: {reason})."
        ),
    )?;
    ensure(
        side.preparation.as_ref().is_some_and(|preparation| preparation.status == HookResultStatus::Passed),
        format!("The {name} side's afterCreate must pass."),
    )?;
    // The seed echoed the password; the log names it by its placeholder.
    ensure(
        side.log.contains(&account_placeholder(UI_ACCOUNT, "password")),
        format!("The {name} side's seed log must name the password by its placeholder."),
    )?;
    expected(
        side.browser.clone().filter(|browser| !browser.is_empty()),
        format!("The {name} side must name its browser."),
    )
}

/// The candidate passes the sign-in and every step of the test, and its last step is captured.
fn verify_candidate(candidate: &Outcome) -> Result<()> {
    ensure(
        candidate.status == TestStatus::Passed && candidate.steps.len() == UI_LOGIN_STEPS_MAX + TEST_STEPS,
        "The candidate must pass the sign-in and every step.",
    )?;
    for (number, step) in candidate.steps.iter().enumerate() {
        let phase = if number < UI_LOGIN_STEPS_MAX { StepPhase::Login } else { StepPhase::Test };
        ensure(
            step.phase == phase && step.status == StepStatus::Passed,
            format!("The candidate's step {number} must pass in its phase."),
        )?;
    }
    ensure(candidate.steps.last().is_some_and(is_captured), "The candidate's screenshot must be captured.")
}

/// The base passes the sign-in and the test's steps up to the button that only the candidate shows; that failure is
/// captured, and the steps after it are skipped.
fn verify_base(base: &Outcome) -> Result<()> {
    ensure(
        base.status == TestStatus::Failed && base.steps.len() == UI_LOGIN_STEPS_MAX + TEST_STEPS,
        "The base must fail the test after its sign-in.",
    )?;
    for (number, step) in base.steps.iter().enumerate() {
        if number < NEW_ORDER_STEP {
            ensure(step.status == StepStatus::Passed, format!("The base's step {number} must pass."))?;
        } else if number == NEW_ORDER_STEP {
            ensure(
                step.status == StepStatus::Failed && step.failure == Some(StepFailure::NotFound),
                "The base must not find New order.",
            )?;
            ensure(
                is_captured(step) && step.screen.as_ref().is_some_and(|screen| screen.digest.is_some()),
                "The base's failure must be captured.",
            )?;
        } else {
            ensure(step.status == StepStatus::Skipped, "The base's steps after its failure must be skipped.")?;
        }
    }
    Ok(())
}

fn is_captured(step: &Step) -> bool {
    step.screen.as_ref().is_some_and(|screen| screen.status == ScreenStatus::Captured)
}
