use std::sync::{Arc, Mutex};

use cstore::{EventProvider, Nullable, ProfileFactoryTrackerStates, TicketStatusRecordStage};
use events::{LabelChange, TicketReviewOutcome, TicketReviewWrite, TicketWrite};
use http::Method;
use jsjson::{Value, arr, obj};
use workscope::ticket::{REVIEW_LABEL, SECTION_START, read_section, without_section};

use crate::fake::{Fake, Sent, lines, ok};
use crate::review::{Review, failed, passed};

const PERSON: &str = "Show the shipping cost on the cart page.\n\nCustomers abandon checkout otherwise.";
const PATCH: &str = "PATCH /repos/team/repository/issues/7";

/// An issue that review writes change.
#[derive(Clone)]
struct Issue {
    body: Option<String>,
    labels: Vec<String>,
}

fn answers(issue: &mut Issue, sent: &Sent) -> Value {
    let path = "/repos/team/repository/issues/7";
    match (&sent.method, sent.path.as_str()) {
        (&Method::GET, "/user") => return obj! { "id" => 1 }.into(),
        (&Method::GET, listed) if listed.starts_with("/repos/team/repository/issues/7/comments") => return arr![],
        (&Method::POST, commented) if commented.ends_with("/comments") => return obj! { "id" => 5 }.into(),
        (&Method::GET, read) if read == path => {}
        (&Method::PATCH, edited) if edited == path => {
            issue.body = Some(sent.body.member("body").as_js().unwrap().to_string());
        }
        (&Method::POST, labels) if labels.ends_with("/issues/7/labels") => {
            let added = sent.body.member("labels").as_array().unwrap().iter();
            issue.labels.extend(added.map(|label| label.as_js().unwrap().to_string()));
        }
        (&Method::DELETE, label) => {
            let name = label.rsplit('/').next().unwrap();
            issue.labels.retain(|label| !label.eq_ignore_ascii_case(name));
        }
        _ => panic!("unexpected {}", sent.line()),
    }
    let labels: Value = issue.labels.iter().map(|name| obj! { "name" => name }).collect();
    let body = Value::or_null(issue.body.clone());
    obj! { "title" => "Checkout shipping cost", "body" => body, "labels" => labels }.into()
}

fn github(body: Option<&str>, labels: &[&str]) -> (Fake, Arc<Mutex<Issue>>) {
    let labels = labels.iter().map(|label| (*label).to_owned()).collect();
    let issue = Arc::new(Mutex::new(Issue { body: body.map(str::to_owned), labels }));
    let kept = issue.clone();
    let github = Fake::new(EventProvider::Github, move |sent| ok(answers(&mut kept.lock().unwrap(), sent)));
    (github, issue)
}

fn marks(review: Option<Review>, label: Option<LabelChange>) -> TicketReviewWrite {
    TicketReviewWrite {
        object_id: "7".into(),
        url: Some("https://github.com/team/repository/issues/7".into()),
        section: review.map(|review| review.section()),
        label,
    }
}

/// The requests so far that are not reads.
fn writes(github: &Fake) -> Vec<Sent> {
    github.take().into_iter().filter(|sent| sent.method != Method::GET).collect()
}

