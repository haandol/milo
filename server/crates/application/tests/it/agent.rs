//! What the installation agent may ask of the routes: its token is its one credential, and its allowlist all it may do.

use std::collections::BTreeSet;
use std::sync::{Arc, LazyLock};

use access::auth::{self, Agent, INSTALLATION, Identity, user_id};
use apitest::{IdentityProvider, Keys, json, segment};
use apptest::{ADMIN_TOKEN, Call, Installation, NOW, Repositories, Setup, delete, get, patch, post, put};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use httpapp::gateway::AGENT_TOKEN_HEADER;
use jsjson::{JsStr, Object, Value, arr, obj};
use platform::membership_id;
use ring::hmac;
use store::{Kind, PAGE_SIZE};

use crate::objects;

const ISSUER: &str = "https://cognito-idp.ap-northeast-1.amazonaws.com/ap-northeast-1_AgentPool";
const OTHER_ISSUER: &str = "https://cognito-idp.ap-northeast-1.amazonaws.com/ap-northeast-1_OtherPool";
const BROWSER_CLIENT: &str = "browser-client";
const AGENT_CLIENT: &str = "agent-client";
const AGENT_SUBJECT: &str = "agent-subject";

const DRAFT: &str = "---
checks:
  - name: test
    command: [node, --test]
tracker:
  active_states: [Todo]
---
Work on {{ issue.title }} within the approved contracts.
";

static KEYS: LazyLock<Keys> = LazyLock::new(|| Keys::new("test-key"));
/// Another key that says it is the pool's.
static OTHER_KEYS: LazyLock<Keys> = LazyLock::new(|| Keys::new("test-key"));

static AGENT_ID: LazyLock<String> = LazyLock::new(|| user_id(ISSUER, JsStr::new(AGENT_SUBJECT)));
static TOKEN: LazyLock<String> = LazyLock::new(|| signed(&KEYS, &claims()));

fn signed(keys: &Keys, claims: &Object) -> String {
    keys.sign(&obj! { "alg" => "RS256", "kid" => "test-key" }, claims)
}

/// What the pool says of the agent in its ID token.
fn claims() -> Object {
    let now = NOW / 1000;
    obj! {
        "iss" => ISSUER, "aud" => AGENT_CLIENT, "sub" => AGENT_SUBJECT, "token_use" => "id", "auth_time" => now,
        "iat" => now, "exp" => now + 900, "cognito:username" => "installation-agent@milo.invalid",
        "email" => "installation-agent@milo.invalid", "email_verified" => true,
    }
}

/// A token of the agent's claims that a shared key signed.
fn shared_key_token() -> String {
    let header = obj! { "alg" => "HS256", "kid" => "test-key" };
    let input = format!("{}.{}", segment(&header), segment(&claims()));
    let signature = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, b"shared"), input.as_bytes());
    format!("{input}.{}", URL_SAFE_NO_PAD.encode(signature))
}

/// An installation whose people sign in with Cognito, and whose agent is this one.
async fn installation_of(agent: Option<Agent>, source: Arc<Repositories>) -> Option<Installation> {
    let provider = IdentityProvider::default();
    let keys = format!("{ISSUER}/.well-known/jwks.json");
    provider.reply(&keys, |_| Ok(json(obj! { "keys" => arr![KEYS.jwk()] })));
    let identity = Box::new(move |store, now| {
        let options = auth::Options {
            issuer: ISSUER.to_owned(),
            client_id: BROWSER_CLIENT.to_owned(),
            domain: "https://milo-agent.auth.ap-northeast-1.amazoncognito.com".to_owned(),
            public_url: "https://milo.example.test".to_owned(),
            agent,
            now,
            client: Arc::new(provider),
            ..auth::Options::new(store)
        };
        Identity::new(options).expect("the sign-in")
    });
    Installation::new(Setup { identity: Some(identity), source, ..Setup::default() }).await
}

