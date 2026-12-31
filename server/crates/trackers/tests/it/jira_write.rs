use std::sync::{Arc, Mutex};

use cstore::{
    EventConnectionWriteAccessState, EventProvider, Nullable, ProfileFactoryTrackerStates, TicketStatusRecordStage,
};
use ctx::Ctx;
use domain::Code;
use events::{TicketAccess, TicketWrite};
use http::Method;
use jsjson::{Object, Value, arr, obj};

use crate::fake::{Answer, Fake, Sent, code, lines, ok};

const MARKER: &str = "<!-- milo-ticket-status -->";
const ISSUE: &str = "/rest/api/3/issue/10001";
const MYSELF: &str = "/rest/api/3/myself";

fn status(stage: TicketStatusRecordStage, states: ProfileFactoryTrackerStates) -> TicketWrite {
    TicketWrite {
        object_id: "10001".into(),
        body: format!("**Milo 진행 상황**\n\n{MARKER}").into(),
        marker: MARKER.into(),
        stage: Some(stage),
        states,
        ..TicketWrite::default()
    }
}

fn state(name: &str, category: &str) -> Object {
    obj! { "name" => name, "statusCategory" => obj! { "key" => category } }
}

fn text(text: &str) -> Object {
    obj! { "type" => "doc", "content" => [obj! { "type" => "paragraph", "content" => [obj! { "type" => "text", "text" => text }] }] }
}

/// An issue in the status `current` with these comments, whose workflow leads from it to `targets`; their ids are 1, 2
/// and so on.
fn jira(comments: Vec<Object>, targets: Vec<Object>, current: Arc<Mutex<Object>>) -> Fake {
    let to = targets.into_iter().zip(1..);
    let transitions: Value = to.map(|(to, id)| obj! { "id" => id.to_string(), "to" => to }).collect();
    Fake::new(EventProvider::Jira, move |sent: &Sent| {
        let answer = match (&sent.method, sent.path.strip_prefix(ISSUE).unwrap_or(&sent.path)) {
            (&Method::GET, MYSELF) => obj! { "accountId" => "me" },
            (&Method::GET, "/comment?maxResults=100") => obj! { "comments" => comments.clone() },
            (&Method::POST, "/comment") => obj! { "id" => "300" },
            (&Method::PUT, "/comment/404") => return Answer(404, Value::Null),
            (&Method::PUT, "/comment/204") => return Answer(204, Value::Null),
            (&Method::PUT, "/comment/299" | "/comment/300") => obj! {},
            (&Method::GET, "/transitions") => obj! { "transitions" => &transitions },
            (&Method::GET, "?fields=status") => obj! { "fields" => obj! { "status" => &*current.lock().unwrap() } },
            (&Method::POST, "/transitions") => return Answer(204, Value::Null),
            _ => panic!("unexpected {}", sent.line()),
        };
        ok(answer)
    })
}

fn open() -> Arc<Mutex<Object>> {
    Arc::new(Mutex::new(state("To Do", "new")))
}