#[tokio::test]
async fn the_persons_text_stays_with_one_section_at_its_end_and_the_label_is_put_on_once() {
    let (github, issue) = github(Some(PERSON), &[]);
    let seen = Mutex::new(Vec::new());
    let unchanged = |title: &str, body: &str| {
        seen.lock().unwrap().push((title.to_owned(), body.to_owned()));
        true
    };
    let add = marks(Some(passed()), Some(LabelChange::Add));
    assert_eq!(github.review_if(&add, &unchanged).await.unwrap(), TicketReviewOutcome::Written);
    // The check sees the issue as it was read right before the write.
    assert_eq!(*seen.lock().unwrap(), [("Checkout shipping cost".to_owned(), PERSON.to_owned())]);
    let sent = writes(&github);
    assert_eq!(lines(&sent), [PATCH, "POST /repos/team/repository/issues/7/labels"]);
    let body = format!("{PERSON}\n\n{}", passed().section());
    assert_eq!(sent[0].body, obj! { "body" => &body }.into());
    assert_eq!(sent[1].body, obj! { "labels" => [REVIEW_LABEL] }.into());
    // What is read back is the person's text and the review that was written, with its record.
    assert_eq!(without_section(&body), PERSON);
    assert_eq!(read_section(&body), Some(passed().read()));

    github.review(&add).await.unwrap();
    assert!(writes(&github).is_empty());

    github.review(&marks(Some(failed()), Some(LabelChange::Remove))).await.unwrap();
    let taken_off = format!("DELETE /repos/team/repository/issues/7/labels/{REVIEW_LABEL}");
    assert_eq!(lines(&writes(&github)), [PATCH, &taken_off]);
    let Issue { body, labels } = issue.lock().unwrap().clone();
    let body = body.unwrap();
    assert_eq!(body, format!("{PERSON}\n\n{}", failed().section()));
    assert_eq!((body.matches(SECTION_START).count(), labels.len()), (1, 0));
    assert_eq!(read_section(&body), Some(failed().read()));

    github.review(&marks(None, Some(LabelChange::Remove))).await.unwrap();
    assert!(writes(&github).is_empty());
}

#[tokio::test]
async fn text_after_the_section_stays_and_a_label_in_another_case_is_not_added_again() {
    let original = format!("{PERSON}\n\n{}\n\nAdded later by a person.", failed().section());
    let (github, issue) = github(Some(&original), &["Milo-Ticket-Reviewed"]);
    github.review(&marks(Some(passed()), Some(LabelChange::Add))).await.unwrap();
    assert_eq!(lines(&writes(&github)), [PATCH]);
    let body = issue.lock().unwrap().body.clone().unwrap();
    assert_eq!(without_section(&body), without_section(&original));
    assert!(without_section(&body).contains("Added later by a person."));
    assert!(body.ends_with(&format!("\n\n{}", passed().section())));
    assert_eq!(read_section(&body), Some(passed().read()));
}

#[tokio::test]
async fn a_section_is_written_into_a_body_that_was_empty() {
    let (github, issue) = github(None, &[]);
    github.review(&marks(Some(passed()), None)).await.unwrap();
    assert_eq!(issue.lock().unwrap().body, Some(passed().section().to_string()));
}

#[tokio::test]
async fn nothing_is_written_once_the_issue_no_longer_holds_the_reviewed_content() {
    let (github, _) = github(Some(PERSON), &[]);
    let input = marks(Some(passed()), Some(LabelChange::Add));
    assert_eq!(github.review_if(&input, &|_, _| false).await.unwrap(), TicketReviewOutcome::Skipped);
    assert_eq!(lines(&github.sent()), ["GET /repos/team/repository/issues/7"]);
}

#[tokio::test]
async fn a_passed_review_shows_on_the_comment_and_never_as_a_progress_label() {
    let (github, _) = github(Some(PERSON), &[]);
    let states = ProfileFactoryTrackerStates {
        ticket_reviewed: Some("Ready".into()),
        ..ProfileFactoryTrackerStates::default()
    };
    let write = TicketWrite {
        object_id: "7".into(),
        url: Some("https://github.com/team/repository/issues/7".into()),
        body: "Milo marker".into(),
        marker: "marker".into(),
        stage: Some(TicketStatusRecordStage::TicketReviewed),
        states,
        ..TicketWrite::default()
    };
    let outcome = github.write(&write).await.unwrap();
    assert_eq!((outcome.comment_id.as_str(), outcome.transitioned, outcome.state), ("5", false, Nullable::Absent));
    assert_eq!(lines(&writes(&github)), ["POST /repos/team/repository/issues/7/comments"]);
}