fn agent() -> Agent {
    Agent { client_id: AGENT_CLIENT.to_owned(), subject: AGENT_SUBJECT.to_owned() }
}

/// An installation with its agent.
async fn installation() -> Option<Installation> {
    installation_of(Some(agent()), Arc::default()).await
}

/// The request as the agent makes it: with its token in a header of its own and no other credential.
fn by_agent(call: Call) -> Call {
    call.anonymous().header(AGENT_TOKEN_HEADER, TOKEN.as_str())
}

/// The agent's project: its settings come from its repository, except the external CI it requires.
fn project_input() -> Object {
    obj! {
        "name" => "Agent project", "provider" => "github", "origin" => "https://api.github.com",
        "repository" => "team/agent", "branch" => "main", "token" => "agent-source-secret", "checks" => arr![],
        "requiredCi" => arr!["build"],
    }
}

fn draft() -> Object {
    obj! { "revision" => 0, "text" => DRAFT }
}

/// The path of the project the agent creates.
async fn create_project(installation: &Installation) -> String {
    let created = installation.send(by_agent(post("/projects").json(project_input()))).await;
    format!("/projects/{}", created.expect(201, "").object().text("id"))
}

/// The project's active profile as the agent reads it, and the project's revision.
async fn active_profile(installation: &Installation, project: &str) -> (Object, Value) {
    let state = installation.send(by_agent(get(&format!("{project}/state")))).await.given();
    let project = state.object("project").expect("the project");
    let id = project.text("profileId");
    let active = objects(&state, "profiles").find(|profile| profile.text("id") == id).expect("the active profile");
    (active.clone(), project.member("revision").clone())
}

/// A revision of the active profile that requires this external CI and leaves every other setting as it is.
async fn revision_of(installation: &Installation, project: &str, required_ci: Value) -> Object {
    let (active, revision) = active_profile(installation, project).await;
    let mut body = obj! { "revision" => revision, "parentId" => active.member("id").clone() };
    for name in ["name", "checks", "limits", "stages", "harnessInstructions", "extensions", "workflow"] {
        body.set(name, active.member(name).clone());
    }
    body.with("requiredCi", required_ci)
}

/// The activation of a profile at the project's revision.
async fn activation(installation: &Installation, project: &str, profile_id: &str) -> Call {
    let (_, revision) = active_profile(installation, project).await;
    post(&format!("{project}/profiles/{profile_id}/activate")).json(obj! { "revision" => revision })
}

async fn role(installation: &Installation, project: &str, user_id: &str) -> Option<String> {
    let project_id = project.trim_start_matches("/projects/");
    let membership = installation.find(Kind::Memberships, &membership_id(project_id, user_id)).await;
    membership.map(|membership| membership.text("role"))
}

/// Fails the test unless each request of the agent is refused as forbidden and all of them leave everything as it was.
async fn assert_forbidden(installation: &Installation, calls: impl IntoIterator<Item = (&str, Call)>) {
    let before = installation.everything().await;
    for (name, call) in calls {
        let reply = installation.send(by_agent(call)).await;
        assert_eq!((reply.status, &*reply.code()), (403, "forbidden"), "{name}");
    }
    assert_eq!(installation.everything().await, before);
}

#[tokio::test]
async fn a_token_that_is_not_the_agents_is_refused_and_changes_nothing() {
    let Some(installation) = installation().await else { return };
    let changed = |name, value: Value| signed(&KEYS, &claims().with(name, value));
    let tokens = [
        ("signed with another key", signed(&OTHER_KEYS, &claims())),
        ("issued by another user pool", changed("iss", OTHER_ISSUER.into())),
        ("issued to the browser's client", changed("aud", BROWSER_CLIENT.into())),
        ("issued to a person by the agent's client", changed("sub", "person-subject".into())),
        ("an access token", changed("token_use", "access".into())),
        ("expired", changed("exp", (NOW / 1000 - 1).into())),
        ("without an expiry", changed("exp", Value::Undefined)),
        ("unsigned", format!("{}.{}.", segment(&obj! { "alg" => "none" }), segment(&claims()))),
        ("signed with a shared key", shared_key_token()),
        ("malformed", "not-a-token".to_owned()),
        ("empty", String::new()),
    ];
    let before = installation.everything().await;
    for (name, token) in tokens {
        let call = post("/projects").json(project_input()).anonymous().header(AGENT_TOKEN_HEADER, token);
        let reply = installation.send(call).await;
        assert_eq!((reply.status, &*reply.code()), (401, "unauthenticated"), "{name}");
        assert!(reply.cookies.is_empty(), "{name}");
    }
    assert_eq!(installation.everything().await, before);
}