#[tokio::test]
async fn an_issue_moves_to_the_named_status_or_to_one_of_the_stages_category() {
    let targets = vec![
        state("In Progress", "indeterminate"),
        state("Code Review", "indeterminate"),
        state("Done", "done"),
        state("작업 중", "new"),
    ];
    let jira = jira(vec![], targets, open());
    let named = |name: &str| ProfileFactoryTrackerStates {
        started: Some(name.into()),
        ..ProfileFactoryTrackerStates::default()
    };
    let unnamed = ProfileFactoryTrackerStates::default;
    for (stage, states, id, moved) in [
        (TicketStatusRecordStage::Started, unnamed(), "1", "In Progress"),
        (TicketStatusRecordStage::Review, unnamed(), "2", "Code Review"),
        (TicketStatusRecordStage::Done, unnamed(), "3", "Done"),
        (TicketStatusRecordStage::Started, named("작업 중"), "4", "작업 중"),
        (TicketStatusRecordStage::Started, named("code review"), "2", "Code Review"),
    ] {
        let outcome = jira.write(&status(stage, states)).await.unwrap();
        assert_eq!((outcome.comment_id.as_str(), outcome.transitioned), ("300", true));
        assert_eq!(outcome.state, Nullable::Value(moved.into()));
        let sent = jira.take();
        let last = sent.last().unwrap();
        assert_eq!(
            (last.line(), last.body.to_json()),
            (format!("POST {ISSUE}/transitions"), format!(r#"{{"transition":{{"id":"{id}"}}}}"#))
        );
    }
    // A named status the workflow lacks leaves the comment only.
    let outcome = jira.write(&status(TicketStatusRecordStage::Started, named("Doing"))).await.unwrap();
    assert_eq!(
        (outcome.comment_id.as_str(), outcome.transitioned, outcome.state),
        ("300", false, Nullable::Absent)
    );
}

#[tokio::test]
async fn an_issue_already_in_the_stages_status_is_read_back_instead_of_reported_unmoved() {
    let current = Arc::new(Mutex::new(state("In Review", "indeterminate")));
    let jira = jira(vec![], vec![state("In Progress", "indeterminate"), state("Done", "done")], current.clone());
    let named =
        ProfileFactoryTrackerStates { review: Some("in review".into()), ..ProfileFactoryTrackerStates::default() };
    // The issue is there already, as after a transition of Milo's own whose answer was lost.
    for states in [named.clone(), ProfileFactoryTrackerStates::default()] {
        let outcome = jira.write(&status(TicketStatusRecordStage::Review, states)).await.unwrap();
        assert_eq!((outcome.transitioned, outcome.state), (true, Nullable::Value("In Review".into())));
    }
    *current.lock().unwrap() = state("Blocked", "indeterminate");
    for states in [named, ProfileFactoryTrackerStates::default()] {
        let outcome = jira.write(&status(TicketStatusRecordStage::Review, states)).await.unwrap();
        assert_eq!((outcome.transitioned, outcome.state), (false, Nullable::Absent));
    }
    assert!(!lines(&jira.sent()).contains(&format!("POST {ISSUE}/transitions")));
}

#[tokio::test]
async fn milos_own_comment_is_found_again_by_its_marker_and_updated_as_a_document_of_lines() {
    let comment = |id: &str, author: &str, body: &str| {
        obj! { "id" => id, "author" => obj! { "accountId" => author }, "body" => text(body) }
    };
    let comments =
        vec![comment("298", "other", MARKER), comment("299", "me", "mine"), comment("300", "me", MARKER)];
    let jira = jira(comments, vec![], open());
    let mut write = status(TicketStatusRecordStage::Done, ProfileFactoryTrackerStates::default());
    write.stage = None;
    let outcome = jira.write(&write).await.unwrap();
    assert_eq!((outcome.comment_id.as_str(), outcome.transitioned), ("300", false));
    let sent = jira.take();
    let expected = [
        format!("GET {MYSELF}"),
        format!("GET {ISSUE}/comment?maxResults=100"),
        format!("PUT {ISSUE}/comment/300"),
    ];
    assert_eq!(lines(&sent), expected);
    let paragraph = |content: Value| obj! { "type" => "paragraph", "content" => content };
    let line = |line: &str| paragraph(arr![obj! { "type" => "text", "text" => line }]);
    let content = [line("**Milo 진행 상황**"), paragraph(arr![]), line(MARKER)];
    let document = obj! { "body" => obj! { "type" => "doc", "version" => 1, "content" => content } };
    assert_eq!(sent[2].body.to_json(), document.to_json());
}

#[tokio::test]
async fn the_recorded_comment_is_updated_and_one_that_is_gone_or_of_another_form_is_replaced() {
    let update = |id: &str| format!("PUT {ISSUE}/comment/{id}");
    let find = [format!("GET {MYSELF}"), format!("GET {ISSUE}/comment?maxResults=100")];
    let create = [format!("POST {ISSUE}/comment")];
    for (recorded, written, requests) in [
        ("299", "299", vec![update("299")]),
        ("204", "204", vec![update("204")]),
        // Another comment may have been posted since the one that is gone.
        ("404", "300", [&[update("404")], &find[..], &create].concat()),
        ("c1", "300", [&find[..], &create].concat()),
    ] {
        let jira = jira(vec![], vec![], open());
        let mut write = status(TicketStatusRecordStage::Done, ProfileFactoryTrackerStates::default());
        (write.comment_id, write.stage) = (Some(recorded.into()), None);
        assert_eq!(jira.write(&write).await.unwrap().comment_id, written);
        assert_eq!(lines(&jira.sent()), requests);
    }
}

#[tokio::test]
async fn a_posted_comment_the_answer_does_not_name_is_an_unknown_outcome() {
    for created in [Value::Null, obj! {}.into()] {
        let jira = Fake::new(EventProvider::Jira, move |sent: &Sent| match (&sent.method, sent.path.as_str()) {
            (&Method::GET, MYSELF) => ok(obj! { "accountId" => "me" }),
            (&Method::GET, _) => ok(obj! { "comments" => arr![] }),
            _ => ok(&created),
        });
        let mut write = status(TicketStatusRecordStage::Done, ProfileFactoryTrackerStates::default());
        write.stage = None;
        assert_eq!(code(jira.write(&write).await), Code::OutcomeUnknown);
    }
}

#[tokio::test]
async fn a_transition_is_announced_right_before_it_is_sent_and_kept_back_when_that_fails() {
    let jira = jira(vec![], vec![state("Done", "done")], open());
    let write = status(TicketStatusRecordStage::Done, ProfileFactoryTrackerStates::default());
    let moves = || jira.sent().iter().filter(|sent| sent.line() == format!("POST {ISSUE}/transitions")).count();
    let refused = |_: Ctx, state: String| {
        assert_eq!((state.as_str(), moves()), ("Done", 0));
        std::future::ready(Err(Code::Cancelled.error()))
    };
    assert_eq!(code(jira.write_announced(&write, &refused).await), Code::Cancelled);
    assert_eq!(moves(), 0);
    let announced = |_: Ctx, _: String| std::future::ready(Ok(()));
    assert!(jira.write_announced(&write, &announced).await.unwrap().transitioned);
    assert_eq!(moves(), 1);
}

#[tokio::test]
async fn a_passed_review_moves_an_issue_only_to_the_status_named_for_it() {
    let jira = jira(vec![], vec![state("In Progress", "indeterminate"), state("Ready", "new")], open());
    let unnamed = status(TicketStatusRecordStage::TicketReviewed, ProfileFactoryTrackerStates::default());
    let outcome = jira.write(&unnamed).await.unwrap();
    assert_eq!(
        (outcome.comment_id.as_str(), outcome.transitioned, outcome.state),
        ("300", false, Nullable::Absent)
    );
    assert_eq!(jira.last().line(), format!("POST {ISSUE}/comment"));
    let states = ProfileFactoryTrackerStates {
        ticket_reviewed: Some("ready".into()),
        ..ProfileFactoryTrackerStates::default()
    };
    let outcome = jira.write(&TicketWrite { states, ..unnamed }).await.unwrap();
    assert_eq!(outcome.state, Nullable::Value("Ready".into()));
}

#[tokio::test]
async fn an_id_that_is_no_jira_issue_id_is_not_written() {
    let jira = jira(vec![], vec![], open());
    for id in ["", "ORD-1", "1/../2", "١"] {
        let write = status(TicketStatusRecordStage::Done, ProfileFactoryTrackerStates::default());
        assert_eq!(code(jira.write(&TicketWrite { object_id: id.into(), ..write }).await), Code::InvalidInput);
    }
    assert!(jira.sent().is_empty());
}

#[tokio::test]
async fn write_access_is_whether_the_credential_may_comment_in_the_project() {
    let confirmed = TicketAccess { state: EventConnectionWriteAccessState::Confirmed, reason: None };
    let reason = Some("이슈에 코멘트를 쓸 권한이 없습니다.".to_owned());
    let denied = TicketAccess { state: EventConnectionWriteAccessState::Denied, reason };
    for (permissions, expected) in [
        (obj! { "ADD_COMMENTS" => obj! { "havePermission" => true } }, confirmed),
        (obj! { "ADD_COMMENTS" => obj! { "havePermission" => false } }, denied.clone()),
        (obj! { "TRANSITION_ISSUES" => obj! { "havePermission" => true } }, denied),
    ] {
        let jira = Fake::new(EventProvider::Jira, move |_| ok(obj! { "permissions" => &permissions }));
        assert_eq!(jira.access().await.unwrap(), expected);
        let path = "GET /rest/api/3/mypermissions?projectKey=ORD&permissions=ADD_COMMENTS,TRANSITION_ISSUES";
        assert_eq!(lines(&jira.sent()), [path]);
    }
}
