use std::sync::atomic::{AtomicUsize, Ordering};

use cstore::{
    EventConnectionWriteAccessState, EventProvider, Nullable, ProfileFactoryTrackerStates, TicketStatusRecordStage,
};
use ctx::Ctx;
use domain::Code;
use events::{TicketAccess, TicketWrite};
use http::Method;
use jsjson::{Object, Value, arr, obj};

use crate::fake::{Answer, Fake, Sent, code, lines, ok};

const MARKER: &str = "Milo 상태 코멘트 · 자동 갱신";

fn status(stage: TicketStatusRecordStage) -> TicketWrite {
    TicketWrite {
        object_id: "701".into(),
        url: Some("https://github.com/team/repository/issues/7".into()),
        body: format!("**Milo 진행 상황**\n- 단계: PR 리뷰 중\n\n{MARKER}").into(),
        marker: MARKER.into(),
        stage: Some(stage),
        ..TicketWrite::default()
    }
}

/// A repository whose issue holds these comments, and which takes every write.
fn github(comments: Value) -> Fake {
    Fake::new(EventProvider::Github, move |sent: &Sent| match sent.path.as_str() {
        "/user" => ok(obj! { "id" => 1 }),
        path if sent.method == Method::GET && path.contains("/comments") => ok(&comments),
        _ => ok(obj! { "id" => 5 }),
    })
}

fn comment(id: usize, author: usize, body: &str) -> Object {
    obj! { "id" => id, "user" => obj! { "id" => author }, "body" => body }
}