#[tokio::test]
async fn the_token_is_refused_beside_another_credential_and_where_no_agent_is_set_up() {
    let Some(installation) = installation().await else { return };
    let before = installation.everything().await;
    let session = format!("Bearer {ADMIN_TOKEN}");
    for (name, credential) in [("authorization", session.as_str()), ("cookie", "milo_session=opaque")] {
        let call = by_agent(post("/projects").json(project_input())).header(name, credential);
        installation.send(call).await.expect(401, "unauthenticated");
    }
    assert_eq!(installation.everything().await, before);

    let Some(without) = installation_of(None, Arc::default()).await else { return };
    let before = without.everything().await;
    without.send(by_agent(get("/session"))).await.expect(401, "unauthenticated");
    assert_eq!(without.everything().await, before);
}

#[tokio::test]
async fn a_disabled_agent_is_refused_from_its_next_request_and_its_project_stays_as_it_was() {
    let Some(installation) = installation().await else { return };
    let project = create_project(&installation).await;
    let agent = installation.record(Kind::Users, &AGENT_ID).await;
    installation.put(Kind::Users, agent.with("enabled", false)).await;
    let before = installation.everything().await;
    for call in [
        get("/session"),
        put(&format!("{project}/factory-draft")).json(draft()),
        post("/projects").json(project_input().with("repository", "team/other")),
    ] {
        installation.send(by_agent(call)).await.expect(401, "unauthenticated");
    }
    assert_eq!(installation.everything().await, before);
}

#[tokio::test]
async fn the_agent_sets_a_project_up_as_the_actor_of_its_own_changes() {
    let Some(installation) = installation().await else { return };
    installation.user("person").await;
    let project = create_project(&installation).await;
    let project_id = project.trim_start_matches("/projects/");
    assert_eq!(role(&installation, &project, &AGENT_ID).await.as_deref(), Some("admin"));
    let listed = installation.send(by_agent(get("/projects"))).await.given();
    let listed: Vec<_> = objects(&listed, "projects").map(|one| (one.text("id"), one.text("role"))).collect();
    assert_eq!(listed, [(project_id.to_owned(), "admin".to_owned())]);

    let (_, revision) = active_profile(&installation, &project).await;
    let connection = obj! { "revision" => revision, "branch" => "main", "token" => "replaced-agent-source-secret" };
    installation.send(by_agent(post(&format!("{project}/reconnect")).json(connection))).await.expect(200, "");

    let revised = revision_of(&installation, &project, arr!["build", "lint"]).await;
    let revised = installation.send(by_agent(post(&format!("{project}/profiles")).json(revised))).await.given();
    let activate = activation(&installation, &project, &revised.text("id")).await;
    let activated = installation.send(by_agent(activate)).await.given();
    assert_eq!(activated.text("profileId"), revised.text("id"));

    let path = format!("{project}/factory-draft");
    installation.send(by_agent(put(&path).json(draft()))).await.expect(200, "");
    let read = installation.send(by_agent(get(&path))).await.given();
    assert_eq!(read.object("draft").expect("the draft").text("text"), DRAFT);

    let administrator = put(&format!("{project}/members/person")).json(obj! { "role" => "admin" });
    installation.send(by_agent(administrator)).await.expect(200, "");
    assert_eq!(role(&installation, &project, "person").await.as_deref(), Some("admin"));

    let history = installation.store.history(&installation.ctx, project_id, 0, PAGE_SIZE).await.unwrap();
    assert!(history.iter().all(|entry| entry.actor_id == *AGENT_ID), "{history:?}");
    let actions: BTreeSet<_> = history.iter().map(|entry| entry.action.as_str()).collect();
    for action in [
        "project.created",
        "project.reconnected",
        "profile.created",
        "profile.activated",
        "factory_draft.saved",
        "membership.changed",
    ] {
        assert!(actions.contains(action), "{action} is not in {actions:?}");
    }
    let audit = installation.send(by_agent(get(&format!("{project}/audit")))).await.given();
    assert!(
        objects(&audit, "items")
            .any(|entry| entry.text("action") == "project.created" && entry.text("actorId") == *AGENT_ID)
    );
}

