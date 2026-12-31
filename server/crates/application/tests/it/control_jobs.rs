//! The intent that long work is left to the worker with.

use std::sync::Arc;

use apptest::{Installation, Setup, Trackers, put};
use cstore::ControlAction;
use domain::{Code, code_of};
use futures::future::join_all;
use jsjson::{Object, Value, arr, obj};
use routes::{Deferral, enqueue};
use store::Kind;

/// An installation whose project has the connection `connection` to a tracker that is polled, and the project's id.
async fn installation() -> Option<(Installation, String)> {
    let setup = Setup { events: Some(Arc::new(Trackers::default())), ..Setup::default() };
    let installation = Installation::new(setup).await?;
    let project_id = installation.create_project("Orders", "team/orders").await.text("id");
    let now = installation.time.now();
    let connection = obj! {
        "id" => "connection", "projectId" => &project_id, "revision" => 0, "createdAt" => now, "updatedAt" => now,
        "ownerId" => "admin", "provider" => "github", "origin" => "https://api.github.com",
        "scope" => "team/orders", "credentialId" => "credential", "enabled" => true,
        "allowedKinds" => arr!["created", "updated", "closed", "alarm", "recovered"], "filter" => "",
        "cursor" => Value::Null, "lastPolledAt" => Value::Null, "lastError" => Value::Null,
    };
    installation.put(Kind::EventConnections, connection).await;
    Some((installation, project_id))
}

fn poll() -> Deferral<'static> {
    Deferral::new(ControlAction::EventsPoll, "connection")
}

/// The recorded job, or the code of the refusal.
async fn enqueued(
    installation: &Installation,
    actor_id: &str,
    project_id: &str,
    work: &Deferral<'_>,
) -> Result<Object, Code> {
    let context = &installation.services.context;
    let job = enqueue(&installation.ctx, context, actor_id, project_id, work).await;
    job.map(|job| job.object().clone()).map_err(|error| code_of(&error))
}

#[tokio::test]
async fn work_asked_for_at_the_same_time_is_recorded_once() {
    let Some((installation, project_id)) = installation().await else { return };
    let work = poll();
    let jobs = join_all((0..5).map(|_| enqueued(&installation, "admin", &project_id, &work))).await;
    let recorded = installation.list(Kind::ControlJobs).await;
    let [job] = &recorded[..] else { panic!("{} jobs", recorded.len()) };
    assert!(jobs.iter().all(|asked| asked.as_ref() == Ok(job)), "{jobs:?}");
    let now = installation.time.now();
    let expected = obj! {
        "id" => job.text("id"), "projectId" => &project_id, "revision" => 1, "createdAt" => now, "updatedAt" => now,
        "action" => "events_poll", "targetId" => "connection", "expectedRevision" => Value::Null,
        "exampleIds" => arr![], "actorId" => "admin", "state" => "queued", "result" => Value::Null,
        "error" => Value::Null, "startedAt" => Value::Null, "completedAt" => Value::Null,
    };
    assert_eq!(job.to_json(), expected.to_json());
}

#[tokio::test]
async fn work_on_a_reviewed_target_needs_the_revision_that_was_reviewed() {
    let Some((installation, project_id)) = installation().await else { return };
    let before = installation.everything().await;
    for revision in [None, Some(0.0), Some(-1.0)] {
        let work = Deferral { revision, ..Deferral::new(ControlAction::BaselineAdopt, "baseline") };
        let refused = enqueued(&installation, "admin", &project_id, &work).await;
        assert_eq!(refused, Err(Code::InvalidInput), "{revision:?}");
    }
    assert_eq!(installation.everything().await, before);
}

#[tokio::test]
async fn work_is_refused_on_the_target_of_another_project_and_for_a_viewer() {
    let Some((installation, project_id)) = installation().await else { return };
    let other_id = installation.create_project("Refunds", "team/refunds").await.text("id");
    installation.user("viewer").await;
    let member = put(&format!("/projects/{project_id}/members/viewer")).json(obj! { "role" => "viewer" });
    installation.send(member).await.expect(200, "");
    let before = installation.everything().await;
    assert_eq!(enqueued(&installation, "admin", &other_id, &poll()).await, Err(Code::NotFound));
    assert_eq!(enqueued(&installation, "viewer", &project_id, &poll()).await, Err(Code::Forbidden));
    assert_eq!(installation.everything().await, before);
}
