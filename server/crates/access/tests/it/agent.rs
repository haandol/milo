//! The installation agent: its ID token is its one credential, on every request, and its allowlist is all it may do.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use access::auth::{AGENT_NAME, Identity, user_id};
use access::{Access, Options};
use apitest::{answer, segment};
use async_trait::async_trait;
use base::{Result, err};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ctx::Ctx;
use domain::{Code, ensure};
use httpapp::{Answer, App, Check, Handler, Method, Reply, Request, Response};
use jsjson::{JsStr, Object, Value, obj};
use ring::hmac;
use store::Kind;
use storetest::Table;

use crate::support::*;

fn agent_id() -> String {
    user_id(ISSUER, JsStr::new(AGENT_SUBJECT))
}

impl Fixture {
    /// Sends a request as the installation's agent does: with this token in its own header and nothing else.
    async fn agent(&self, method: Method, url: &str, token: &str) -> Answer {
        self.agent_with(method, url, token, &[]).await
    }

    async fn agent_with(&self, method: Method, url: &str, token: &str, others: &[(&str, &str)]) -> Answer {
        let mut headers = vec![("x-milo-agent-token", token), ("content-type", "application/json")];
        headers.extend(others);
        let body = if method == Method::GET || method == Method::HEAD { "" } else { r#"{"revision":0}"# };
        self.send(method, url, &headers, body).await
    }
}

fn user_of(answer: &Answer) -> Object {
    assert_eq!(answer.status, 200, "{:?}", answer.body);
    jsjson::parse_bytes(&answer.body).unwrap().member("user").as_object().unwrap().clone()
}

#[tokio::test]
async fn the_token_of_the_agent_is_an_operator_of_the_installation_without_a_session() {
    let Some(it) = Fixture::new(Mode::CognitoWithAgent).await else { return };
    let sessions = it.table.state().await.tokens;
    let first = it.agent(Method::GET, "/api/session", &agent_token(obj! {})).await;
    assert!(first.cookies.is_empty());
    let user = user_of(&first);
    let expected = obj! {
        "id" => agent_id(), "projectId" => "installation", "revision" => 1, "createdAt" => NOW, "updatedAt" => NOW,
        "name" => AGENT_NAME, "operator" => true, "enabled" => true, "agent" => true,
    };
    assert_eq!(user, expected);

    // Later requests find the user as it was recorded.
    it.clock.advance(1000);
    assert_eq!(user_of(&it.agent(Method::GET, "/api/session", &agent_token(obj! {})).await), user);
    let state = it.table.state().await;
    assert_eq!(state.tokens, sessions);
    let ids: Vec<_> = storetest::of(&state.documents, Kind::Users).iter().map(|user| user.id.clone()).collect();
    assert!(ids.len() == 2 && ids.contains(&agent_id()));
}

#[tokio::test]
async fn two_first_requests_at_the_same_time_record_the_agent_once() {
    let Some(table) = Table::create().await else { return };
    let (pool, clock) = (Pool::new(), Clock::new());
    let process = || identity(Mode::CognitoWithAgent, &apitest::store(&table), &pool, &clock).unwrap();
    let (one, two) = (process(), process());
    let (ctx, token) = (&Ctx::background(), &agent_token(obj! {}));
    let (first, second) = tokio::join!(one.agent_user(ctx, token), two.agent_user(ctx, token));
    assert_eq!(first.unwrap(), second.unwrap());
    assert_eq!(people(&table).await.revisions.len(), 1);
}

/// A token with the agent's claims that a shared key signed.
fn hmac_token() -> String {
    let input = format!("{}.{}", segment(&header().with("alg", "HS256")), segment(&agent_claims(obj! {})));
    let key = hmac::Key::new(hmac::HMAC_SHA256, b"shared");
    format!("{input}.{}", URL_SAFE_NO_PAD.encode(hmac::sign(&key, input.as_bytes())))
}

#[tokio::test]
async fn a_token_that_is_not_the_current_one_of_the_agent_is_refused_and_changes_nothing() {
    let Some(it) = Fixture::new(Mode::CognitoWithAgent).await else { return };
    let unsigned = format!("{}.{}.", segment(&obj! { "alg" => "none" }), segment(&agent_claims(obj! {})));
    let padded = agent_token(obj! {}) + "==";
    let long = agent_token(obj! { "filler" => "x".repeat(16 * 1024) });
    let before = it.table.everything().await;
    for (what, token) in [
        ("signed with another key", OTHER_KEYS.sign(&header(), &agent_claims(obj! {}))),
        ("issued by another pool", agent_token(obj! { "iss" => format!("{ISSUER}2") })),
        ("issued to the browser's client", agent_token(obj! { "aud" => BROWSER_CLIENT })),
        ("issued to a person", agent_token(obj! { "sub" => "person-subject" })),
        ("an access token", agent_token(obj! { "token_use" => "access" })),
        ("just ended", agent_token(obj! { "exp" => NOW / 1000 })),
        ("without an end", agent_token(obj! { "exp" => Value::Undefined })),
        ("without a subject", agent_token(obj! { "sub" => Value::Undefined })),
        ("unsigned", unsigned),
        ("signed with a shared key", hmac_token()),
        ("padded", padded),
        ("too long", long),
        ("no token", "not-a-token".to_owned()),
        ("empty", String::new()),
    ] {
        for (method, url) in [(Method::GET, "/api/session"), (Method::POST, "/api/projects")] {
            let answer = it.agent(method, url, &token).await;
            assert_eq!((answer.status, answer.cookies.len()), (401, 0), "{what} {url}");
        }
    }
    assert_eq!(it.table.everything().await, before);
}

/// The agent's token is looked at again for each request, so it ends for a request that comes after its end.
#[tokio::test]
async fn an_accepted_token_is_not_remembered() {
    let Some(it) = Fixture::new(Mode::CognitoWithAgent).await else { return };
    let token = agent_token(obj! {});
    assert_eq!(it.agent(Method::GET, "/api/session", &token).await.status, 200);
    it.clock.advance(899_999);
    assert_eq!(it.agent(Method::GET, "/api/session", &token).await.status, 200);
    it.clock.advance(1);
    assert_eq!(it.agent(Method::GET, "/api/session", &token).await.status, 401);
}

#[tokio::test]
async fn a_token_of_the_agent_beside_another_credential_or_without_an_agent_is_refused() {
    let Some(it) = Fixture::new(Mode::CognitoWithAgent).await else { return };
    let (before, token) = (it.table.everything().await, agent_token(obj! {}));
    let bearer = format!("Bearer {ADMIN_TOKEN}");
    let cookie = format!("milo_session={ADMIN_TOKEN}");
    for other in [("authorization", bearer.as_str()), ("cookie", &cookie), ("cookie", "milo_session=")] {
        for (method, url) in [(Method::GET, "/api/session"), (Method::POST, "/api/projects")] {
            assert_eq!(it.agent_with(method, url, &token, &[other]).await.status, 401, "{other:?} {url}");
        }
    }
    assert_eq!(it.table.everything().await, before);
    for mode in [Mode::Cognito, Mode::Local] {
        let Some(it) = Fixture::new(mode).await else { return };
        let before = it.table.everything().await;
        assert_eq!(it.agent(Method::GET, "/api/session", &token).await.status, 401);
        assert_eq!(it.table.everything().await, before);
    }
}

#[tokio::test]
async fn a_disabled_agent_is_refused_from_its_next_request() {
    let Some(it) = Fixture::new(Mode::CognitoWithAgent).await else { return };
    let user = user_of(&it.agent(Method::GET, "/api/session", &agent_token(obj! {})).await);
    put(&it.store, Kind::Users, user.with("enabled", false)).await;
    let before = it.table.everything().await;
    for (method, url) in [
        (Method::GET, "/api/session"),
        (Method::PUT, "/api/projects/p/factory-draft"),
        (Method::POST, "/api/projects"),
    ] {
        assert_eq!(it.agent(method, url, &agent_token(obj! {})).await.status, 401, "{url}");
    }
    assert_eq!(it.table.everything().await, before);
}

/// Someone who signed in before the subject became the agent's stays a person.
#[tokio::test]
async fn a_person_recorded_in_place_of_the_agent_is_not_taken_for_it() {
    let Some(it) = Fixture::new(Mode::CognitoWithAgent).await else { return };
    add_user(&it.store, &agent_id(), obj! { "operator" => true }, "person-token").await;
    let before = it.table.everything().await;
    assert_eq!(it.agent(Method::GET, "/api/session", &agent_token(obj! {})).await.status, 401);
    assert_eq!(it.table.everything().await, before);
}

#[tokio::test]
async fn a_provider_that_answers_no_keys_is_not_a_refusal_of_the_agent() {
    let Some(it) = Fixture::new(Mode::CognitoWithAgent).await else { return };
    let before = it.table.everything().await;
    it.pool.provider.reply(KEYS_URL, |_| Ok(answer(503, "text/plain", "sentinel")));
    for reached in [true, false] {
        if !reached {
            it.pool.provider.reply(KEYS_URL, |_| Err(httpc::Error::unanswered(err!("sentinel"))));
        }
        for (method, url) in [(Method::GET, "/api/session"), (Method::POST, "/api/projects")] {
            let answer = it.agent(method, url, &agent_token(obj! {})).await;
            assert_eq!((answer.status, answer.cookies.len()), (502, 0), "{url}, reached: {reached}");
            let body = String::from_utf8_lossy(&answer.body);
            assert!(body.contains("provider_unavailable") && !body.contains("sentinel"), "{body}");
        }
    }
    assert_eq!(it.table.everything().await, before);
}

fn has_session(answer: &Answer) -> bool {
    answer.cookies.iter().any(|cookie| cookie.starts_with("milo_session=") && !cookie.starts_with("milo_session=;"))
}

#[tokio::test]
async fn the_agent_gets_no_session_on_the_managed_login_where_a_person_does() {
    let Some(it) = Fixture::new(Mode::CognitoWithAgent).await else { return };
    let agent = || obj! { "sub" => AGENT_SUBJECT, "email" => "installation-agent@milo.invalid" };
    let before = people(&it.table).await;
    let refused = it.log_in(agent()).await;
    assert!(refused.status == 401 && !has_session(&refused));
    assert_eq!(people(&it.table).await, before);

    let person = it.log_in(obj! { "sub" => "person-subject", "email" => "person@example.test" }).await;
    assert!(person.status == 302 && has_session(&person));
    let id = user_id(ISSUER, JsStr::new("person-subject"));
    let recorded = it.store.require(&Ctx::background(), Kind::Users, &id).await.unwrap().object().unwrap();
    assert_eq!((recorded.text("name"), recorded.bool("operator")), ("person@example.test".into(), Some(false)));

    // Nor once its requests recorded it.
    assert_eq!(it.agent(Method::GET, "/api/session", &agent_token(obj! {})).await.status, 200);
    let refused = it.log_in(agent()).await;
    assert!(refused.status == 401 && !has_session(&refused));
}

/// An agent that became a person's subject by a change of the configuration still signs nobody in.
#[tokio::test]
async fn a_recorded_agent_signs_nobody_in_when_no_agent_is_configured_any_more() {
    let Some(it) = Fixture::new(Mode::CognitoWithAgent).await else { return };
    assert_eq!(it.agent(Method::GET, "/api/session", &agent_token(obj! {})).await.status, 200);
    let before = people(&it.table).await;
    let identity = identity(Mode::Cognito, &it.store, &it.pool, &it.clock).unwrap();
    let login = identity.begin(&Ctx::background()).await.unwrap();
    it.pool.expect(&login.url);
    it.pool.claim("sub", AGENT_SUBJECT);
    let refused = identity.complete(&Ctx::background(), "code", &login.state, &login.state).await;
    assert_eq!(refusal(refused), Code::Unauthenticated);
    assert_eq!(people(&it.table).await, before);
}

#[tokio::test]
async fn the_agent_may_call_only_what_its_allowlist_names() {
    let Some(it) = Fixture::new(Mode::CognitoWithAgent).await else { return };
    let token = agent_token(obj! {});
    assert_eq!(it.agent(Method::GET, "/api/session", &token).await.status, 200);
    let before = it.table.everything().await;
    for (method, url) in [
        (Method::GET, "/api/settings"),
        (Method::POST, "/api/unknown"),
        (Method::DELETE, "/api/session"),
        (Method::POST, "/api/session"),
        (Method::POST, "/api/users"),
        (Method::GET, "/health"),
        (Method::GET, "/api/auth/config"),
        (Method::GET, "/api/auth/login"),
        (Method::GET, "/api/auth/callback?code=c&state=s"),
        (Method::GET, "/api/projects/p/dashboard"),
    ] {
        assert_eq!(it.agent(method, url, &token).await.status, 403, "{url}");
    }
    assert_eq!(it.table.everything().await, before);
    let users = it.agent(Method::GET, "/api/users", &token).await;
    assert_eq!(users.status, 200);
    assert!(String::from_utf8_lossy(&users.body).contains(&agent_id()));
    assert_eq!(it.agent(Method::HEAD, "/api/session", &token).await.status, 200);
}

/// Lets a run of one kind through.
struct Baseline;

#[async_trait]
impl Check for Baseline {
    async fn check(&self, _: &Ctx, request: &Request) -> Result<()> {
        let kind = request.json_body()?.member("kind").as_js().map(|kind| kind.lossy().into_owned());
        ensure(kind.as_deref() == Some("baseline"), Code::Forbidden)
    }
}

/// Answers the project it was called for, and counts its calls.
struct Counting(Arc<AtomicUsize>);

#[async_trait]
impl Handler for Counting {
    async fn handle(&self, _: &Ctx, request: &Request, _: &mut Response) -> Result<Reply> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Ok(obj! { "projectId" => Value::or_null(request.param("projectId")) }.into())
    }
}