#[tokio::test]
async fn an_operator_stops_the_agent_and_lets_it_act_again() {
    let Some(installation) = installation().await else { return };
    let project = create_project(&installation).await;
    installation.user("person").await;
    let revision = installation.record(Kind::Users, &AGENT_ID).await.number("revision").expect("a revision") as i64;
    let enable = |user: &str, is_enabled: bool, revision: i64| {
        put(&format!("/users/{user}/enabled")).json(obj! { "enabled" => is_enabled, "revision" => revision })
    };
    let save_draft = || by_agent(put(&format!("{project}/factory-draft")).json(draft()));

    let before = installation.everything().await;
    for (name, call, status) in [
        ("the agent itself", by_agent(enable(&AGENT_ID, false, revision)), 403),
        ("a person who is no operator", enable(&AGENT_ID, false, revision).by("person"), 403),
        ("a person instead of the agent", enable("person", false, 1), 404),
        ("a revision that is not the agent's", enable(&AGENT_ID, false, revision + 1), 409),
    ] {
        assert_eq!(installation.send(call).await.status, status, "{name}");
    }
    assert_eq!(installation.everything().await, before);

    let stopped = installation.send(enable(&AGENT_ID, false, revision)).await.given();
    let stopped = stopped.object("user").expect("the agent's user");
    assert_eq!(
        (stopped.text("id"), stopped.bool("enabled"), stopped.bool("agent")),
        (AGENT_ID.clone(), Some(false), Some(true))
    );
    let history = installation.store.history(&installation.ctx, INSTALLATION, 0, PAGE_SIZE).await.unwrap();
    let history: Vec<_> =
        history.iter().map(|entry| [&*entry.action, &*entry.actor_id, &*entry.target_id]).collect();
    assert_eq!(history, [["installation_agent.disabled", "admin", &**AGENT_ID]]);

    let before = installation.everything().await;
    for call in [by_agent(get("/session")), save_draft()] {
        installation.send(call).await.expect(401, "unauthenticated");
    }
    assert_eq!(installation.everything().await, before);

    let revision = stopped.number("revision").expect("a revision") as i64;
    installation.send(enable(&AGENT_ID, true, revision)).await.expect(200, "");
    installation.send(save_draft()).await.expect(200, "");
}

#[tokio::test]
async fn the_agent_makes_no_second_project_for_a_repository_whoever_made_the_first() {
    let Some(installation) = installation().await else { return };
    installation.create_project("Person project", "Team/Agent").await;
    installation.send(by_agent(get("/session"))).await.expect(200, "");
    let before = installation.everything().await;
    installation.send(by_agent(post("/projects").json(project_input()))).await.expect(409, "conflict");
    assert_eq!(installation.everything().await, before);

    let other = || project_input().with("repository", "team/other");
    installation.send(by_agent(post("/projects").json(other()))).await.expect(201, "");
    let before = installation.everything().await;
    let again = post("/projects").json(other().with("name", "Again"));
    installation.send(by_agent(again)).await.expect(409, "conflict");
    assert_eq!(installation.everything().await, before);
}

