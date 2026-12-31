use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use cstore::{
    EventConnectionWriteAccessState, EventProvider, Nullable, ProfileFactoryTrackerStates, TicketStatusRecordStage,
};
use ctx::Ctx;
use domain::Code;
use events::{TicketAccess, TicketWrite};
use jsjson::{Object, Value, arr, obj};

use crate::fake::{Answer, Fake, Sent, code, data, ok, operations};

const MARKER: &str = "Milo 상태 코멘트 · 자동 갱신";

fn status(stage: TicketStatusRecordStage) -> TicketWrite {
    TicketWrite {
        object_id: "issue".into(),
        body: format!("**Milo 진행 상황**\n- 단계: PR 리뷰 중\n\n{MARKER}").into(),
        marker: MARKER.into(),
        stage: Some(stage),
        ..TicketWrite::default()
    }
}

fn state(id: &str, name: &str, kind: &str, position: impl Into<Value>) -> Object {
    obj! { "id" => id, "name" => name, "type" => kind, "position" => position }
}

fn comment(id: &str, author: &str, body: &str) -> Object {
    obj! { "id" => id, "body" => body, "user" => obj! { "id" => author } }
}

/// An issue of a team with these states, which has these comments.
fn answers(states: &[Object], comments: &[Object], sent: &Sent) -> Answer {
    match sent.operation().as_str() {
        "MiloIssue" => {
            let team = obj! { "states" => obj! { "nodes" => states } };
            data("issue", obj! { "id" => "issue", "team" => team, "comments" => obj! { "nodes" => comments } })
        }
        "MiloViewer" => data("viewer", obj! { "id" => "me" }),
        "MiloTeam" => data("teams", obj! { "nodes" => [obj! { "id" => "team" }] }),
        "MiloCommentCreate" => {
            data("commentCreate", obj! { "success" => true, "comment" => obj! { "id" => "c1" } })
        }
        "MiloCommentUpdate" => {
            // A comment that is gone answers an error, or no success.
            match sent.variable("id").as_js().unwrap().to_str() {
                Some("gone") => ok(obj! { "errors" => [obj! { "message" => "raw provider text" }] }),
                id => data("commentUpdate", obj! { "success" => id != Some("unconfirmed") }),
            }
        }
        "MiloIssueState" => data("issueUpdate", obj! { "success" => true }),
        operation => panic!("unexpected {operation}"),
    }
}

fn linear(states: Vec<Object>, comments: Vec<Object>) -> Fake {
    Fake::new(EventProvider::Linear, move |sent| answers(&states, &comments, sent))
}

fn team() -> Vec<Object> {
    vec![
        state("s-done", "Done", "completed", 3),
        state("s-progress", "In Progress", "started", 1),
        state("s-review", "In Review", "started", 2),
        state("s-ready", "Ready", "unstarted", 0),
    ]
}

/// The operations so far that are not queries.
fn mutations(sent: &[Sent]) -> Vec<String> {
    operations(&sent.iter().filter(|sent| sent.query().starts_with("mutation ")).cloned().collect::<Vec<_>>())
}

