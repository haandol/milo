use http::Method;
use jsjson::{Object, Value, obj};
use tokio::runtime::Builder;

use crate::fixture::ADMIN_TOKEN;
use crate::repository::{BASE, GUIDE_PATH};
use crate::testing::{DEFINITION, World, of};
use crate::tree::{items, text};

/// The first of the state's items of a kind.
fn first<'a>(state: &'a Object, kind: &str) -> &'a Value {
    items(state.member(kind)).first().unwrap_or(&Value::Undefined)
}

fn remote<'a>(pull: &'a Value, member: &str) -> &'a Value {
    pull.member("remote").member(member)
}

#[tokio::test]
async fn a_control_runs_for_the_operator_only() {
    let Some(world) = World::new().await else { return };
    let user = r#"{"id":"someone"}"#;
    for (method, path, token, body, refusal) in [
        (Method::GET, "/__fixture/add-user", Some(ADMIN_TOKEN), "", (404, "no such fixture control")),
        (Method::POST, "/__fixture/add-users", Some(ADMIN_TOKEN), user, (404, "no such fixture control")),
        (Method::POST, "/__fixture/", Some(ADMIN_TOKEN), user, (404, "no such fixture control")),
        (Method::POST, "/__fixture/add-user", None, user, (403, "fixture only")),
        (Method::POST, "/__fixture/add-user", Some(""), user, (403, "fixture only")),
        (Method::POST, "/__fixture/add-user", Some("test-admin-token2"), user, (403, "fixture only")),
        (Method::POST, "/__fixture/add-user", Some("test-contributor-token"), user, (403, "fixture only")),
        (Method::POST, "/__fixture/add-user", None, "{", (403, "fixture only")),
        (Method::POST, "/__fixture/add-user", Some(ADMIN_TOKEN), "{", (400, "a JSON object is required")),
        (Method::POST, "/__fixture/add-user", Some(ADMIN_TOKEN), "[1]", (400, "a JSON object is required")),
        (Method::POST, "/__fixture/add-user", Some(ADMIN_TOKEN), "null", (400, "a JSON object is required")),
        (Method::POST, "/__fixture/add-user", Some(ADMIN_TOKEN), "", (400, "id is required")),
    ] {
        let (status, answer) = world.send(method.clone(), path, token, body).await;
        assert_eq!((status, &*answer.text("error")), refusal, "{method} {path} {token:?} {body}");
    }
    let users = world.control("records", obj! { "kind" => "users" }).await;
    assert_eq!(items(users.member("records")).len(), 4, "a refused control changes nothing");
    // The API is where its clients expect it.
    let (status, answer) = world.send(Method::GET, "/health", None, "").await;
    assert_eq!((status, answer.bool("ready")), (200, Some(true)));
}

