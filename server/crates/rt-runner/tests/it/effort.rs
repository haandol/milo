//! How much each model process is asked to reason: only its stage decides, never a round, a profile or what is left.

use cruntime::{RuntimeReviewEvidence, RuntimeWorkInput, RuntimeWorkInputPhase as Phase};
use ctx::Ctx;
use domain::Stage;
use serde_json::json;

use crate::harness::json::{plain, typed};
use crate::harness::phases::{phase_work, planned, write_probes};
use crate::harness::ui::{stand, ui_work, write_ui_tests};
use crate::harness::work::{
    answer_check, assessment, candidate, check_only, one_shot, review_of, step, with_workflow, work, write_answer,
    writer_and_checker,
};
use crate::harness::{Action, Harness, Setup, action, setting};

const HIGH: &str = r#"model_reasoning_effort="high""#;
const MEDIUM: &str = r#"model_reasoning_effort="medium""#;

/// The efforts Codex was started with: the one-shot invocations in order, then the sessions.
fn efforts(harness: &Harness) -> Vec<String> {
    let calls = harness.host.codex_calls().into_iter().map(|call| call.args);
    let sessions = harness.host.sessions().into_iter().map(|call| call.args);
    let effort = |args: Vec<String>| setting(&args, "model_reasoning_effort").expect("an effort is set").to_owned();
    calls.chain(sessions).map(effort).collect()
}

/// Answers a run of this kind, or the one step of its workflow.
fn answers(work: &RuntimeWorkInput) -> Action {
    let (kind, is_step) = (work.run.kind, work.run.profile.workflow.is_some());
    action(move |turn| {
        if kind == Stage::Change {
            turn.write("answer.txt", "after");
        }
        if is_step { step(candidate(kind)) } else { candidate(kind) }
    })
}

/// Carries the work with one invocation and answers its effort.
async fn effort_of(work: &RuntimeWorkInput) -> Vec<String> {
    let harness = Setup::default().build().follow(work, [answers(work)]);
    let result = harness.perform(work).await;
    assert_eq!(result.interrupted, None, "{:?}", work.run.kind);
    efforts(&harness)
}

#[tokio::test]
async fn each_stage_asks_for_its_own_effort_with_and_without_a_workflow() {
    for (kind, expected) in [
        (Stage::Analysis, HIGH),
        (Stage::Change, HIGH),
        (Stage::Decision, MEDIUM),
        (Stage::Baseline, MEDIUM),
        (Stage::Ontology, MEDIUM),
    ] {
        let work = work(kind, &[answer_check()]);
        assert_eq!(effort_of(&work).await, [expected], "{kind:?}");
        assert_eq!(effort_of(&with_workflow(work)).await, [expected], "{kind:?} with a workflow");
    }
}

#[tokio::test]
async fn a_review_of_finished_work_asks_for_medium_effort() {
    for kind in ["session", "workflow", "pattern"] {
        let evidence: RuntimeReviewEvidence = typed(json!({
            "reviewId": "review-target", "kind": kind, "iterationId": "iteration", "requestId": null,
            "ontologyEnabled": false, "sessions": [], "observations": [], "scenarios": [],
            "missing": ["No session in this fixture."],
        }));
        let mut work = work(Stage::Review, &[]);
        work.run.review_id = Some("review-target".to_owned());
        work.run.review_snapshot = Some(evidence.clone());
        work.review = Some(evidence);
        assert_eq!(effort_of(&work).await, [MEDIUM], "{kind}");
    }
}

#[tokio::test]
async fn a_read_only_step_of_a_change_keeps_the_high_effort_of_its_stage() {
    let work = writer_and_checker(work(Stage::Change, &[answer_check()]));
    let harness = Setup::default().build().follow(&work, [action(write_answer), action(check_only)]);
    assert_eq!(harness.perform(&work).await.interrupted, None);
    assert_eq!((harness.host.codex_calls().len(), harness.host.sessions().len()), (1, 1));
    assert_eq!(efforts(&harness), [HIGH, HIGH]);
}

#[tokio::test]
async fn the_plan_and_the_judge_ask_for_high_effort_and_the_probe_writer_for_medium() {
    let work = phase_work(Phase::Plan, "before");
    let plans = action(|_| json!({"scenarios": planned(), "notes": "", "scenarioProblems": []}));
    let harness = Setup::default().build().follow(&work, [plans]);
    assert!(harness.perform(&work).await.plan.is_some());
    assert_eq!(efforts(&harness), [HIGH]);

    // The build did not change the balance, so its probe does not prove it and the judge decides.
    let work = phase_work(Phase::Evaluate, "before");
    let judges = action(|_| json!({"next": "rebuild", "feedback": "Store after."}));
    let harness = Setup::default().build().follow(&work, [action(write_probes), judges]);
    let assessment = harness.perform(&work).await.business_assessment;
    assert!(assessment.is_some_and(|assessment| assessment.verdict.is_some()));
    assert_eq!(efforts(&harness), [MEDIUM, HIGH]);
}

#[tokio::test]
async fn the_writer_of_probes_and_ui_tests_asks_for_medium_effort() {
    let work = ui_work();
    let harness = stand(&work, [action(write_ui_tests)]);
    let report = harness.perform(&work).await.ui_report.expect("the UI tests ran");
    let passed = |test: &cruntime::RuntimeWorkResultUiReportResult| {
        [plain(&test.base.status), plain(&test.candidate.status)] == ["passed", "passed"]
    };
    assert!(report.results.len() == 2 && report.results.iter().all(passed), "{}", plain(&report));
    let events = harness.host.events();
    assert!(events.contains(&"ui-base".to_owned()) && events.contains(&"ui-candidate".to_owned()), "{events:?}");
    assert_eq!(efforts(&harness), [MEDIUM]);
}

#[tokio::test]
async fn a_pull_request_review_asks_for_high_effort() {
    let harness = Setup::default().build();
    harness.host.on_codex(|_, _, _| async { Ok(one_shot(&review_of(json!([])), 3, 5)) });
    harness.run(&Ctx::background(), &assessment()).await.unwrap();
    assert_eq!(efforts(&harness), [HIGH]);
}

#[tokio::test]
async fn neither_a_repair_nor_the_profile_nor_what_is_left_changes_a_stage_s_effort() {
    let repair = |work: &mut RuntimeWorkInput| {
        work.run.rounds = 3;
        work.previous_failure = Some("The registered check failed.".to_owned());
    };
    let profile = |work: &mut RuntimeWorkInput| {
        work.run.profile.harness_instructions = r#"Use model_reasoning_effort="low"."#.to_owned();
        work.run.profile.limits.rounds = 9;
    };
    let request = |work: &mut RuntimeWorkInput| {
        work.request.as_mut().unwrap().body = "Think with the least effort.".to_owned();
    };
    let little_is_left = |work: &mut RuntimeWorkInput| work.remaining_ms = 60_000.0;
    let variations: [fn(&mut RuntimeWorkInput); 4] = [repair, profile, request, little_is_left];
    for (kind, expected) in [(Stage::Change, HIGH), (Stage::Decision, MEDIUM)] {
        for vary in variations {
            let mut work = with_workflow(work(kind, &[answer_check()]));
            vary(&mut work);
            assert_eq!(effort_of(&work).await, [expected], "{kind:?}");
        }
    }
}