#[tokio::test]
async fn an_issue_moves_to_the_state_of_its_stage() {
    let linear = linear(team(), vec![]);
    let started = linear.write(&status(TicketStatusRecordStage::Started)).await.unwrap();
    assert_eq!((started.comment_id.as_str(), started.transitioned), ("c1", true));
    assert_eq!(started.state, Nullable::Value("In Progress".into()));
    assert_eq!(linear.last().variables(), r#"{"id":"issue","state":"s-progress"}"#);
    for (stage, state) in [(TicketStatusRecordStage::Review, "s-review"), (TicketStatusRecordStage::Done, "s-done")]
    {
        let write = TicketWrite { comment_id: Some("c1".into()), ..status(stage) };
        assert_eq!(linear.write(&write).await.unwrap().comment_id, "c1");
        assert_eq!(linear.last().variables(), format!(r#"{{"id":"issue","state":"{state}"}}"#));
    }
}

#[tokio::test]
async fn a_state_the_definition_names_is_found_whatever_its_case_and_one_the_team_lacks_moves_nothing() {
    let linear = linear(team(), vec![]);
    let named = |name: &str| TicketWrite {
        states: ProfileFactoryTrackerStates { done: Some(name.into()), ..ProfileFactoryTrackerStates::default() },
        ..status(TicketStatusRecordStage::Done)
    };
    let outcome = linear.write(&named("in REVIEW")).await.unwrap();
    assert_eq!((outcome.transitioned, outcome.state), (true, Nullable::Value("In Review".into())));
    linear.take();
    let outcome = linear.write(&named("Shipped")).await.unwrap();
    assert_eq!((outcome.comment_id.as_str(), outcome.transitioned, outcome.state), ("c1", false, Nullable::Absent));
    assert_eq!(mutations(&linear.sent()), ["MiloCommentCreate"]);
}

#[tokio::test]
async fn states_are_taken_in_the_teams_order_and_one_without_a_position_stays_where_it_is() {
    let started = |id: &str, position: Value| state(id, id, "started", position);
    for (states, first) in [
        (vec![started("a", 2.into()), started("b", 1.into())], "b"),
        (vec![started("a", 1.into()), started("b", 1.into())], "a"),
        (vec![started("a", "x".into()), started("b", 1.into())], "a"),
        (vec![started("a", 1.into()), started("b", Value::Null)], "b"),
    ] {
        let linear = linear(states, vec![]);
        linear.write(&status(TicketStatusRecordStage::Started)).await.unwrap();
        assert_eq!(*linear.last().variable("state"), first.into());
    }
}

#[tokio::test]
async fn milos_own_comment_is_found_again_by_its_marker_and_one_that_is_gone_is_posted_again() {
    let own =
        [comment("theirs", "other", MARKER), comment("mine", "me", "no marker"), comment("own", "me", MARKER)];
    for (recorded, comments, updated, written) in [
        (None, own.to_vec(), vec!["own"], "own"),
        (None, own[..2].to_vec(), vec![], "c1"),
        (Some("gone"), own.to_vec(), vec!["gone", "own"], "own"),
        (Some("gone"), own[..2].to_vec(), vec!["gone"], "c1"),
        (Some("unconfirmed"), own.to_vec(), vec!["unconfirmed", "own"], "own"),
        (Some("recorded"), own.to_vec(), vec!["recorded"], "recorded"),
    ] {
        let linear = linear(team(), comments);
        let comment_id = recorded.map(str::to_owned);
        let write = TicketWrite { comment_id, stage: None, ..status(TicketStatusRecordStage::Done) };
        let outcome = linear.write(&write).await.unwrap();
        assert_eq!((outcome.comment_id.as_str(), outcome.transitioned), (written, false), "{recorded:?}");
        let sent = linear.sent();
        let updates = sent.iter().filter(|sent| sent.operation() == "MiloCommentUpdate");
        let ids: Vec<Value> = updates.map(|sent| sent.variable("id").clone()).collect();
        assert_eq!(ids, updated.into_iter().map(Value::from).collect::<Vec<_>>());
        let last = sent.last().unwrap();
        assert_eq!(*last.variable("body"), write.body.into());
    }
}

#[tokio::test]
async fn a_move_is_announced_right_before_it_is_sent_and_kept_back_when_that_fails() {
    let linear = linear(team(), vec![]);
    let write = status(TicketStatusRecordStage::Done);
    let is_moved = || mutations(&linear.sent()).contains(&"MiloIssueState".to_owned());
    let refused = |_: Ctx, state: String| {
        assert_eq!((state.as_str(), is_moved()), ("Done", false));
        std::future::ready(Err(Code::Cancelled.error()))
    };
    assert_eq!(code(linear.write_announced(&write, &refused).await), Code::Cancelled);
    assert!(!is_moved());
    let announced = |_: Ctx, _: String| std::future::ready(Ok(()));
    assert!(linear.write_announced(&write, &announced).await.unwrap().transitioned);
    assert!(is_moved());
}

#[tokio::test]
async fn a_passed_review_moves_an_issue_only_to_the_state_named_for_it() {
    let linear = linear(team(), vec![]);
    let unnamed = status(TicketStatusRecordStage::TicketReviewed);
    let outcome = linear.write(&unnamed).await.unwrap();
    assert_eq!((outcome.comment_id.as_str(), outcome.transitioned, outcome.state), ("c1", false, Nullable::Absent));
    assert_eq!(mutations(&linear.take()), ["MiloCommentCreate"]);
    let states = ProfileFactoryTrackerStates {
        ticket_reviewed: Some("Ready".into()),
        ..ProfileFactoryTrackerStates::default()
    };
    let outcome = linear.write(&TicketWrite { states, ..unnamed }).await.unwrap();
    assert_eq!((outcome.transitioned, outcome.state), (true, Nullable::Value("Ready".into())));
    assert_eq!(linear.last().variables(), r#"{"id":"issue","state":"s-ready"}"#);
}

/// A refused update of Milo's comment is not taken for a deleted comment, so no second comment is created.
#[tokio::test]
async fn a_write_linear_refuses_the_credential_is_denied_and_creates_no_comment() {
    for (status_code, member, kind) in [
        (200, "type", "forbidden"),
        (200, "type", "authentication error"),
        (200, "code", "FORBIDDEN"),
        (400, "type", "forbidden"),
        (400, "type", "authentication error"),
        (400, "code", "AUTHENTICATION_ERROR"),
    ] {
        let refused = Arc::new(Mutex::new(HashSet::new()));
        let refuses = refused.clone();
        let linear = Fake::new(EventProvider::Linear, move |sent| {
            if refuses.lock().unwrap().contains(sent.operation().as_str()) {
                let error = obj! { "message" => "raw provider text", "extensions" => obj! { member => kind } };
                return Answer(status_code, obj! { "errors" => [error] }.into());
            }
            answers(&team(), &[], sent)
        });
        let write = status(TicketStatusRecordStage::Started);
        refused.lock().unwrap().insert("MiloCommentUpdate");
        let known = TicketWrite { comment_id: Some("c1".into()), ..write.clone() };
        assert_eq!(code(linear.write(&known).await), Code::ProviderDenied);
        assert_eq!(operations(&linear.take()), ["MiloIssue", "MiloCommentUpdate"]);

        refused.lock().unwrap().insert("MiloCommentCreate");
        assert_eq!(code(linear.write(&write).await), Code::ProviderDenied);
        *refused.lock().unwrap() = HashSet::from(["MiloIssueState"]);
        assert_eq!(code(linear.write(&write).await), Code::ProviderDenied);
    }
}

#[tokio::test]
async fn another_400_to_a_write_leaves_its_outcome_unknown_and_an_error_answer_refuses_it() {
    for (status_code, expected) in [(400, Code::OutcomeUnknown), (200, Code::Conflict)] {
        let linear = Fake::new(EventProvider::Linear, move |sent| {
            if sent.operation() == "MiloCommentCreate" {
                let error = obj! { "message" => "raw", "extensions" => obj! { "type" => "invalid input" } };
                return Answer(status_code, obj! { "errors" => [error] }.into());
            }
            answers(&[], &[], sent)
        });
        assert_eq!(code(linear.write(&status(TicketStatusRecordStage::Done)).await), expected);
    }
}

/// The record still names the comment that is gone, so only the marker leads to the one whose answer was lost.
#[tokio::test]
async fn a_comment_posted_for_one_that_is_gone_is_found_again_after_its_answer_was_lost() {
    let comments = Mutex::new(vec![]);
    let linear = Fake::new(EventProvider::Linear, move |sent| {
        let mut comments = comments.lock().unwrap();
        if sent.operation() == "MiloCommentCreate" {
            comments.push(comment("posted", "me", MARKER));
            return Answer(502, Value::Null);
        }
        answers(&team(), &comments, sent)
    });
    let write = TicketWrite { comment_id: Some("gone".into()), ..status(TicketStatusRecordStage::Started) };
    assert_eq!(code(linear.write(&write).await), Code::OutcomeUnknown);
    linear.take();
    assert_eq!(linear.write(&write).await.unwrap().comment_id, "posted");
    assert_eq!(mutations(&linear.sent()), ["MiloCommentUpdate", "MiloCommentUpdate", "MiloIssueState"]);
}

#[tokio::test]
async fn a_comment_that_is_still_there_gets_no_second_one_when_its_update_is_refused() {
    for recorded in ["gone", "unconfirmed"] {
        let linear = linear(team(), vec![comment(recorded, "me", MARKER)]);
        let write = TicketWrite { comment_id: Some(recorded.into()), ..status(TicketStatusRecordStage::Started) };
        assert_eq!(code(linear.write(&write).await), Code::Conflict, "{recorded}");
        assert_eq!(mutations(&linear.sent()), ["MiloCommentUpdate"], "{recorded}");
    }
}

/// The write may have been done, so it is neither refused nor sent in another way.
#[tokio::test]
async fn a_write_linear_answers_in_no_known_form_is_an_unknown_outcome() {
    for (operation, member) in [
        ("MiloCommentUpdate", "commentUpdate"),
        ("MiloCommentCreate", "commentCreate"),
        ("MiloIssueState", "issueUpdate"),
    ] {
        let answered = |value: Value| Value::from(obj! { "data" => obj! { member => value } });
        for answer in [
            Value::Null,
            arr![],
            obj! { "data" => arr![] }.into(),
            answered(Value::Null),
            answered(arr![]),
            answered(obj! { "success" => "true" }.into()),
        ] {
            let known = (operation == "MiloCommentUpdate").then(|| "c1".to_owned());
            let write = TicketWrite { comment_id: known, ..status(TicketStatusRecordStage::Done) };
            let text = answer.to_json();
            let linear = Fake::new(EventProvider::Linear, move |sent| match sent.operation() == operation {
                true => ok(&answer),
                false => answers(&team(), &[], sent),
            });
            assert_eq!(code(linear.write(&write).await), Code::OutcomeUnknown, "{operation} {text}");
            assert_eq!(linear.last().operation(), operation, "{text}");
        }
    }
}

/// Linear confirms a mutation by its `success`; the error answer refuses it as well.
#[tokio::test]
async fn a_move_linear_does_not_confirm_is_no_transition() {
    for (moved, expected) in [(obj! { "success" => false }, Code::Conflict), (Object::new(), Code::OutcomeUnknown)]
    {
        let linear = Fake::new(EventProvider::Linear, move |sent| match sent.operation().as_str() {
            "MiloIssueState" => data("issueUpdate", moved.clone()),
            _ => answers(&team(), &[], sent),
        });
        assert_eq!(code(linear.write(&status(TicketStatusRecordStage::Done)).await), expected);
        assert_eq!(mutations(&linear.sent()), ["MiloCommentCreate", "MiloIssueState"]);
    }
}

#[tokio::test]
async fn a_comment_linear_refused_is_a_conflict_and_one_it_does_not_name_an_unknown_outcome() {
    for (created, expected) in [
        (obj! { "success" => false, "comment" => Value::Null }, Code::Conflict),
        (obj! { "success" => true, "comment" => Object::new() }, Code::OutcomeUnknown),
        (Object::new(), Code::OutcomeUnknown),
    ] {
        let linear = Fake::new(EventProvider::Linear, move |sent| match sent.operation().as_str() {
            "MiloCommentCreate" => data("commentCreate", created.clone()),
            _ => answers(&team(), &[], sent),
        });
        assert_eq!(code(linear.write(&status(TicketStatusRecordStage::Done)).await), expected);
        assert_eq!(mutations(&linear.sent()), ["MiloCommentCreate"]);
    }
}

/// Linear says in an answer's errors that an object is gone, never by the status.
#[tokio::test]
async fn an_update_answered_with_an_error_status_leaves_the_comment_and_posts_no_second_one() {
    for refused in [409, 412, 422, 500] {
        let linear = Fake::new(EventProvider::Linear, move |sent| match sent.operation().as_str() {
            "MiloCommentUpdate" => Answer(refused, Object::new().into()),
            _ => answers(&team(), &[], sent),
        });
        let known = TicketWrite { comment_id: Some("c1".into()), ..status(TicketStatusRecordStage::Started) };
        assert_eq!(code(linear.write(&known).await), Code::OutcomeUnknown, "{refused}");
        assert_eq!(mutations(&linear.sent()), ["MiloCommentUpdate"], "{refused}");
    }
}

#[tokio::test]
async fn write_access_is_whether_the_credential_sees_the_team() {
    let access = linear(team(), vec![]).access().await.unwrap();
    assert_eq!(access, TicketAccess { state: EventConnectionWriteAccessState::Confirmed, reason: None });
    let hidden = Fake::new(EventProvider::Linear, |_| data("teams", obj! { "nodes" => arr![] }));
    let access = hidden.access().await.unwrap();
    let reason = Some("팀에 접근할 수 없습니다.".to_owned());
    assert_eq!(access, TicketAccess { state: EventConnectionWriteAccessState::Denied, reason });
    assert_eq!(hidden.last().variables(), r#"{"team":"ABC"}"#);
}

#[tokio::test]
async fn a_read_linear_refuses_the_credential_is_denied() {
    let revoked = Fake::new(EventProvider::Linear, |_| {
        let error = obj! { "message" => "raw", "extensions" => obj! { "type" => "authentication error" } };
        Answer(400, obj! { "errors" => [error] }.into())
    });
    let access = revoked.access().await.unwrap();
    assert_eq!(access.state, EventConnectionWriteAccessState::Denied);
    assert!(access.reason.is_some());
    assert_eq!(code(revoked.poll().await), Code::ProviderDenied);
}
