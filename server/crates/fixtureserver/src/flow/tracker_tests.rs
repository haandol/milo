use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use base::Result;
use connectors::providerhttp::Client;
use cruntime::EventKind;
use cstore::{EventConnection, EventProvider, ProfileFactoryTrackerStates, TicketStatusRecordStage as Stage};
use ctx::Ctx;
use domain::{Code, code_of, fail};
use events::{Credential, LabelChange, PollOptions, Port, TicketReviewOutcome, TicketReviewWrite, TicketWrite};
use workscope::ticket::{REVIEW_LABEL, SECTION_END, SECTION_START};

use super::{FlowTracker, State};

/// A tracker with the ticket of `TEAM`, and its clock.
fn tracker() -> (FlowTracker, Arc<AtomicI64>) {
    let network = httpc::HttpClient::new(httpc::Options { environment_proxies: false, gzip: false });
    let shipped = trackers::connector(Arc::new(Client::new(Arc::new(network), Vec::new(), false))).unwrap();
    let now = Arc::new(AtomicI64::new(1_000));
    let clock = {
        let now = now.clone();
        Arc::new(move || now.load(Ordering::Relaxed))
    };
    let tracker = FlowTracker::new(Arc::new(shipped), clock);
    tracker.file("TEAM", "Title", "Body");
    (tracker, now)
}

fn connection(team: &str) -> EventConnection {
    EventConnection { scope: team.to_owned(), ..EventConnection::new(EventProvider::Linear) }
}

fn write(stage: Stage) -> TicketWrite {
    let name = |state: State| Some(state.name().to_owned());
    TicketWrite {
        object_id: "issue-TEAM".to_owned(),
        body: "Status".into(),
        stage: Some(stage),
        states: ProfileFactoryTrackerStates {
            started: name(State::InProgress),
            review: name(State::InReview),
            done: name(State::Done),
            ticket_reviewed: None,
        },
        ..TicketWrite::default()
    }
}

#[tokio::test]
async fn a_poll_answers_the_ticket_of_the_connections_team_as_it_is() {
    let (tracker, now) = tracker();
    let (ctx, credential) = (Ctx::background(), Credential::default());
    let poll = async |team: &str| {
        tracker
            .poll(&ctx, &connection(team), &credential, PollOptions { now: 0, timeout_ms: None })
            .await
            .unwrap()
            .events
    };
    assert!(poll("OTHER").await.is_empty());
    let filed = poll("TEAM").await.pop().unwrap();
    assert_eq!((filed.kind, &*filed.title, &*filed.body), (EventKind::Created, "Title", "Body"));

    // A change is dated later than what was there, also within the same millisecond.
    tracker.edit("TEAM", |ticket| ticket.body = "Changed".to_owned());
    let changed = poll("TEAM").await.pop().unwrap();
    assert_eq!((changed.kind, &*changed.body), (EventKind::Updated, "Changed"));
    assert!(changed.occurred_at > filed.occurred_at && changed.revision != filed.revision);
    now.store(9_000, Ordering::Relaxed);
    tracker.edit("TEAM", |ticket| ticket.state = State::Done);
    let closed = poll("TEAM").await.pop().unwrap();
    assert_eq!((closed.kind, closed.occurred_at), (EventKind::Closed, 9_000.0));
}

#[tokio::test]
async fn a_status_goes_forward_only_and_is_told_before_it_is_sent() {
    let (tracker, _) = tracker();
    let (ctx, credential) = (Ctx::background(), Credential::default());
    let refuse = |_: Ctx, state: String| async move {
        assert_eq!(state, "In Review");
        fail(Code::Conflict)
    };
    let connection_of_team = connection("TEAM");
    let refused =
        tracker.ticket_write(&ctx, &connection_of_team, &credential, &write(Stage::Review), Some(&refuse)).await;
    assert_eq!(code_of(&refused.unwrap_err()), Code::Conflict);
    assert_eq!(tracker.ticket("TEAM").unwrap().state, State::Todo);

    let send = async |stage| {
        let outcome = tracker.ticket_write(&ctx, &connection_of_team, &credential, &write(stage), None).await;
        (outcome.unwrap().transitioned, tracker.ticket("TEAM").unwrap().state)
    };
    assert_eq!(send(Stage::Review).await, (true, State::InReview));
    assert_eq!(send(Stage::Started).await, (false, State::InReview));
    assert_eq!(send(Stage::TicketReviewed).await, (false, State::InReview));
    assert_eq!(send(Stage::Done).await, (true, State::Done));
    let comments = tracker.ticket("TEAM").unwrap().comments;
    assert_eq!(comments.values().collect::<Vec<_>>(), ["Status"], "one comment is kept up to date");

    let other = tracker.ticket_write(&ctx, &connection("OTHER"), &credential, &write(Stage::Done), None).await;
    assert_eq!(code_of(&other.unwrap_err()), Code::NotFound);
}

#[tokio::test]
async fn a_review_is_written_only_on_the_ticket_it_was_made_of() {
    let (tracker, _) = tracker();
    let review = async |section: Option<&str>, label, title: &str| -> Result<TicketReviewOutcome> {
        let input = TicketReviewWrite {
            object_id: "issue-TEAM".to_owned(),
            url: None,
            section: section.map(Into::into),
            label,
        };
        let unchanged = |found: &str, _: &str| found == title;
        tracker
            .ticket_review(&Ctx::background(), &connection("TEAM"), &Credential::default(), &input, &unchanged)
            .await
    };
    let section = format!("**{SECTION_START}**\n\n**{SECTION_END}**");
    let before = tracker.ticket("TEAM").unwrap();
    let skipped = review(Some(&section), Some(LabelChange::Add), "Another title").await.unwrap();
    assert_eq!(skipped, TicketReviewOutcome::Skipped);
    assert_eq!(tracker.ticket("TEAM").unwrap(), before);

    for _ in 0..2 {
        review(Some(&section), Some(LabelChange::Add), "Title").await.unwrap();
    }
    let marked = tracker.ticket("TEAM").unwrap();
    assert_eq!(marked.labels, [REVIEW_LABEL]);
    assert_eq!(marked.body, format!("Body\n\n{section}"));
    review(None, Some(LabelChange::Remove), "Title").await.unwrap();
    let ticket = tracker.ticket("TEAM").unwrap();
    assert_eq!((ticket.labels.len(), ticket.body), (0, marked.body));
}