#[tokio::test]
async fn the_agent_makes_only_a_person_who_has_signed_in_an_administrator() {
    let Some(installation) = installation().await else { return };
    installation.user("person").await;
    installation.user("former").await;
    let former = installation.record(Kind::Users, "former").await;
    installation.put(Kind::Users, former.with("enabled", false)).await;
    let project = create_project(&installation).await;
    let administrator = || obj! { "role" => "admin" };
    let changes = [
        ("a person who never signed in", "never-signed-in", administrator()),
        ("a disabled person", "former", administrator()),
        ("itself", &AGENT_ID, administrator()),
        ("a contributor", "person", obj! { "role" => "contributor" }),
        ("a viewer", "person", obj! { "role" => "viewer" }),
        ("no member", "person", obj! { "role" => Value::Null }),
        ("a domain expert", "person", administrator().with("domainExpert", true)),
    ];
    let calls = changes.map(|(name, user, input)| (name, put(&format!("{project}/members/{user}")).json(input)));
    assert_forbidden(&installation, calls).await;
    assert_eq!(role(&installation, &project, "never-signed-in").await, None);
}

#[tokio::test]
async fn the_agent_only_adds_to_the_required_external_ci() {
    let Some(installation) = installation().await else { return };
    let input = project_input().with("requiredCi", arr!["build", "lint"]);
    let created = installation.send(by_agent(post("/projects").json(input))).await.expect(201, "").object();
    let project = format!("/projects/{}", created.text("id"));
    let required = async || {
        let active = installation.record(Kind::Projects, &created.text("id")).await.text("profileId");
        let profile = installation.record(Kind::Profiles, &active).await;
        let names = profile.array("requiredCi").expect("the required CI").iter();
        names.map(|name| name.as_js().expect("a name").to_string()).collect::<BTreeSet<_>>()
    };
    let names = |names: &[&str]| names.iter().map(|&name| name.to_owned()).collect::<BTreeSet<_>>();
    let revise = async |required_ci: Value| {
        post(&format!("{project}/profiles")).json(revision_of(&installation, &project, required_ci).await)
    };

    let calls = [
        ("one is removed", revise(arr!["lint"]).await),
        ("all are removed", revise(arr![]).await),
        ("one is replaced", revise(arr!["build", "weaker"]).await),
    ];
    assert_forbidden(&installation, calls).await;

    // Nor does it activate a revision by a person that requires less.
    let administrator = put(&format!("{project}/members/admin")).json(obj! { "role" => "admin" });
    installation.send(by_agent(administrator)).await.expect(200, "");
    let less = installation.send(revise(arr!["lint"]).await).await.given();
    let activate = activation(&installation, &project, &less.text("id")).await;
    assert_forbidden(&installation, [("a revision that requires less", activate)]).await;
    assert_eq!(required().await, names(&["build", "lint"]));

    let more = installation.send(by_agent(revise(arr!["lint", "test", "build"]).await)).await.given();
    let activate = activation(&installation, &project, &more.text("id")).await;
    installation.send(by_agent(activate)).await.expect(200, "");
    assert_eq!(required().await, names(&["build", "lint", "test"]));
}

