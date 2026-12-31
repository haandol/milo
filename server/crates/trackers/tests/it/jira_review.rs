use std::sync::{Arc, Mutex};

use cstore::EventProvider;
use events::{LabelChange, TicketEvent, TicketReviewOutcome, TicketReviewWrite};
use http::Method;
use jsjson::{Object, Value, arr, obj};
use workscope::ticket::{REVIEW_LABEL, SECTION_END, SECTION_START, read_section, without_section};

use crate::fake::{AT, Answer, Fake, LATER, Sent, lines, ok};
use crate::review::{Review, failed, passed};

const READ: &str = "/rest/api/3/issue/10001?fields=summary,description,labels";
const PERSON: &str = "Show the shipping cost on the cart page.\nCustomers abandon checkout.";

fn paragraph(text: &str) -> Object {
    let content = if text.is_empty() { arr![] } else { arr![obj! { "type" => "text", "text" => text }] };
    obj! { "type" => "paragraph", "content" => content }
}

/// A description's nodes that a person wrote: they read as [`PERSON`].
fn person() -> Vec<Object> {
    let item = obj! { "type" => "listItem", "content" => [paragraph("Customers abandon checkout.")] };
    vec![
        paragraph("Show the shipping cost on the cart page."),
        obj! { "type" => "bulletList", "content" => [item] },
    ]
}

/// An issue as review writes change it, and the edits it was sent.
struct Issue {
    description: Value,
    labels: Vec<Value>,
    edits: Vec<Value>,
}

fn answers(issue: &mut Issue, sent: &Sent) -> Answer {
    let fields = obj! {
        "summary" => "Checkout shipping cost",
        "description" => &issue.description,
        "labels" => issue.labels.clone(),
    };
    if sent.path == READ {
        return ok(obj! { "id" => "10001", "fields" => fields });
    }
    if sent.path.starts_with("/rest/api/3/search/jql") {
        let fields = fields.with("created", AT).with("updated", LATER);
        let read = obj! { "id" => "10001", "key" => "ORD-1", "fields" => fields };
        return ok(obj! { "isLast" => true, "issues" => [read] });
    }
    assert_eq!(sent.line(), "PUT /rest/api/3/issue/10001");
    issue.edits.push(sent.body.clone());
    let description = sent.body.member("fields").member("description");
    if !description.is_undefined() {
        issue.description = description.clone();
    }
    for change in sent.body.member("update").member("labels").as_array().unwrap_or_default() {
        issue.labels.retain(|label| label != change.member("remove"));
        issue.labels.extend(change.as_object().unwrap().get("add").cloned());
    }
    Answer(204, Value::Null)
}

fn jira(nodes: Option<Vec<Object>>, labels: &[&str]) -> (Fake, Arc<Mutex<Issue>>) {
    let document = nodes.map(|nodes| obj! { "version" => 1, "type" => "doc", "content" => nodes });
    let labels = labels.iter().map(|label| Value::from(*label)).collect();
    let issue = Arc::new(Mutex::new(Issue { description: Value::or_null(document), labels, edits: Vec::new() }));
    let kept = issue.clone();
    (Fake::new(EventProvider::Jira, move |sent| answers(&mut kept.lock().unwrap(), sent)), issue)
}

fn marks(review: Review, label: LabelChange) -> TicketReviewWrite {
    TicketReviewWrite {
        object_id: "10001".into(),
        section: Some(review.section()),
        label: Some(label),
        ..TicketReviewWrite::default()
    }
}

fn labels(change: &str, name: &str) -> Value {
    obj! { "labels" => [obj! { change => name }] }.into()
}

async fn read(jira: &Fake) -> TicketEvent {
    jira.fetch(&["10001"], &[]).await.unwrap().remove(0)
}

