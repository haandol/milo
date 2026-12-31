//! A failed review that only Milo itself can resolve is made again without an edit of the ticket.

use cstore::{TicketReviewRequiredItem, TicketTicketReviewStatus, WorkRequestState};
use store::atomic;
use tickets::{milo_caused_review, reopen_milo_caused_review, ticket_review_of};
use workscope::scope::MODEL_NOT_ADOPTED;
use workscope::ticket::{AFFECTED_PATH_UNVERIFIED, PayloadRecord, Shown};

use crate::support::{World, edited_request, verdict};

/// The recorded project whose plain request waits for clarification after a failed review that asked these questions and
/// found these items missing.
async fn clarifying(missing: &[TicketReviewRequiredItem], questions: &[&str]) -> Option<World> {
    let needs_clarification = edited_request("plain", |request| {
        request.set("state", WorkRequestState::NeedsClarification.as_str());
    });
    let world = World::start(needs_clarification).await?;
    let record = PayloadRecord {
        missing: missing.to_vec(),
        questions: questions.iter().map(|question| (*question).to_owned()).collect(),
        ..verdict().record
    };
    let failed = Shown { status: TicketTicketReviewStatus::Failed, record };
    world.record(&world.request("plain").await, "run-1", &failed).await.unwrap();
    Some(world)
}

impl World {
    async fn is_milo_caused(&self) -> bool {
        let request = self.request("plain").await;
        milo_caused_review(&self.ctx, &self.context, &request).await.unwrap().is_some()
    }

    /// Whether the plain request's review was withdrawn to be made again.
    async fn reopen(&self) -> bool {
        let (context, request) = (&*self.context, &self.request("plain").await);
        let reopened = atomic(&*context.store, &self.ctx, |ctx| async move {
            reopen_milo_caused_review(&ctx, context, request).await
        });
        reopened.await.unwrap()
    }

    async fn withdrawals(&self) -> usize {
        let audits = self.review_audits().await;
        audits.iter().filter(|audit| *audit == "system ticket_review.withdrawn").count()
    }
}

/// The review asked the requester only what Milo has to resolve: no adopted model, and a gap in its own verification. It
/// is withdrawn, and the request is received again without an analysis and with its content as it was, so the same
/// content is reviewed once more; the new verdict takes the withdrawn one's place under the same id.
#[tokio::test]
async fn a_failed_review_that_milo_caused_is_made_again_without_an_edit() {
    let unverified = format!("{AFFECTED_PATH_UNVERIFIED}src/a.ts");
    let Some(world) = clarifying(&[], &[MODEL_NOT_ADOPTED, &unverified]).await else { return };
    let before = world.request("plain").await;
    let review = ticket_review_of(&world.ctx, &world.context, &before).await.unwrap().expect("the failure");
    assert!(world.is_milo_caused().await);
    assert!(world.reopen().await);

    let after = world.request("plain").await;
    assert_eq!((after.state, &after.analysis), (WorkRequestState::Received, &None));
    assert_eq!(
        (&after.source.revision, &after.title, &after.body),
        (&before.source.revision, &before.title, &before.body)
    );
    assert_eq!(ticket_review_of(&world.ctx, &world.context, &after).await.unwrap(), None);
    assert_eq!(world.withdrawals().await, 1);
    assert!(!world.reopen().await, "a received request was reopened");

    world.record(&after, "run-2", &verdict()).await.unwrap();
    let again = ticket_review_of(&world.ctx, &world.context, &after).await.unwrap().expect("the new verdict");
    assert_eq!((&again.id, again.status), (&review.id, TicketTicketReviewStatus::Passed));
}

/// A review the requester has to answer stays as it is until the ticket is edited.
#[tokio::test]
async fn a_failed_review_that_the_requester_has_to_answer_stays() {
    const REFUND: &str = "Which delivery window allows a refund?";
    let cases: [(&str, &[TicketReviewRequiredItem], &[&str]); 3] = [
        ("a requester's question", &[], &[REFUND]),
        ("a missing intent", &[TicketReviewRequiredItem::Intent], &[MODEL_NOT_ADOPTED]),
        ("a question among Milo's causes", &[], &[MODEL_NOT_ADOPTED, REFUND]),
    ];
    for (case, missing, questions) in cases {
        let Some(world) = clarifying(missing, questions).await else { return };
        assert!(!world.is_milo_caused().await, "{case}");
        assert!(!world.reopen().await, "{case}");
        let request = world.request("plain").await;
        assert_eq!(request.state, WorkRequestState::NeedsClarification, "{case}");
        assert!(ticket_review_of(&world.ctx, &world.context, &request).await.unwrap().is_some(), "{case}");
        assert_eq!(world.withdrawals().await, 0, "{case}");
    }
}
