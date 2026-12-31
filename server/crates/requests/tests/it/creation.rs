//! Requests entered directly and the daily factory canary.

use cstore::{Role, WorkRequest, WorkRequestCanaryOutcome, WorkRequestState};
use jsjson::obj;
use requests::CanaryInput;
use store::PAGE_SIZE;

use crate::support::{ACTOR, Harness, SOURCE_SECRET, failure, recorded_case};

async fn harness() -> Option<Harness> {
    Harness::before(recorded_case("create: secret text")).await
}

#[tokio::test]
async fn a_viewer_neither_enters_a_request_nor_is_assigned_one() {
    let Some(harness) = harness().await else { return };
    let project_id = harness.project_id().await;
    harness.member("viewer", Role::Viewer).await;
    harness.member("contributor", Role::Contributor).await;
    let before = harness.list::<WorkRequest>().await.len();
    let create = async |actor_id: &str, assignee_id: &str| {
        let input = obj! { "title" => "Fix it", "body" => "Fix the spelling.", "assigneeId" => assignee_id }.into();
        let created = harness.requests.create(&harness.ctx, actor_id, &project_id, &input, None).await;
        created.map(|request| request.value.assignee_id).map_err(|error| failure(&error))
    };
    assert_eq!(create("viewer", "contributor").await, Err("forbidden".to_owned()));
    assert_eq!(create("contributor", "viewer").await, Err("forbidden".to_owned()));
    assert_eq!(harness.list::<WorkRequest>().await.len(), before);
    assert_eq!(create("contributor", "contributor").await, Ok(Some("contributor".to_owned())));
    // Without a key every call records a request of its own.
    create("contributor", "contributor").await.expect("another request");
    assert_eq!(harness.list::<WorkRequest>().await.len(), before + 2);
}

fn canary(day: &str) -> CanaryInput {
    let body = format!("Change the canary file, never {SOURCE_SECRET}.");
    CanaryInput { day: day.to_owned(), title: "Canary".to_owned(), body, deadline: 5.0 }
}

#[tokio::test]
async fn a_day_has_one_canary_request() {
    let Some(harness) = harness().await else { return };
    let project_id = harness.project_id().await;
    harness.member("other-admin", Role::Admin).await;
    let create = async |actor_id: &str, day: &str| {
        let created = harness.requests.create_canary(&harness.ctx, actor_id, &project_id, &canary(day)).await;
        created.expect("a canary request")
    };
    let (first, is_new) = create(ACTOR, "2026-01-02").await;
    assert!(is_new);
    assert_eq!(first.value.state, WorkRequestState::Received);
    assert_eq!(first.value.initiator_id, ACTOR);
    assert!(!first.value.body.contains(SOURCE_SECRET), "{}", first.value.body);
    let run = first.value.canary.clone().expect("the canary");
    assert_eq!(
        (run.day.as_str(), run.deadline, run.outcome),
        ("2026-01-02", 5.0, WorkRequestCanaryOutcome::Running)
    );

    let (again, is_new) = create("other-admin", "2026-01-02").await;
    assert!(!is_new);
    assert_eq!(again.value.id, first.value.id);
    let entries = harness.store.history(&harness.ctx, &project_id, 0, PAGE_SIZE).await.expect("the audit entries");
    let created = entries.iter().filter(|entry| entry.action == "canary.created");
    let actors: Vec<&str> = created.map(|entry| entry.actor_id.as_str()).collect();
    assert_eq!(actors, [ACTOR], "the second call created nothing");
    let (next_day, is_new) = create(ACTOR, "2026-01-03").await;
    assert!(is_new);
    assert_ne!(next_day.value.id, first.value.id);
}

#[tokio::test]
async fn only_an_administrator_creates_a_canary() {
    let Some(harness) = harness().await else { return };
    let project_id = harness.project_id().await;
    harness.member("contributor", Role::Contributor).await;
    let before = harness.list::<WorkRequest>().await.len();
    let created =
        harness.requests.create_canary(&harness.ctx, "contributor", &project_id, &canary("2026-01-02")).await;
    assert_eq!(failure(&created.expect_err("a refusal")), "forbidden");
    assert_eq!(harness.list::<WorkRequest>().await.len(), before);
}