#[tokio::test]
async fn the_persons_nodes_stay_with_one_section_at_their_end_and_the_label_goes_on_in_one_edit() {
    let (jira, issue) = jira(Some(person()), &[]);
    let seen = Mutex::new(Vec::new());
    let unchanged = |title: &str, body: &str| {
        seen.lock().unwrap().push((title.to_owned(), body.to_owned()));
        true
    };
    let add = marks(passed(), LabelChange::Add);
    assert_eq!(jira.review_if(&add, &unchanged).await.unwrap(), TicketReviewOutcome::Written);
    assert_eq!(*seen.lock().unwrap(), [("Checkout shipping cost".to_owned(), PERSON.to_owned())]);

    let edits = std::mem::take(&mut issue.lock().unwrap().edits);
    let [edit] = &edits[..] else { panic!("one edit: {edits:?}") };
    assert_eq!(*edit.member("update"), labels("add", REVIEW_LABEL));
    let description = edit.member("fields").member("description");
    // The document keeps the members it had, in their order.
    let members: Vec<String> = description.as_object().unwrap().keys().map(|key| key.to_string()).collect();
    assert_eq!(members, ["type", "version", "content"]);
    let nodes = description.member("content").as_array().unwrap();
    assert_eq!(Value::from(&nodes[..2]).to_json(), Value::from(person()).to_json());
    // The section's markers are bold text, its other lines plain paragraphs.
    let strong = [obj! { "type" => "strong" }];
    let bold = |text: &str| obj! { "type" => "paragraph", "content" => [obj! { "type" => "text", "text" => text, "marks" => strong.clone() }] };
    assert_eq!(nodes[2], bold(SECTION_START).into());
    assert_eq!(nodes[3], paragraph("").into());
    assert_eq!(*nodes.last().unwrap(), bold(SECTION_END).into());

    // What is read back is the person's text and the review that was written, with its record.
    let ticket = read(&jira).await;
    assert_eq!(without_section(&ticket.body), PERSON);
    assert_eq!(read_section(&ticket.body), Some(passed().read()));
    assert_eq!(ticket.ticket.unwrap().labels, [REVIEW_LABEL]);

    jira.review(&add).await.unwrap();
    assert!(issue.lock().unwrap().edits.is_empty());

    jira.review(&marks(failed(), LabelChange::Remove)).await.unwrap();
    let ticket = read(&jira).await;
    assert_eq!(read_section(&ticket.body), Some(failed().read()));
    assert_eq!(ticket.body.matches(SECTION_START).count(), 1);
    let issue = issue.lock().unwrap();
    assert_eq!((issue.edits.len(), issue.labels.len()), (1, 0));
    assert_eq!(*issue.edits[0].member("update"), labels("remove", REVIEW_LABEL));
    let nodes = issue.description.member("content").as_array().unwrap();
    assert_eq!(Value::from(&nodes[..2]).to_json(), Value::from(person()).to_json());
}

#[tokio::test]
async fn every_earlier_section_goes_and_a_start_marker_without_an_end_opens_none() {
    let section =
        |text: &str| vec![paragraph(&format!("**{SECTION_START}**")), paragraph(text), paragraph(SECTION_END)];
    let nodes = [section("first"), person(), section("second"), vec![paragraph(SECTION_START), paragraph("mine")]];
    let (jira, issue) = jira(Some(nodes.concat()), &[]);
    jira.review(&marks(passed(), LabelChange::Remove)).await.unwrap();
    let issue = issue.lock().unwrap();
    let nodes = issue.description.member("content").as_array().unwrap();
    let kept = [person(), vec![paragraph(SECTION_START), paragraph("mine")]].concat();
    assert_eq!(Value::from(&nodes[..4]).to_json(), Value::from(kept).to_json());
    assert_eq!(nodes.len(), 4 + passed().section().to_string().split('\n').count());
}

/// As when a person pasted the start line above their own text: only the block from the last start marker before an end
/// marker is Milo's.
#[tokio::test]
async fn what_follows_a_stray_start_marker_stays_however_often_the_review_is_written() {
    let theirs = [vec![paragraph(SECTION_START)], person()].concat();
    let (jira, issue) = jira(Some(theirs.clone()), &[]);
    for review in [passed(), failed(), passed()] {
        let lines = review.section().to_string().split('\n').count();
        jira.review(&marks(review, LabelChange::Remove)).await.unwrap();
        let issue = issue.lock().unwrap();
        let nodes = issue.description.member("content").as_array().unwrap();
        assert_eq!(nodes.len(), theirs.len() + lines);
        assert_eq!(Value::from(&nodes[..theirs.len()]).to_json(), Value::from(theirs.clone()).to_json());
    }
    assert_eq!(issue.lock().unwrap().edits.len(), 3);
    let body = read(&jira).await.body;
    assert_eq!(without_section(&body), format!("{SECTION_START}\n{PERSON}"));
    assert_eq!(read_section(&body), Some(passed().read()));
}

#[tokio::test]
async fn a_label_is_taken_off_as_the_person_spelled_it_and_an_empty_description_becomes_a_document() {
    let (jira, issue) = jira(None, &["Milo-Ticket-Reviewed", "backend"]);
    jira.review(&marks(passed(), LabelChange::Remove)).await.unwrap();
    let issue = issue.lock().unwrap();
    assert_eq!(*issue.edits[0].member("update"), labels("remove", "Milo-Ticket-Reviewed"));
    assert_eq!(issue.labels, ["backend".into()]);
    assert_eq!(*issue.description.member("type"), "doc".into());
    assert_eq!(*issue.description.member("version"), 1.into());
}

#[tokio::test]
async fn nothing_is_written_once_the_issue_no_longer_holds_the_reviewed_content() {
    let (jira, issue) = jira(Some(person()), &[]);
    let input = marks(passed(), LabelChange::Add);
    assert_eq!(jira.review_if(&input, &|_, _| false).await.unwrap(), TicketReviewOutcome::Skipped);
    assert_eq!(lines(&jira.sent()), [format!("{} {READ}", Method::GET)]);
    assert!(issue.lock().unwrap().edits.is_empty());
}