#[tokio::test]
async fn a_control_says_what_it_lacks() {
    let Some(world) = World::new().await else { return };
    for (name, body, refusal) in [
        ("verification", r#"{"mode":"passed"}"#, (400, "mode is lint-excluded or other-digest")),
        ("base-files", "{}", (400, "files are required")),
        ("base-files", r#"{"files":{"a":1}}"#, (400, "files are required")),
        ("merge-pull", "{}", (400, "projectId is required")),
        ("merge-pull", r#"{"projectId":"none"}"#, (409, "not_found")),
        ("records", "{}", (400, "kind is required")),
        ("records", r#"{"kind":"people"}"#, (400, "no record is of this kind")),
        ("history", r#"{"projectId":7}"#, (400, "projectId is required")),
        ("add-user", r#"{"id":""}"#, (400, "id is required")),
        ("can-merge", r#"{"value":"no"}"#, (400, "value is required")),
    ] {
        let (status, answer) =
            world.send(Method::POST, &format!("/__fixture/{name}"), Some(ADMIN_TOKEN), body).await;
        assert_eq!((status, &*answer.text("error")), refusal, "{name} {body}");
    }
    let project = world.connect("team/order").await;
    let input = obj! { "projectId" => project.trim_start_matches("/api/projects/") };
    let merge = world.send(Method::POST, "/__fixture/merge-pull", Some(ADMIN_TOKEN), input.to_json()).await;
    assert_eq!((merge.0, &*merge.1.text("error")), (404, "no pull request"));
}

#[tokio::test]
async fn controls_arrange_and_read_what_milo_holds() {
    let Some(world) = World::new().await else { return };
    let added = world.control("add-user", obj! { "id" => "someone" }).await;
    let user = added.object("user").unwrap();
    assert_eq!((user.text("id"), user.bool("operator")), ("someone".to_owned(), Some(false)));
    let session = world.send(Method::GET, "/api/session", Some("test-someone-token"), "").await;
    assert_eq!(session.0, 200);

    let record = world.control("records", obj! { "kind" => "users", "id" => "someone" }).await;
    assert_eq!(record.object("record"), Some(user));
    let missing = world.control("records", obj! { "kind" => "users", "id" => "nobody" }).await;
    assert!(missing.member("record").is_null());

    let before = world.fixture.time.clock()();
    world.control("advance", obj! { "ms" => 3_600_000 }).await;
    assert!(world.fixture.time.clock()() >= before + 3_600_000);

    let read = world.control("source-state", Object::new()).await;
    assert_eq!((read.number("publishCount"), read.number("mergeCount")), (Some(0.0), Some(0.0)));
    assert!(read.member("lastPublish").member("changes").is_null());
    let defaults = world.control("defaults", Object::new()).await;
    assert!(defaults.text("factoryLoopDefinition").starts_with("---\n"));

    world.control("can-merge", obj! { "value" => false }).await;
    let project = world.connect("team/order").await;
    let state = world.state(&project).await;
    let capabilities = state.member("project").member("connection").member("capabilities");
    assert_eq!(capabilities.member("merge"), &false.into());
}

/// The verification of a drafted definition is what a test asked for, and one of another definition counts for nothing.
#[tokio::test]
async fn a_test_chooses_how_a_drafted_definition_is_verified() {
    let Some(world) = World::new().await else { return };
    let agents = "Run node --test and npm run lint.\n";
    world.control("base-files", obj! { "files" => obj! { "AGENTS.md" => agents } }).await;
    let checks = |state: &Object| -> Vec<(String, String)> {
        let checks = first(state, "baselines").member("factoryVerification").member("checks");
        items(checks).iter().map(|check| (text(check.member("name")), text(check.member("status")))).collect()
    };
    let named = |checks: &[(&str, &str)]| -> Vec<(String, String)> {
        checks.iter().map(|(name, status)| ((*name).to_owned(), (*status).to_owned())).collect()
    };
    for (repository, mode, expected) in [
        ("team/passed", "", named(&[("test", "passed"), ("lint", "passed")])),
        ("team/excluded", "lint-excluded", named(&[("test", "passed"), ("lint", "excluded")])),
        ("team/other", "other-digest", named(&[])),
    ] {
        world.control("verification", obj! { "mode" => mode }).await;
        let project = world.connect(repository).await;
        world.put(&format!("{project}/factory-draft"), obj! { "revision" => 0, "text" => DEFINITION }).await;
        world.post(&format!("{project}/runs"), obj! { "kind" => "baseline" }).await;
        let is_ended =
            |state: &Object| !matches!(&*text(first(state, "runs").member("status")), "queued" | "running");
        let state = world.until(&project, "the baseline ended", is_ended).await;
        assert_eq!(checks(&state), expected, "{repository}: {}", first(&state, "baselines").to_json());
    }
}

/// A thread of a test has no stack for an unoptimized publication, which a program's threads have.
#[test]
fn requests_go_from_their_analysis_to_a_merge() {
    let runtime = Builder::new_multi_thread().thread_stack_size(8 << 20).enable_all().build().unwrap();
    runtime.block_on(async { tokio::spawn(deliver_two_requests()).await.unwrap() });
}

/// The whole way of two requests: every kind of work gets an answer its contract and its rules accept, a person's merge
/// at the provider is taken over, and the next change is made on what was merged.
async fn deliver_two_requests() {
    let Some(world) = World::new().await else { return };
    let files = obj! { "AGENTS.md" => "Run node --test and npm run lint.\n", "MILO.md" => DEFINITION };
    world.control("base-files", obj! { "files" => files }).await;
    let project = world.connect("Team/Order").await;
    let id = project.trim_start_matches("/api/projects/");

    let drafted = |state: &Object| items(state.member("profiles")).len() == 2;
    let state = world.until(&project, "the repository's definition is a candidate", drafted).await;
    let candidate = items(state.member("profiles")).iter().find(|profile| !profile.member("source").is_nullish());
    let revision = state.member("project").member("revision");
    let activation = obj! { "revision" => revision };
    world.post(&of(&project, "profiles", candidate.unwrap(), "activate"), activation).await;
    world.post(&format!("{project}/runs"), obj! { "kind" => "baseline" }).await;
    let is_candidate = |state: &Object| text(first(state, "baselines").member("status")) == "candidate";
    let state = world.until(&project, "the baseline is a candidate", is_candidate).await;
    let baseline = first(&state, "baselines");
    let adoption = obj! { "revision" => baseline.member("revision") };
    world.post(&of(&project, "baselines", baseline, "adopt"), adoption).await;
    let revision = world.state(&project).await.member("project").member("revision").clone();
    world.post(&format!("{project}/review-mode"), obj! { "mode" => "display", "revision" => revision }).await;

    let mut heads: Vec<String> = Vec::new();
    for number in 1..=2 {
        let request = obj! { "title" => format!("Change {number}"), "body" => "The guide should name the status." };
        let request = world.post(&format!("{project}/requests"), request).await;
        // Milo prepares the baseline of what was merged before it analyzes the next request.
        let is_prepared = |state: &Object| {
            let mut baselines = items(state.member("baselines")).iter();
            baselines.any(|baseline| text(baseline.member("adoptedSha")) == *heads.last().unwrap_or(&BASE))
        };
        world.until(&project, "the baseline is current", is_prepared).await;
        world
            .post(&format!("{project}/runs"), obj! { "kind" => "analysis", "requestId" => request.member("id") })
            .await;
        let proposed = |state: &Object| {
            let mut decisions = items(state.member("decisions")).iter();
            decisions.find(|decision| text(decision.member("status")) == "proposed").cloned()
        };
        let state = world.until(&project, "a decision is asked for", |state| proposed(state).is_some()).await;
        let decision = proposed(&state).unwrap();
        let approval = obj! { "revision" => decision.member("revision"), "action" => "approve" };
        world.post(&of(&project, "decisions", &decision, "review"), approval).await;

        let judged = |state: &Object| {
            let mut pulls = items(state.member("pulls")).iter();
            let is_new = |pull: &&Value| text(remote(pull, "remoteId")) == number.to_string();
            pulls.find(is_new).filter(|pull| !pull.member("tierJudgment").is_nullish()).cloned()
        };
        let state = world.until(&project, "the change is reviewed", |state| judged(state).is_some()).await;
        let pull = judged(&state).unwrap();
        if let Some(merged) = heads.last() {
            assert_eq!(&text(remote(&pull, "baseSha")), merged, "a change is made on what was merged before");
        }
        let written = world.control("source-state", Object::new()).await;
        assert_eq!(
            (written.number("publishCount"), written.number("mergeCount")),
            (Some(number.into()), Some(0.0))
        );
        let change = &items(written.member("lastPublish").member("changes"))[0];
        assert_eq!(text(change.member("path")), GUIDE_PATH);
        heads.push(text(remote(&pull, "headSha")));
        if number == 1 {
            world.control("merge-pull", obj! { "projectId" => id }).await;
            let is_merged = |state: &Object| {
                items(state.member("pulls")).iter().any(|pull| text(remote(pull, "state")) == "merged")
            };
            world.until(&project, "the merge is taken over", is_merged).await;
        }
    }

    let state = world.state(&project).await;
    let failed = items(state.member("runs")).iter().filter(|run| text(run.member("status")) != "completed");
    assert_eq!(failed.map(Value::to_json).collect::<Vec<_>>(), [""; 0]);
    let history = world.control("history", obj! { "projectId" => id }).await;
    assert!(items(history.member("entries")).len() > 10);
}
