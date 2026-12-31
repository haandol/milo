//! Which causes need a check because guidance did not stop them.

use cstore::{
    Cause, Evolution, EvolutionStatus, EvolutionTargetKind, Review, ReviewKind, ReviewStatus, Run, WorkRequest,
};
use factory_loop_domain::improvement_of;
use jsjson::Value;
use loop_evolutions::check_required_causes;
use records::Entry;
use replaytest::{Case, World};
use store::Kind;

use crate::recording::RECORDING;
use crate::review_rules::with_decision_basis;
use crate::support::{all, save};

/// A project whose activated batch answered a cause by guidance only, after a review of one request's work under the
/// activated definition found the cause again. None skips the test.
async fn recurred_once() -> Option<World> {
    let calls = &RECORDING.calls;
    let is_recurrence = |case: &&Case| {
        case.test.contains("proposes the replaced profile once a cause recurs in two different requests")
    };
    let last = calls.cases.iter().rfind(is_recurrence).expect("a recorded recurrence");
    World::start(calls, &Case { before: last.after, source: Vec::new(), ..last.clone() }, with_decision_basis).await
}

/// The batch's run.
async fn batch(world: &World) -> Entry<Run> {
    let runs = all::<Run>(world).await;
    runs.into_iter().find(|run| improvement_of(&run.value).is_some()).expect("a batch")
}

/// Has a review of another request's work find the cause as the recorded one did.
async fn recur_in_another_request(world: &World) {
    let evolutions = all::<Evolution>(world).await;
    let adopted = evolutions.iter().filter(|bundle| bundle.value.status == EvolutionStatus::Adopted);
    let mut targets = adopted.flat_map(|bundle| &bundle.value.targets);
    let profile_id = &targets.find(|target| target.kind == EvolutionTargetKind::Profile).expect("a profile").id;
    let is_recurrence = |review: &&Entry<Review>| {
        let review = &review.value;
        let findings = review.assessment.iter().flat_map(|assessment| &assessment.findings);
        review.kind == ReviewKind::Session
            && review.status == ReviewStatus::Completed
            && review.evidence.sessions.iter().any(|session| session.profile.id == *profile_id)
            && findings.into_iter().any(|finding| finding.cause == Some(Cause::InstructionIgnored))
    };
    let reviews = all::<Review>(world).await;
    let review = reviews.iter().find(is_recurrence).expect("a review under the activated definition");
    let requests = all::<WorkRequest>(world).await;
    let reviewed = requests.iter().find(|request| Some(&request.value.id) == review.value.request_id.as_ref());
    let logical_key = &reviewed.expect("the reviewed request").value.logical_key;
    let other = requests.iter().find(|request| request.value.logical_key != *logical_key).expect("another request");
    let again =
        review.object().clone().with("id", "recurred").with("requestId", &*other.value.id).with("revision", 0);
    save(world, Kind::Reviews, &again).await;
}

/// Records how each of the batch's points is enforced.
async fn enforce_by(world: &World, enforcement: &str) {
    let batch = batch(world).await;
    let mut record = batch.object().clone();
    let points = record.object_mut("improvement").and_then(|improvement| improvement.get_mut("points"));
    for point in points.and_then(Value::as_array_mut).expect("points").iter_mut().filter_map(Value::as_object_mut) {
        point.set("enforcement", enforcement);
    }
    save(world, Kind::Runs, &record).await;
}

/// One request that met the cause again is no reason, and neither is a cause that a check already enforces. A point that
/// was recorded without how it is enforced reads as its proposal plans, here as guidance.
#[tokio::test]
async fn a_cause_that_guidance_did_not_stop_needs_a_check() {
    let Some(world) = recurred_once().await else { return };
    let batch = batch(&world).await.value;
    let points = &improvement_of(&batch).expect("an improvement").points;
    assert!(points.iter().all(|point| point.enforcement.is_none()), "points without how they are enforced");
    let required =
        || async { check_required_causes(&world.ctx, &*world.store, &batch.project_id).await.expect("the causes") };
    let none: [Cause; 0] = [];
    assert_eq!(required().await, none, "after one request met it again");
    recur_in_another_request(&world).await;
    assert_eq!(required().await, [Cause::InstructionIgnored], "after two did");
    enforce_by(&world, "guidance").await;
    assert_eq!(required().await, [Cause::InstructionIgnored], "enforced by guidance");
    enforce_by(&world, "registered").await;
    assert_eq!(required().await, none, "enforced by a check");
}