#[tokio::test]
async fn milos_own_comment_is_found_again_by_its_marker_updated_and_the_stage_shown_as_one_label() {
    let github = github(arr![
        comment(5, 99, &format!("someone else {MARKER}")),
        comment(4, 1, "another comment of the same account"),
        comment(6, 1, &format!("old {MARKER}")),
    ]);
    let write = status(TicketStatusRecordStage::Review);
    let outcome = github.write(&write).await.unwrap();
    // A progress label leaves the issue's own state as it was.
    assert_eq!((outcome.comment_id.as_str(), outcome.transitioned, outcome.state), ("6", true, Nullable::Absent));
    let sent = github.take();
    assert_eq!(
        lines(&sent),
        [
            "GET /user",
            "GET /repos/team/repository/issues/7/comments?per_page=100&page=1",
            "PATCH /repos/team/repository/issues/comments/6",
            "DELETE /repos/team/repository/issues/7/labels/milo%3A%20in%20progress",
            "POST /repos/team/repository/issues/7/labels",
        ]
    );
    assert_eq!(sent[2].body, obj! { "body" => &write.body }.into());
    assert_eq!(sent[4].body.to_json(), r#"{"labels":["milo: in review"]}"#);

    let done = TicketWrite { comment_id: Some("6".into()), ..status(TicketStatusRecordStage::Done) };
    let outcome = github.write(&done).await.unwrap();
    assert_eq!((outcome.transitioned, outcome.state), (true, Nullable::Value("closed".into())));
    let sent = github.take();
    assert_eq!(
        lines(&sent),
        [
            "PATCH /repos/team/repository/issues/comments/6",
            "DELETE /repos/team/repository/issues/7/labels/milo%3A%20in%20progress",
            "DELETE /repos/team/repository/issues/7/labels/milo%3A%20in%20review",
            "PATCH /repos/team/repository/issues/7",
        ]
    );
    assert_eq!(sent[3].body.to_json(), r#"{"state":"closed","state_reason":"completed"}"#);

    let unmarked = TicketWrite { body: "no marker".into(), ..done };
    assert_eq!(code(github.write(&unmarked).await), Code::InvalidInput);
    assert!(github.sent().is_empty());
}

#[tokio::test]
async fn labels_take_the_names_the_factory_definition_gives() {
    let github = github(arr![]);
    let states = ProfileFactoryTrackerStates {
        started: Some("작업 중".into()),
        review: Some("review/now".into()),
        ..ProfileFactoryTrackerStates::default()
    };
    let write = TicketWrite { states, ..status(TicketStatusRecordStage::Started) };
    let outcome = github.write(&write).await.unwrap();
    assert_eq!((outcome.comment_id.as_str(), outcome.transitioned), ("5", true));
    let sent = github.sent();
    assert_eq!(sent[3].line(), "DELETE /repos/team/repository/issues/7/labels/review%2Fnow");
    assert_eq!(sent[4].body.to_json(), r#"{"labels":["작업 중"]}"#);
}

#[tokio::test]
async fn a_comment_that_is_gone_is_posted_again_and_an_id_of_another_form_is_looked_for() {
    let github = Fake::new(EventProvider::Github, |sent| match (&sent.method, sent.path.as_str()) {
        (&Method::PATCH, _) => Answer(404, Value::Null),
        (_, "/user") => ok(obj! { "id" => 1 }),
        (&Method::GET, _) => ok(arr![]),
        _ => ok(obj! { "id" => 8 }),
    });
    let write = |id: &str| TicketWrite {
        comment_id: Some(id.into()),
        stage: None,
        ..status(TicketStatusRecordStage::Done)
    };
    assert_eq!(github.write(&write("6")).await.unwrap().comment_id, "8");
    let path = "/repos/team/repository/issues";
    let gone = format!("PATCH {path}/comments/6");
    // Another comment may have been posted since the one that is gone.
    let searched = [
        "GET /user".into(),
        format!("GET {path}/7/comments?per_page=100&page=1"),
        format!("POST {path}/7/comments"),
    ];
    assert_eq!(lines(&github.take()), [&[gone][..], &searched].concat());

    assert_eq!(github.write(&write("6/../7")).await.unwrap().comment_id, "8");
    assert_eq!(lines(&github.sent()), searched);
}

/// Only a 404 says that the comment is gone.
#[tokio::test]
async fn an_update_answered_with_nothing_posts_no_second_comment() {
    let github = Fake::new(EventProvider::Github, |_| Answer(204, Value::Null));
    let write = TicketWrite { comment_id: Some("6".into()), stage: None, ..status(TicketStatusRecordStage::Done) };
    assert_eq!(github.write(&write).await.unwrap().comment_id, "6");
    assert_eq!(lines(&github.sent()), ["PATCH /repos/team/repository/issues/comments/6"]);
}

#[tokio::test]
async fn a_posted_comment_the_answer_does_not_name_is_an_unknown_outcome() {
    for created in [Value::Null, arr![], Object::new().into()] {
        let github = Fake::new(EventProvider::Github, move |sent| match (&sent.method, sent.path.as_str()) {
            (_, "/user") => ok(obj! { "id" => 1 }),
            (&Method::GET, _) => ok(arr![]),
            _ => ok(&created),
        });
        let write = TicketWrite { stage: None, ..status(TicketStatusRecordStage::Done) };
        assert_eq!(code(github.write(&write).await), Code::OutcomeUnknown);
    }
}

#[tokio::test]
async fn a_ticket_without_an_issue_number_is_not_written() {
    let github = github(arr![]);
    for url in [None, Some("https://github.com/team/repository/pull/7"), Some("https://github.com/x/issues/7a")] {
        let write = TicketWrite { url: url.map(str::to_owned), ..status(TicketStatusRecordStage::Done) };
        assert_eq!(code(github.write(&write).await), Code::NotReady, "{url:?}");
    }
    assert!(github.sent().is_empty());
}

#[tokio::test]
async fn closing_is_announced_right_before_it_is_sent_and_kept_back_when_that_fails() {
    let github = github(arr![]);
    let write = status(TicketStatusRecordStage::Done);
    let write = TicketWrite { comment_id: Some("6".into()), ..write };
    let closes = |sent: &[Sent]| sent.iter().filter(|sent| sent.line().ends_with("/issues/7")).count();

    let seen = AtomicUsize::new(0);
    let announced = |_: Ctx, state: String| {
        assert_eq!((state.as_str(), closes(&github.sent())), ("closed", 0));
        seen.fetch_add(1, Ordering::SeqCst);
        std::future::ready(Ok(()))
    };
    github.write_announced(&write, &announced).await.unwrap();
    assert_eq!((seen.load(Ordering::SeqCst), closes(&github.take())), (1, 1));

    let refused = |_: Ctx, _: String| std::future::ready(Err(Code::Cancelled.error()));
    let outcome = github.write_announced(&write, &refused).await;
    assert_eq!((code(outcome), closes(&github.sent())), (Code::Cancelled, 0));
}

#[tokio::test]
async fn write_access_is_what_the_repositorys_permissions_say() {
    let access = |state, reason: Option<&str>| TicketAccess { state, reason: reason.map(str::to_owned) };
    let denied = access(EventConnectionWriteAccessState::Denied, Some("이슈에 쓸 권한이 없습니다."));
    let unknown = access(EventConnectionWriteAccessState::Unknown, Some("저장소 권한을 확인할 수 없습니다."));
    for (repository, expected) in [
        (
            obj! { "permissions" => obj! { "pull" => true, "triage" => true } },
            access(EventConnectionWriteAccessState::Confirmed, None),
        ),
        (obj! { "permissions" => obj! { "pull" => true, "push" => false } }, denied),
        (obj! { "id" => 1 }, unknown),
    ] {
        let github = Fake::new(EventProvider::Github, move |_| ok(&repository));
        assert_eq!(github.access().await.unwrap(), expected);
        assert_eq!(lines(&github.sent()), ["GET /repos/team/repository"]);
    }
}