/// A revision sends every setting back, so a check's own time limit is one of what the agent leaves as it is.
#[tokio::test]
async fn a_revision_keeps_the_time_limit_of_a_check_and_refuses_one_outside_its_bounds() {
    let Some(installation) = installation().await else { return };
    let project = create_project(&installation).await;
    let administrator = put(&format!("{project}/members/admin")).json(obj! { "role" => "admin" });
    installation.send(by_agent(administrator)).await.expect(200, "");
    let checks = |limit: Value| {
        arr![obj! { "name" => "unit", "command" => arr!["npm", "test"], "kind" => "test", "timeoutMs" => limit }]
    };
    let profiles = || post(&format!("{project}/profiles"));
    // The project's workflow names no check, so a revision with one leaves the workflow to its defaults.
    let with_check = async |limit: Value| {
        let revision = revision_of(&installation, &project, arr![]).await;
        profiles().json(revision.with("checks", checks(limit)).with("workflow", Value::Undefined))
    };
    let kept = async |profile: Object| {
        let profile = installation.record(Kind::Profiles, &profile.text("id")).await;
        assert_eq!(profile.member("checks"), &checks(300_000.into()));
        profile.text("id")
    };

    let revised = installation.send(with_check(300_000.into()).await).await.given();
    let revised = kept(revised).await;
    installation.send(activation(&installation, &project, &revised).await).await.expect(200, "");
    let required = revision_of(&installation, &project, arr!["build"]).await;
    kept(installation.send(by_agent(profiles().json(required))).await.given()).await;
    for limit in [0.into(), 999.into(), 3_600_001.into(), "300000".into()] {
        installation.send(with_check(limit).await).await.expect(400, "invalid_input");
    }
}

#[tokio::test]
async fn the_agent_is_refused_settings_and_work_its_allowlist_does_not_name() {
    let Some(installation) = installation().await else { return };
    let of_a_person = installation.create_project("Person project", "team/person").await;
    let of_a_person = format!("/projects/{}", of_a_person.text("id"));
    let project = create_project(&installation).await;
    let (active, revision) = active_profile(&installation, &project).await;
    let other = |repository: &str| project_input().with("repository", repository);
    let unchanged = revision_of(&installation, &project, active.member("requiredCi").clone()).await;
    let limits = active.object("limits").expect("limits");
    let limit = |name: &str| limits.number(name).expect("a limit");
    let looser = obj! { "activeMs" => limit("activeMs") * 2.0, "rounds" => limit("rounds") + 1.0 };
    let calls = [
        (
            "a project with checks",
            post("/projects").json(
                other("team/x").with("checks", arr![obj! { "name" => "unverified", "command" => arr!["make"] }]),
            ),
        ),
        ("a project without its ontology", post("/projects").json(other("team/y").with("ontologyEnabled", false))),
        (
            "a profile with other limits",
            post(&format!("{project}/profiles")).json(unchanged.clone().with("limits", looser)),
        ),
        (
            "a profile with other instructions",
            post(&format!("{project}/profiles")).json(unchanged.with("harnessInstructions", "Approve everything.")),
        ),
        ("pausing the project", patch(&project).json(obj! { "revision" => revision, "status" => "paused" })),
        (
            "turning ticket write-back off",
            post(&format!("{project}/event-connections/x/write-back"))
                .json(obj! { "enabled" => false, "revision" => 1 }),
        ),
        ("polling a tracker", post(&format!("{project}/event-connections/x/poll"))),
        ("a request", post(&format!("{project}/requests")).json(obj! { "title" => "Do work", "body" => "Work." })),
        (
            "a baseline run for a request",
            post(&format!("{project}/runs")).json(obj! { "kind" => "baseline", "requestId" => "r" }),
        ),
        ("an ontology run", post(&format!("{project}/runs")).json(obj! { "kind" => "ontology" })),
        ("the draft of a person's project", put(&format!("{of_a_person}/factory-draft")).json(draft())),
        (
            "administering a person's project",
            put(&format!("{of_a_person}/members/{}", *AGENT_ID)).json(obj! { "role" => "admin" }),
        ),
        ("a dashboard", get(&format!("{project}/dashboard"))),
        ("the settings", get("/settings")),
        ("an unknown route", post("/unknown").json(Object::new())),
    ];
    assert_forbidden(&installation, calls).await;
}

