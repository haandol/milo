//! A cause that came back after guidance was added.

use cstore::{Cause, ImprovementPointEnforcement, Review};
use factory_loop_domain::{awaiting_administrator, improvement_points};
use jsjson::{Object, Value};
use records::required;
use review::review_evidence_digest;
use storetest::Table;

use crate::acceptance::{ANSWERS, Answered, accept};

/// A recorded pattern review of one ignored instruction and its profile proposal, whose evidence names the cause as one
/// guidance no longer answers.
fn came_back() -> Answered {
    let is_text = |value: &Value, text: &str| value.as_js().is_some_and(|value| *value == *text);
    let is_of_ignored_instruction = |answered: &&Answered| {
        let evidence = answered.review.member("evidence");
        let proposals = answered.raw.array("proposals").unwrap_or_default();
        let causes = evidence.member("pattern").member("causes").as_array().unwrap_or_default();
        answered.failure.is_none()
            && is_text(evidence.member("kind"), "pattern")
            && matches!(proposals, [only] if is_text(only.member("target"), "profile"))
            && matches!(causes, [only] if is_text(only, Cause::InstructionIgnored.as_str()))
    };
    let mut answered = ANSWERS.iter().find(is_of_ignored_instruction).expect("a recorded pattern review").clone();
    let evidence = answered.run.object_mut("reviewSnapshot").expect("the frozen evidence");
    let pattern = evidence.object_mut("pattern").expect("a pattern");
    pattern.set("checkRequiredCauses", [Cause::InstructionIgnored.as_str()]);
    answered.review.set("evidenceDigest", review_evidence_digest(evidence));
    answered.review.set("evidence", &*evidence);
    answered
}

/// The review once the answer is accepted with its one proposal's check fields set.
async fn accepted(table: &Table, registered_check: Option<&str>, no_check_reason: Option<&str>) -> Review {
    let mut answered = came_back();
    let proposals = answered.raw.get_mut("proposals").and_then(Value::as_array_mut).expect("the proposals");
    let proposal: &mut Object = proposals[0].as_object_mut().expect("a proposal");
    proposal.set("registeredCheck", Value::or_null(registered_check));
    proposal.set("noCheckReason", Value::or_null(no_check_reason));
    let world = answered.world(table).await;
    let id = accept(&world, &answered).await.expect("an accepted answer");
    required::<Review>(&world.ctx, &*world.store, &id).await.expect("the review").value
}

#[tokio::test]
async fn a_proposal_with_a_check_is_a_point_that_needs_one() {
    let Some(table) = Table::create().await else { return };
    let review = accepted(&table, Some("node scripts/check-order.mjs verifies the rule."), None).await;
    let points = improvement_points(&review);
    let [point] = points.as_slice() else { panic!("{} points", points.len()) };
    assert_eq!(
        (point.check_required, point.enforcement),
        (Some(true), Some(ImprovementPointEnforcement::Registered))
    );
}

#[tokio::test]
async fn a_proposal_that_says_why_no_check_can_do_waits_for_the_administrator() {
    let Some(table) = Table::create().await else { return };
    let reason = "Only a person can tell whether the round looked at the scenario.";
    let review = accepted(&table, None, Some(reason)).await;
    let assessment = review.assessment.as_ref().expect("an assessment");
    let reasons: Vec<Option<&str>> =
        assessment.proposals.iter().map(|proposal| proposal.no_check_reason.as_deref()).collect();
    assert_eq!(reasons, [Some(reason)]);
    assert!(improvement_points(&review).is_empty(), "guidance is no batch point for the cause");
    assert_eq!(awaiting_administrator(&review), [Cause::InstructionIgnored]);
    assert!(assessment.summary.contains("관리자 확인 대기"), "{}", assessment.summary);
}

#[tokio::test]
async fn a_proposal_with_neither_is_not_accepted() {
    let Some(table) = Table::create().await else { return };
    let review = accepted(&table, None, None).await;
    assert!(review.assessment.as_ref().expect("an assessment").proposals.is_empty());
    assert!(awaiting_administrator(&review).is_empty());
}
