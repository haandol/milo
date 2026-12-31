//! What the analysis of a ticket request that leaves points open comes to.

use cstore::{TicketReview, TicketTicketReviewStatus};
use domain::ModelOutputRejected;
use jsjson::{Object, Value};
use replaytest::Case;
use store::Kind;
use workscope::ticket::{CONTRACT_UNEVIDENCED, EVIDENCE_UNVERIFIED, milo_caused_failure};

use crate::recording::{RECORDING, accepted, with_argument};
use crate::scene::Scene;

/// The analysis of a ticket request that asks the requester a question, with these uncertainties in place of its own.
fn uncertain(uncertainties: &[&str]) -> Case {
    let test = "starts no analysis or code work for the earlier ready revision while the newer ticket revision is \
                needs_clarification";
    let case = accepted("accept", |case| case.test.ends_with(test));
    let set = |candidate: &mut Object| {
        let analysis = candidate.object_mut("analysis").expect("an analysis");
        analysis.set("uncertainties", uncertainties.iter().copied().collect::<Value>());
    };
    let case = with_argument(case, "candidate", set);
    with_argument(&case, "result", |result| set(result.object_mut("candidate").expect("the result's candidate")))
}

/// Evidence the control service could not verify in the fixed source is no point the requester left open: the run is
/// refused naming it, so that it fails and is tried again, and nothing is recorded.
#[tokio::test(flavor = "multi_thread")]
async fn a_review_with_only_milos_own_causes_records_no_verdict() {
    let case = uncertain(&[EVIDENCE_UNVERIFIED]);
    let Some(scene) = Scene::start(&case).await else { return };
    let refused = scene.make(&case).await.unwrap_err();
    let rejected = refused.find::<ModelOutputRejected>().expect("a refusal of the model's answer");
    assert_eq!(rejected.unverified, [EVIDENCE_UNVERIFIED]);
    scene.assert_holds(&RECORDING.records(case.before)).await;
}

/// The review fails with the questions that are the requester's; Milo's own causes are not asked of them.
#[tokio::test(flavor = "multi_thread")]
async fn a_review_asks_the_requester_only_what_they_can_answer() {
    let question = "Which delivery window allows a refund?";
    let case = uncertain(&[EVIDENCE_UNVERIFIED, question, CONTRACT_UNEVIDENCED]);
    let Some(scene) = Scene::start(&case).await else { return };
    scene.make(&case).await.unwrap();
    let earlier = RECORDING.records(case.before);
    let mut reviews: Vec<TicketReview> = scene.listed().await;
    reviews.retain(|review| earlier.json(Kind::TicketReviews, &review.id).is_none());
    let [review] = reviews.try_into().expect("one new review");
    assert_eq!(review.status, TicketTicketReviewStatus::Failed);
    assert_eq!(review.questions, [question]);
    assert!(!milo_caused_failure(Some(&review)));
}
