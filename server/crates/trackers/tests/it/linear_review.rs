use std::sync::{Arc, Mutex};

use cstore::EventProvider;
use domain::Code;
use events::{LabelChange, TicketReviewOutcome, TicketReviewWrite};
use jsjson::{Object, Value, obj};
use workscope::ticket::{REVIEW_LABEL, read_section};

use crate::fake::{Answer, Fake, Sent, code, data, operations};
use crate::review::{Review, failed, passed};

const PERSON: &str = "Show the shipping cost on the cart page.\n\nCustomers abandon checkout otherwise.";

/// The label of a workspace, or of a team.
#[derive(Clone)]
struct Label {
    id: String,
    name: String,
    is_group: bool,
    team: Option<String>,
}

fn label(id: &str, name: &str, team: Option<&str>) -> Label {
    Label { id: id.into(), name: name.into(), is_group: false, team: team.map(str::to_owned) }
}

/// An issue of team `team-1` and the labels of its workspace, as review writes change them.
struct Issue {
    description: Option<String>,
    carried: Vec<String>,
    labels: Vec<Label>,
}

impl Issue {
    fn text(&self) -> &str {
        self.description.as_deref().unwrap()
    }
}

fn texts(value: &Value) -> Vec<String> {
    let texts = value.as_array().unwrap_or_default().iter();
    texts.map(|text| text.as_js().unwrap().to_string()).collect()
}

fn answers(issue: &mut Issue, sent: &Sent) -> Answer {
    match sent.operation().as_str() {
        "MiloReviewIssue" => {
            let carried = issue.labels.iter().filter(|label| issue.carried.contains(&label.id));
            let carried: Value = carried.map(|label| obj! { "id" => &label.id, "name" => &label.name }).collect();
            let read = obj! {
                "id" => "issue-1",
                "title" => "Checkout shipping cost",
                "description" => Value::or_null(issue.description.clone()),
                "team" => obj! { "id" => "team-1" },
                "labels" => obj! { "nodes" => carried },
            };
            data("issue", read)
        }
        "MiloReviewLabels" => {
            let name = sent.variable("name").as_js().unwrap().to_string();
            let named = issue.labels.iter().filter(|label| label.name.eq_ignore_ascii_case(&name));
            let nodes: Value = named
                .map(|label| {
                    let team = label.team.as_ref().map(|team| obj! { "id" => team });
                    let node = obj! { "id" => &label.id, "name" => &label.name, "isGroup" => label.is_group };
                    node.with("team", Value::or_null(team))
                })
                .collect();
            data("issueLabels", obj! { "nodes" => nodes })
        }
        "MiloReviewLabelCreate" => {
            let text = |name: &str| sent.variable(name).as_js().unwrap().to_string();
            issue.labels.push(label("created", &text("name"), Some(&text("team"))));
            data("issueLabelCreate", obj! { "success" => true, "issueLabel" => obj! { "id" => "created" } })
        }
        "MiloReviewMarks" => {
            let input = sent.variable("input");
            if let Some(description) = input.member("description").as_js() {
                issue.description = Some(description.to_string());
            }
            let removed = texts(input.member("removedLabelIds"));
            issue.carried.retain(|id| !removed.contains(id));
            issue.carried.extend(texts(input.member("addedLabelIds")));
            data("issueUpdate", obj! { "success" => true })
        }
        operation => panic!("unexpected {operation}"),
    }
}

fn linear(description: Option<&str>, labels: Vec<Label>) -> (Fake, Arc<Mutex<Issue>>) {
    let issue = Issue { description: description.map(str::to_owned), carried: Vec::new(), labels };
    let issue = Arc::new(Mutex::new(issue));
    let kept = issue.clone();
    (Fake::new(EventProvider::Linear, move |sent| answers(&mut kept.lock().unwrap(), sent)), issue)
}

fn marks(review: Option<Review>, label: LabelChange) -> TicketReviewWrite {
    TicketReviewWrite {
        object_id: "issue-1".into(),
        section: review.map(|review| review.section()),
        label: Some(label),
        ..TicketReviewWrite::default()
    }
}

fn update(input: Object) -> String {
    obj! { "id" => "issue-1", "input" => input }.to_json()
}

#[tokio::test]
async fn the_team_gets_a_label_only_when_it_can_use_none_and_the_issue_is_updated_once() {
    // Another team's label cannot go on this issue.
    let (linear, issue) = linear(Some(PERSON), vec![label("other-team", REVIEW_LABEL, Some("team-2"))]);
    let seen = Mutex::new(Vec::new());
    let unchanged = |title: &str, body: &str| {
        seen.lock().unwrap().push((title.to_owned(), body.to_owned()));
        true
    };
    let add = marks(Some(passed()), LabelChange::Add);
    assert_eq!(linear.review_if(&add, &unchanged).await.unwrap(), TicketReviewOutcome::Written);
    assert_eq!(*seen.lock().unwrap(), [("Checkout shipping cost".to_owned(), PERSON.to_owned())]);
    let sent = linear.take();
    let expected = ["MiloReviewIssue", "MiloReviewLabels", "MiloReviewLabelCreate", "MiloReviewMarks"];
    assert_eq!(operations(&sent), expected);
    assert_eq!(sent[2].variables(), obj! { "name" => REVIEW_LABEL, "team" => "team-1" }.to_json());
    let description = format!("{PERSON}\n\n{}", passed().section());
    let written = obj! { "description" => &description, "addedLabelIds" => ["created"] };
    assert_eq!(sent[3].variables(), update(written));
    assert_eq!(read_section(issue.lock().unwrap().text()), Some(passed().read()));

    // Marks already as wanted send no mutation and make no second label.
    linear.review(&add).await.unwrap();
    assert_eq!(operations(&linear.sent()), ["MiloReviewIssue"]);
    assert_eq!(issue.lock().unwrap().labels.len(), 2);
}