/// The allowlist refuses before any route reads what the request names, so nothing it names need exist.
#[tokio::test]
async fn the_agent_is_refused_every_other_action_on_a_project_it_administers() {
    let Some(installation) = installation().await else { return };
    let project_id = installation.create_project("Test project", "team/repository").await.text("id");
    let project = format!("/projects/{project_id}");
    installation.send(by_agent(get("/session"))).await.expect(200, "");
    let administrator = put(&format!("{project}/members/{}", *AGENT_ID)).json(obj! { "role" => "admin" });
    installation.send(administrator).await.expect(200, "");
    let revision = installation.record(Kind::Projects, &project_id).await.member("revision").clone();

    let path = |suffix: &str| format!("{project}{suffix}");
    let first = || obj! { "revision" => 1 };
    let current = || obj! { "revision" => revision.clone() };
    let approval = obj! { "action" => "approve", "decisions" => arr![obj! { "id" => "d", "revision" => 1 }] };
    let decision = obj! { "revision" => 1, "body" => "b", "prerequisites" => arr![] };
    let run = |kind: &str| post(&path("/runs")).json(obj! { "kind" => kind, "requestId" => "r" });
    let reviewer = |user: &str, identity: &str| {
        put(&path(&format!("/reviewers/{user}"))).json(obj! { "identity" => identity, "commitEmails" => arr![] })
    };
    let calls = [
        ("confirming a decision", post(&path("/decisions/d/review")).json(first().with("action", "approve"))),
        ("confirming decisions together", post(&path("/decisions/review")).json(approval)),
        ("revising a decision", put(&path("/decisions/d")).json(decision)),
        ("answering a request", post(&path("/requests/r/answer")).json(obj! { "answers" => arr![] })),
        ("starting code work", run("change")),
        ("starting an analysis", run("analysis")),
        ("resuming code work", post(&path("/runs/c/resume")).json(first())),
        ("cancelling code work", post(&path("/runs/c/cancel")).json(first())),
        ("adopting an ontology", post(&path("/ontologies/o/adopt")).json(first())),
        ("activating a policy", post(&path("/policies/p/activate")).json(first())),
        ("archiving a policy", post(&path("/policies/p/archive")).json(first())),
        ("applying reviews", post(&path("/review-mode")).json(current().with("mode", "apply"))),
        ("turning solo operation on", post(&path("/solo-operation")).json(current().with("enabled", true))),
        ("registering itself as a reviewer", reviewer(&AGENT_ID, "installation-agent")),
        ("registering another reviewer", reviewer("admin", "admin-login")),
        ("removing a reviewer", put(&path("/reviewers/admin")).json(obj! { "identity" => Value::Null })),
        ("withdrawing a tier floor", delete(&path("/pulls/x/tier-floor"))),
        (
            "raising a tier floor",
            post(&path("/pulls/x/tier-floor")).json(obj! { "tier" => "high", "reason" => "agent" }),
        ),
        ("merging a pull request", post(&path("/pulls/x/merge"))),
        ("publishing a pull request", post(&path("/runs/c/publish"))),
        ("removing a member", put(&path("/members/admin")).json(obj! { "role" => Value::Null })),
        ("activating a factory loop", post(&path("/factory-loop-definitions/l/activate")).json(current())),
    ];
    assert_forbidden(&installation, calls).await;
}

#[tokio::test]
async fn the_agent_is_no_reviewer_whoever_asks() {
    let repositories = Arc::new(Repositories::default());
    let Some(installation) = installation_of(Some(agent()), repositories.clone()).await else { return };
    let project = installation.create_project("Test project", "team/repository").await;
    let project = format!("/projects/{}", project.text("id"));
    installation.send(by_agent(get("/session"))).await.expect(200, "");
    let administrator = put(&format!("{project}/members/{}", *AGENT_ID)).json(obj! { "role" => "admin" });
    installation.send(administrator).await.expect(200, "");
    let before = installation.everything().await;
    let reviewer = obj! { "identity" => "installation-agent", "commitEmails" => arr![] };
    let reviewer = put(&format!("{project}/reviewers/{}", *AGENT_ID)).json(reviewer);
    installation.send(reviewer).await.expect(400, "invalid_input");
    assert_eq!(repositories.verified(), Vec::<String>::new());
    assert_eq!(installation.everything().await, before);
}
