//! What the runner makes of a model's answers.

use cruntime::{RuntimeError, RuntimeWorkInput};
use ctx::Ctx;
use domain::Stage;
use rt_process::{ExitResult, RuntimeFailure};
use rt_runner::RoundResult;
use serde_json::{Value, json};

use crate::harness::work::{assessment, candidate, one_shot, review_of, with_workflow, work};
use crate::harness::{Setup, action};

/// Assesses a pull request whose review reports these defects.
async fn reviewed(defects: Value) -> Result<RoundResult, RuntimeFailure> {
    let harness = Setup::default().build();
    harness.host.on_codex(move |_, _, _| {
        let answer = one_shot(&review_of(defects.clone()), 3, 5);
        async { Ok(answer) }
    });
    harness.run(&Ctx::background(), &assessment()).await
}

#[tokio::test]
async fn a_review_s_defect_must_have_a_title_and_say_whether_it_is_pre_existing() {
    let complete = json!({"summary": "s", "path": null, "evidence": [], "title": "t", "preExisting": true});
    let RoundResult::Review(result) = reviewed(json!([complete])).await.unwrap() else { panic!("no review") };
    let defect = &result.review.defects[0];
    assert!(defect.pre_existing && defect.title == "t", "{defect:?}");

    let without = |member: &str| {
        let mut defect = complete.clone();
        defect.as_object_mut().unwrap().remove(member);
        defect
    };
    let titled = |title: String| {
        let mut defect = complete.clone();
        defect["title"] = title.into();
        defect
    };
    for defect in [without("preExisting"), without("title"), titled(String::new()), titled("t".repeat(201))] {
        let refused = reviewed(json!([defect])).await.unwrap_err();
        assert_eq!(refused, RuntimeFailure(RuntimeError::InvalidInput), "{defect}");
    }
}

/// A process that refused its input leaves no answer: the run fails for the tool, not for an answer that was never given.
#[tokio::test]
async fn a_failed_model_process_is_not_reported_as_a_malformed_answer() {
    let refused = "Error: turn/start failed: Input exceeds the maximum length";
    let work = with_workflow(work(Stage::Baseline, &[]));
    let exit = ExitResult { code: Some(1), stderr: refused.to_owned(), terminated: true, ..ExitResult::default() };
    let harness = Setup::default().build().follow(&work, [action(|_| exit)]);
    assert_eq!(harness.fail(&work).await, RuntimeError::ToolUnavailable);
}

/// Prepares a decision whose answer is this text.
async fn decided(work: &RuntimeWorkInput, text: String) -> Result<RoundResult, RuntimeFailure> {
    let harness = Setup::default().build().follow(work, [action(move |_| json!(text))]);
    harness.run(&Ctx::background(), &crate::harness::perform(work)).await
}

#[tokio::test]
async fn prose_after_an_answer_is_ignored_and_a_second_answer_refused() {
    let (work, answer) = (work(Stage::Decision, &[]), candidate(Stage::Decision));
    let answered = decided(&work, format!("{answer}\n\nThat is the decision.")).await;
    let Ok(RoundResult::Work(result)) = answered else { panic!("the answer was refused: {answered:?}") };
    assert_eq!(result.candidate.title.as_deref(), answer["title"].as_str());
    for text in [format!("{answer}\n{answer}"), format!("Here it is: {answer}"), String::new()] {
        assert_eq!(decided(&work, text).await, Err(RuntimeFailure(RuntimeError::InvalidInput)));
    }
}