#[tokio::test]
async fn a_label_of_the_workspace_or_team_is_used_whatever_its_case_and_taken_off_again() {
    for team in [None, Some("team-1")] {
        let group = Label { is_group: true, ..label("group", REVIEW_LABEL, None) };
        let labels = vec![group, label("usable", "Milo-Ticket-Reviewed", team)];
        let reviewed = |review: Review| format!("{PERSON}\n\n{}", review.section());
        let (linear, issue) = linear(Some(&reviewed(failed())), labels);
        linear.review(&marks(Some(passed()), LabelChange::Add)).await.unwrap();
        assert_eq!(operations(&linear.take()), ["MiloReviewIssue", "MiloReviewLabels", "MiloReviewMarks"]);
        assert_eq!(issue.lock().unwrap().carried, ["usable"]);
        assert_eq!(issue.lock().unwrap().text(), reviewed(passed()));

        linear.review(&marks(None, LabelChange::Remove)).await.unwrap();
        assert_eq!(linear.last().variables(), update(obj! { "removedLabelIds" => ["usable"] }));
        // The label itself stays.
        let issue = issue.lock().unwrap();
        assert_eq!((issue.carried.len(), issue.labels.len()), (0, 2));
    }
}

#[tokio::test]
async fn an_issue_without_a_description_gets_the_section_alone() {
    let (linear, issue) = linear(None, vec![]);
    linear.review(&marks(Some(failed()), LabelChange::Remove)).await.unwrap();
    assert_eq!(issue.lock().unwrap().text(), failed().section().to_string());
}

#[tokio::test]
async fn nothing_is_written_once_the_issue_no_longer_holds_the_reviewed_content() {
    let (linear, issue) = linear(Some(PERSON), vec![]);
    let input = marks(Some(passed()), LabelChange::Add);
    assert_eq!(linear.review_if(&input, &|_, _| false).await.unwrap(), TicketReviewOutcome::Skipped);
    assert_eq!(operations(&linear.sent()), ["MiloReviewIssue"]);
    let issue = issue.lock().unwrap();
    assert_eq!((issue.text(), issue.carried.len(), issue.labels.len()), (PERSON, 0, 0));
}

#[tokio::test]
async fn marks_linear_does_not_confirm_are_a_conflict_or_an_unknown_outcome() {
    for (marked, expected) in [(obj! { "success" => false }, Code::Conflict), (Object::new(), Code::OutcomeUnknown)]
    {
        let (_, issue) = linear(Some(PERSON), vec![]);
        let linear = Fake::new(EventProvider::Linear, move |sent| match sent.operation().as_str() {
            "MiloReviewMarks" => data("issueUpdate", marked.clone()),
            _ => answers(&mut issue.lock().unwrap(), sent),
        });
        assert_eq!(code(linear.review(&marks(Some(passed()), LabelChange::Add)).await), expected);
    }
}

#[tokio::test]
async fn no_label_is_created_after_a_list_of_labels_that_cannot_be_read() {
    let (_, issue) = linear(Some(PERSON), vec![]);
    let unreadable = obj! { "id" => "other", "name" => "Other", "isGroup" => false, "team" => ["team-1"] };
    let linear = Fake::new(EventProvider::Linear, move |sent| match sent.operation().as_str() {
        "MiloReviewLabels" => data("issueLabels", obj! { "nodes" => [unreadable.clone()] }),
        _ => answers(&mut issue.lock().unwrap(), sent),
    });
    assert!(linear.review(&marks(Some(passed()), LabelChange::Add)).await.is_err());
    assert_eq!(operations(&linear.sent()), ["MiloReviewIssue", "MiloReviewLabels"]);
}

/// The label is there under an id the answer does not tell; the next write finds it by its name.
#[tokio::test]
async fn a_created_label_the_answer_does_not_name_is_an_unknown_outcome() {
    for created in [Value::Null, Object::new().into()] {
        let (_, issue) = linear(Some(PERSON), vec![]);
        let linear = Fake::new(EventProvider::Linear, move |sent| {
            let answer = answers(&mut issue.lock().unwrap(), sent);
            match sent.operation().as_str() {
                "MiloReviewLabelCreate" => {
                    data("issueLabelCreate", obj! { "success" => true, "issueLabel" => &created })
                }
                _ => answer,
            }
        });
        let add = marks(Some(passed()), LabelChange::Add);
        assert_eq!(code(linear.review(&add).await), Code::OutcomeUnknown);
        linear.take();
        assert_eq!(linear.review(&add).await.unwrap(), TicketReviewOutcome::Written);
        assert_eq!(operations(&linear.sent()), ["MiloReviewIssue", "MiloReviewLabels", "MiloReviewMarks"]);
    }
}
