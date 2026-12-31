//! The routes of the connections to trackers where no recorded request went.

use std::collections::BTreeSet;
use std::sync::Arc;

use apptest::{Call, Installation, Setup, Trackers, post};
use cstore::ControlAction;
use httpapp::Method;
use jsjson::{Object, obj};
use store::Kind;

use crate::assert_queued;

const PROVIDERS: [&str; 4] = ["github", "jira", "linear", "cloudwatch"];

fn connection(provider: &str) -> Object {
    obj! {
        "provider" => provider, "origin" => "https://api.github.com", "scope" => "team/repository",
        "token" => "event-token",
    }
}

/// An installation whose project is connected to every tracker Milo ships.
struct Connected {
    installation: Installation,
    trackers: Arc<Trackers>,
    project_id: String,
    /// The connection to each of [`PROVIDERS`].
    connections: [String; 4],
}

impl Connected {
    async fn new(setup: Setup) -> Option<Connected> {
        let trackers = Arc::new(Trackers::default());
        let installation = Installation::new(Setup { events: Some(trackers.clone()), ..setup }).await?;
        let project_id = installation.create_project("Orders", "team/orders").await.text("id");
        let mut connections = PROVIDERS.map(str::to_owned);
        for connected in &mut connections {
            let call = post(&format!("/projects/{project_id}/event-connections")).json(connection(connected));
            let created = installation.send(call).await.given();
            assert_eq!(created.text("ownerId"), "admin");
            *connected = created.text("id");
        }
        Some(Connected { installation, trackers, project_id, connections })
    }

    fn poll(&self, connection_id: &str) -> Call {
        poll(&self.project_id, connection_id)
    }
}

fn poll(project_id: &str, connection_id: &str) -> Call {
    post(&format!("/projects/{project_id}/event-connections/{connection_id}/poll")).json(Object::new())
}

#[tokio::test]
async fn a_poll_reaches_every_shipped_tracker() {
    let Some(it) = Connected::new(Setup::default()).await else { return };
    for id in &it.connections {
        assert_eq!(it.installation.send(it.poll(id)).await.expect(200, "").body(), r#"{"count":0}"#);
    }
    assert_eq!(it.trackers.asked(), PROVIDERS.map(|provider| format!("poll {provider}")));
}

#[tokio::test]
async fn a_poll_of_every_tracker_is_left_to_the_worker() {
    let Some(it) = Connected::new(Setup { defers_long_work: true, ..Setup::default() }).await else { return };
    let mut targets = BTreeSet::new();
    for id in &it.connections {
        targets
            .insert(assert_queued(&it.installation, it.poll(id), ControlAction::EventsPoll).await.text("targetId"));
    }
    assert_eq!(targets, BTreeSet::from(it.connections));
    assert_eq!(it.trackers.asked(), Vec::<String>::new());
}

#[tokio::test]
async fn a_poll_or_a_write_back_stays_in_the_project_of_its_connection() {
    let Some(it) = Connected::new(Setup::default()).await else { return };
    let [github, ..] = &it.connections;
    let other_id = it.installation.create_project("Refunds", "team/refunds").await.text("id");
    it.installation.user("stranger").await;
    let revision = it.installation.record(Kind::EventConnections, github).await.member("revision").clone();
    let write_back = post(&format!("/projects/{other_id}/event-connections/{github}/write-back"));
    let before = it.installation.everything().await;
    for call in [poll(&other_id, github), write_back.json(obj! { "enabled" => false, "revision" => revision })] {
        it.installation.send(call).await.expect(404, "not_found");
    }
    it.installation.send(it.poll(github).by("stranger")).await.expect(403, "forbidden");
    assert_eq!(it.installation.everything().await, before);
    assert_eq!(it.trackers.asked(), Vec::<String>::new());
}

#[tokio::test]
async fn a_write_back_is_checked_before_the_actor() {
    let Some(it) = Connected::new(Setup::default()).await else { return };
    let [github, ..] = &it.connections;
    let path = format!("/projects/{}/event-connections/{github}/write-back", it.project_id);
    let write_back = |revision: f64| obj! { "enabled" => false, "revision" => revision };
    let before = it.installation.everything().await;
    for call in [
        post(&path).json(write_back(1.0).with("enabled", "false")),
        post(&path).json(write_back(0.0)),
        post(&path).json(obj! { "enabled" => false }),
        post(&path).json(write_back(1.0).with("extra", 1)),
        post(&path),
    ] {
        it.installation.send(call.anonymous()).await.expect(400, "invalid_input");
    }
    it.installation.send(post(&path).json(write_back(1.0)).anonymous()).await.expect(401, "unauthenticated");
    assert_eq!(it.installation.everything().await, before);

    let revision =
        it.installation.record(Kind::EventConnections, github).await.number("revision").expect("a revision");
    let changed = it.installation.send(post(&path).json(write_back(revision))).await.given();
    assert_eq!(changed.number("revision"), Some(revision + 1.0));
    let stale = post(&path).json(write_back(revision).with("enabled", true));
    it.installation.send(stale).await.expect(409, "conflict");
}

/// Milo asks trackers and takes no deliveries: there is no route for one, signed or not, and one that names a foreign
/// origin meets the rule of every other write.
#[tokio::test]
async fn a_delivery_of_a_webhook_is_not_served() {
    let Some(it) = Connected::new(Setup::default()).await else { return };
    let before = it.installation.everything().await;
    for id in &it.connections {
        let delivery = || {
            let body = r#"{"action":"opened","repository":{"full_name":"team/repository"},"issue":{"id":42,"title":"Fix"}}"#;
            let signature = "0".repeat(64);
            Call::to(Method::POST, &format!("/api/hooks/{id}"))
                .text(body)
                .anonymous()
                .header("x-github-event", "issues")
                .header("x-hub-signature-256", format!("sha256={signature}"))
                .header("linear-signature", signature)
        };
        it.installation.send(delivery()).await.expect(404, "");
        let foreign = delivery().header("origin", "https://evil.example");
        it.installation.send(foreign).await.expect(403, "forbidden");
    }
    assert_eq!(it.installation.everything().await, before);
    assert_eq!(it.trackers.asked(), Vec::<String>::new());
}

#[tokio::test]
async fn a_connection_takes_no_secret_of_a_webhook() {
    let setup = Setup { events: Some(Arc::new(Trackers::default())), ..Setup::default() };
    let Some(installation) = Installation::new(setup).await else { return };
    let project_id = installation.create_project("Orders", "team/orders").await.text("id");
    let before = installation.everything().await;
    let input = connection("github").with("webhookSecret", "signed-fixture-secret");
    let call = post(&format!("/projects/{project_id}/event-connections")).json(input);
    installation.send(call).await.expect(400, "invalid_input");
    assert_eq!(installation.everything().await, before);
}