#[tokio::test]
async fn a_write_of_the_agent_runs_only_when_a_feature_allowed_it_and_its_check_passes() {
    let Some(it) = Fixture::new(Mode::CognitoWithAgent).await else { return };
    let identity: Option<Identity> = identity(Mode::CognitoWithAgent, &it.store, &it.pool, &it.clock);
    let options = Options { identity, now: it.clock.reader(), ..Options::new(it.store.clone()) };
    let mut access = Access::new(options);
    access.allow(Method::PUT, "/api/projects/:projectId/draft");
    access.allow_if(Method::POST, "/api/projects/:projectId/runs", Arc::new(Baseline));
    let routes = access.agent_routes();
    assert_eq!(routes.len(), 10);
    assert!(routes.contains(&"GET /api/session".to_owned()));
    assert!(routes.contains(&"PUT /api/projects/:projectId/draft".to_owned()));
    assert!(routes.contains(&"POST /api/projects/:projectId/runs".to_owned()));

    let ran = Arc::new(AtomicUsize::new(0));
    let mut app = App::new(httpapp::Options::default());
    app.set_pre_handler(Arc::new(access));
    for (method, route) in [
        (Method::POST, "/api/projects/:projectId/runs"),
        (Method::DELETE, "/api/projects/:projectId/runs"),
        (Method::PUT, "/api/projects/:projectId/draft"),
    ] {
        app.handle(method, route, Counting(ran.clone()));
    }
    let send = async |method: Method, url: &str, body: &str| {
        let headers =
            [("x-milo-agent-token", agent_token(obj! {})), ("content-type", "application/json".to_owned())];
        let headers = headers.into_iter().map(|(name, value)| (name.to_owned(), value)).collect();
        app.serve(&Ctx::background(), Request::new(method, url, headers, body.to_owned())).await
    };
    for (method, body, status) in [
        (Method::POST, r#"{"kind":"ontology"}"#, 403),
        (Method::POST, "{", 400),
        (Method::DELETE, r#"{"kind":"baseline"}"#, 403),
    ] {
        assert_eq!(send(method, "/api/projects/p/runs", body).await.status, status, "{body}");
    }
    assert_eq!(ran.load(Ordering::Relaxed), 0);
    let admitted = send(Method::POST, "/api/projects/p%20q/runs", r#"{"kind":"baseline"}"#).await;
    assert_eq!((admitted.status, &admitted.body[..]), (200, &br#"{"projectId":"p q"}"#[..]));
    assert_eq!(send(Method::PUT, "/api/projects/p/draft", "{}").await.status, 200);
    assert_eq!(ran.load(Ordering::Relaxed), 2);
}
