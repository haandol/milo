//! The authentication routes and who they let through.

use access::SESSION_COOKIE;
use access::auth::INSTALLATION;
use ctx::Ctx;
use domain::Code;
use httpapp::{Answer, BODY_LIMIT, CONTENT_SECURITY_POLICY, Method};
use jsjson::obj;
use store::Kind;

use crate::support::*;

/// The body of a public failure.
fn failure(code: Code) -> String {
    format!(r#"{{"error":{{"code":"{}","message":"{}"}}}}"#, code.as_str(), code.message())
}

#[track_caller]
fn assert_answer(answer: &Answer, status: u16, body: &str) {
    assert_eq!((answer.status, String::from_utf8_lossy(&answer.body).as_ref()), (status, body));
    assert_guarded(answer);
}

/// Whether the answer carries the headers every answer does.
#[track_caller]
fn assert_guarded(answer: &Answer) {
    for (name, value) in [
        ("x-content-type-options", "nosniff"),
        ("referrer-policy", "no-referrer"),
        ("cache-control", "no-store"),
        ("content-security-policy", CONTENT_SECURITY_POLICY),
    ] {
        assert_eq!(answer.header(name), Some(value));
    }
}

#[track_caller]
fn assert_refused(answer: &Answer, code: Code) {
    assert_answer(answer, code.status(), &failure(code));
}

fn sign_in_body() -> String {
    format!(r#"{{"token":"{ADMIN_TOKEN}"}}"#)
}

const JSON: &[(&str, &str)] = &[("content-type", "application/json")];

#[tokio::test]
async fn health_and_the_way_to_sign_in_are_told_without_a_credential() {
    let Some(local) = Fixture::new(Mode::Local).await else { return };
    let Some(cognito) = Fixture::new(Mode::Cognito).await else { return };
    assert_answer(&local.get("/health", &[]).await, 200, r#"{"ready":true}"#);
    assert_answer(&local.get("/api/auth/config", &[]).await, 200, r#"{"mode":"local"}"#);
    assert_answer(&cognito.get("/api/auth/config", &[]).await, 200, r#"{"mode":"cognito"}"#);
    let head = local.send(Method::HEAD, "/health", &[], "").await;
    assert_eq!((head.status, head.body.len()), (200, 0));
}

#[tokio::test]
async fn a_browser_login_without_cognito_is_not_ready_and_a_callback_without_its_parameters_invalid() {
    let Some(local) = Fixture::new(Mode::Local).await else { return };
    assert_refused(&local.get("/api/auth/login", &[]).await, Code::NotReady);
    assert_refused(&local.get("/api/auth/callback?code=a&code=b", &[]).await, Code::NotReady);
    let Some(cognito) = Fixture::new(Mode::Cognito).await else { return };
    for query in ["", "?code=x", "?state=x", "?code=a&code=b&state=s", "?error=access_denied&state=s"] {
        assert_refused(&cognito.get(&format!("/api/auth/callback{query}"), &[]).await, Code::InvalidInput);
    }
}

#[tokio::test]
async fn the_browser_login_ends_in_the_cookie_of_a_session() {
    let Some(it) = Fixture::new(Mode::Cognito).await else { return };
    let started = it.get("/api/auth/login", &[]).await;
    let expected = format!(
        "{DOMAIN}/oauth2/authorize?response_type=code&client_id=browser-client&\
         redirect_uri=https%3A%2F%2Fmilo.example.test%2Fapi%2Fauth%2Fcallback&scope=openid+email&state="
    );
    assert_answer(&started, 302, "");
    let address = started.header("location").unwrap();
    assert!(address.starts_with(&expected) && started.header("content-type").is_none());
    let state = parameter(address, "state");
    let attributes = "Max-Age=600; Path=/api/auth; HttpOnly; Secure; SameSite=Lax";
    assert_eq!(started.cookies, [format!("milo_auth_state={state}; {attributes}")]);

    let callback = it.log_in(obj! { "sub" => "person-subject", "email" => "person@example.test" }).await;
    assert_answer(&callback, 302, "");
    assert_eq!(callback.header("location"), Some("/"));
    let [session, ended] = &callback.cookies[..] else { panic!("two cookies") };
    assert!(session.starts_with(SESSION_COOKIE));
    assert!(session.ends_with("; Max-Age=3600; Path=/; HttpOnly; Secure; SameSite=Strict"), "{session}");
    let cleared =
        "milo_auth_state=; Max-Age=0; Path=/api/auth; Expires=Thu, 01 Jan 1970 00:00:00 GMT; SameSite=Lax";
    assert_eq!(ended, cleared);

    let session = [("cookie", first_cookie(&callback))];
    let person = it.get("/api/session", &session).await;
    assert_eq!(person.status, 200);
    assert!(String::from_utf8_lossy(&person.body).contains("person@example.test"));
    it.clock.advance(HOUR);
    assert_refused(&it.get("/api/session", &session).await, Code::Unauthenticated);

    // A failed login ends its state too, and gives no session.
    let unknown = "a".repeat(43);
    let callback = format!("/api/auth/callback?code=code&state={unknown}");
    let refused = it.get(&callback, &[("cookie", &format!("milo_auth_state={unknown}"))]).await;
    assert_refused(&refused, Code::Unauthenticated);
    assert_eq!(refused.cookies, [cleared]);
}

/// Another site can send a browser to the callback with a state of its own making, but not set the cookie.
#[tokio::test]
async fn a_callback_without_the_cookie_of_its_login_is_refused_and_leaves_the_login_open() {
    let Some(it) = Fixture::new(Mode::Cognito).await else { return };
    let started = it.get("/api/auth/login", &[]).await;
    let address = started.header("location").unwrap();
    it.pool.expect(address);
    let callback = format!("/api/auth/callback?code=code&state={}", parameter(address, "state"));
    let other = format!("milo_auth_state={}", "a".repeat(43));
    for headers in [&[][..], &[("cookie", other.as_str())]] {
        assert_refused(&it.get(&callback, headers).await, Code::Unauthenticated);
    }
    assert!(it.pool.provider.requests().is_empty());
    assert_eq!(it.get(&callback, &[("cookie", first_cookie(&started))]).await.status, 302);
}

#[tokio::test]
async fn a_local_token_becomes_a_session_of_twelve_hours() {
    let Some(it) = Fixture::new(Mode::Local).await else { return };
    let signed = it.send(Method::POST, "/api/session", JSON, &sign_in_body()).await;
    let stored = it.store.require(&Ctx::background(), Kind::Users, "admin").await.unwrap();
    let user = obj! { "user" => stored }.to_json();
    assert_answer(&signed, 200, &user);
    assert_eq!(signed.cookies.len(), 1);
    let cookie = &signed.cookies[0];
    assert!(cookie.ends_with("; Max-Age=43200; Path=/; HttpOnly; SameSite=Strict"), "{cookie}");
    assert!(!cookie.contains(ADMIN_TOKEN));

    let session = [("cookie", first_cookie(&signed))];
    assert_answer(&it.get("/api/session", &session).await, 200, &user);
    it.clock.advance(12 * HOUR - 1);
    assert_answer(&it.get("/api/session", &session).await, 200, &user);
    it.clock.advance(1);
    assert_refused(&it.get("/api/session", &session).await, Code::Unauthenticated);
}

#[tokio::test]
async fn a_sign_in_states_one_token_of_at_most_8192_code_units() {
    let Some(it) = Fixture::new(Mode::Local).await else { return };
    let body = sign_in_body();
    let token = |token: &str| format!(r#"{{"token":"{token}"}}"#);
    let (json, invalid) = ("application/json", Code::InvalidInput);
    let sessions = it.table.state().await.tokens;
    for (content_type, body, code) in [
        (Some("application/octet-stream"), body.clone(), invalid),
        (None, body.clone(), invalid),
        (Some(""), body.clone(), invalid),
        (Some(json), String::new(), invalid),
        (Some(json), "{bad".to_owned(), invalid),
        (Some(json), "null".to_owned(), invalid),
        (Some(json), r#"{"token":"x","admin":true}"#.to_owned(), invalid),
        (Some(json), r#"["x"]"#.to_owned(), invalid),
        (Some(json), token(""), invalid),
        (Some(json), token(&"a".repeat(8193)), invalid),
        (Some(json), token(&"\u{1f600}".repeat(4097)), invalid),
        (Some(json), format!("\"{}\"", "a".repeat(BODY_LIMIT)), invalid),
        (Some(json), token(&"\u{1f600}".repeat(4096)), Code::Unauthenticated),
        (Some(json), token(r"\ud800"), Code::Unauthenticated),
        (Some(json), token("unknown"), Code::Unauthenticated),
    ] {
        let headers: Vec<_> = content_type.map(|value| ("content-type", value)).into_iter().collect();
        let answer = it.send(Method::POST, "/api/session", &headers, &body).await;
        assert_refused(&answer, code);
        assert!(answer.cookies.is_empty());
    }
    assert_eq!(it.table.state().await.tokens, sessions);
    for content_type in ["text/plain", "Application/JSON; charset=utf-8"] {
        let answer = it.send(Method::POST, "/api/session", &[("content-type", content_type)], &body).await;
        assert_eq!(answer.status, 200, "{content_type}");
    }
}

#[tokio::test]
async fn a_local_token_signs_nobody_in_where_it_is_turned_off() {
    let Some(cognito) = Fixture::new(Mode::Cognito).await else { return };
    let sessions = cognito.table.state().await.tokens;
    let answer = cognito.send(Method::POST, "/api/session", JSON, &sign_in_body()).await;
    assert_refused(&answer, Code::Forbidden);
    // Also before the input is looked at.
    assert_refused(&cognito.send(Method::POST, "/api/session", JSON, "{bad").await, Code::Forbidden);
    assert_eq!(cognito.table.state().await.tokens, sessions);

    let Some(mut it) = Fixture::new(Mode::Local).await else { return };
    let options = access::Options { local_login_disabled: true, ..access::Options::new(it.store.clone()) };
    it.app = httpapp::App::new(httpapp::Options::default());
    access::register(&mut it.app, &std::sync::Arc::new(access::Access::new(options)));
    let answer = it.send(Method::POST, "/api/session", JSON, &sign_in_body()).await;
    assert_refused(&answer, Code::Forbidden);
}

#[tokio::test]
async fn a_request_is_authenticated_by_a_bearer_token_or_else_the_session_cookie() {
    let Some(it) = Fixture::new(Mode::Local).await else { return };
    let bearer = |token: &str| ("authorization", format!("Bearer {token}"));
    let cookie = |cookie: &str| ("cookie", cookie.to_owned());
    let admin = cookie(&format!("milo_session={ADMIN_TOKEN}"));
    let (lower, basic) = (format!("bearer {ADMIN_TOKEN}"), format!("Basic {ADMIN_TOKEN}"));
    for (headers, status) in [
        (vec![bearer(ADMIN_TOKEN)], 200),
        (vec![admin.clone()], 200),
        (vec![cookie("other=1; milo_session=test%2Dadmin-token; milo_session=second")], 200),
        (vec![], 401),
        (vec![("authorization", lower)], 401),
        (vec![cookie(&format!("milo_session=\"{ADMIN_TOKEN}\""))], 401),
        (vec![cookie("milo_session=")], 401),
        (vec![bearer("")], 401),
        // A wrong bearer token is not made good by the cookie.
        (vec![bearer("wrong"), admin.clone()], 401),
        (vec![("authorization", basic), cookie("milo_session=nothing")], 401),
    ] {
        let headers: Vec<_> = headers.iter().map(|(name, value)| (*name, value.as_str())).collect();
        let answer = it.get("/api/session", &headers).await;
        assert_eq!(answer.status, status, "{headers:?}");
        if status == 401 {
            assert_refused(&answer, Code::Unauthenticated);
        }
    }
}

#[tokio::test]
async fn a_session_of_a_disabled_user_or_of_the_agent_authenticates_nobody() {
    let Some(it) = Fixture::new(Mode::Local).await else { return };
    add_user(&it.store, "agent", obj! { "operator" => true, "agent" => true }, "agent-session").await;
    add_user(&it.store, "person", obj! {}, "person-session").await;
    let agent = [("authorization", "Bearer agent-session")];
    let person = [("authorization", "Bearer person-session")];
    assert_refused(&it.get("/api/session", &agent).await, Code::Unauthenticated);
    assert_eq!(it.get("/api/session", &person).await.status, 200);
    let user = it.store.require(&Ctx::background(), Kind::Users, "person").await.unwrap().object().unwrap();
    put(&it.store, Kind::Users, user.with("enabled", false)).await;
    assert_refused(&it.get("/api/session", &person).await, Code::Unauthenticated);
    let body = r#"{"token":"person-session"}"#;
    assert_refused(&it.send(Method::POST, "/api/session", JSON, body).await, Code::Unauthenticated);
}

#[tokio::test]
async fn signing_out_ends_the_session_of_the_cookie_alone() {
    let Some(it) = Fixture::new(Mode::Local).await else { return };
    let first = it.send(Method::POST, "/api/session", JSON, &sign_in_body()).await;
    let second = it.send(Method::POST, "/api/session", JSON, &sign_in_body()).await;
    let session = [("cookie", first_cookie(&first)), ("origin", WEB_ORIGIN)];
    let ended = it.send(Method::DELETE, "/api/session", &session, "").await;
    assert_answer(&ended, 200, r#"{"ok":true}"#);
    let cleared = "milo_session=; Max-Age=0; Path=/; Expires=Thu, 01 Jan 1970 00:00:00 GMT; SameSite=Lax";
    assert_eq!(ended.cookies, [cleared]);
    assert_refused(&it.get("/api/session", &session).await, Code::Unauthenticated);
    assert_eq!(it.get("/api/session", &[("cookie", first_cookie(&second))]).await.status, 200);
    let nobody = it.send(Method::DELETE, "/api/session", &[("content-type", "text/plain")], "x").await;
    assert_answer(&nobody, 200, r#"{"ok":true}"#);
}

#[tokio::test]
async fn only_an_operator_reads_who_signed_in() {
    let Some(it) = Fixture::new(Mode::Local).await else { return };
    let bearer = format!("Bearer {ADMIN_TOKEN}");
    let stored = it.store.list(&Ctx::background(), Kind::Users, Some(INSTALLATION)).await.unwrap();
    let users = it.get("/api/users", &[("authorization", &bearer)]).await;
    assert_answer(&users, 200, &obj! { "users" => stored }.to_json());
    add_user(&it.store, "person", obj! {}, "person-token").await;
    assert_refused(&it.get("/api/users", &[("authorization", "Bearer person-token")]).await, Code::Forbidden);
    assert_refused(&it.get("/api/users", &[]).await, Code::Unauthenticated);
}

#[tokio::test]
async fn an_unsafe_request_of_another_site_changes_nothing() {
    let Some(it) = Fixture::new(Mode::Local).await else { return };
    let signed = it.send(Method::POST, "/api/session", JSON, &sign_in_body()).await;
    let cookie = first_cookie(&signed);
    let evil = ("origin", "https://evil.example");
    let before = it.table.everything().await;
    for (method, url, body) in [
        (Method::DELETE, "/api/session", String::new()),
        (Method::POST, "/api/session", sign_in_body()),
        (Method::POST, "/api/session", " ".repeat(BODY_LIMIT + 1)),
        (Method::POST, "/api/hooks/x", String::new()),
    ] {
        let headers = [evil, ("cookie", cookie), ("content-type", "application/json")];
        assert_refused(&it.send(method, url, &headers, &body).await, Code::Forbidden);
    }
    assert_eq!(it.table.everything().await, before);
    // A read is not a change; its answer stays out of the other site's reach.
    let read = it.get("/api/session", &[evil, ("cookie", cookie)]).await;
    assert_eq!(read.status, 200);
    assert_guarded(&read);
}

#[tokio::test]
async fn a_path_that_is_no_route_is_not_found() {
    let Some(it) = Fixture::new(Mode::Local).await else { return };
    for (method, url) in [
        (Method::POST, "/api/hooks/x"),
        (Method::GET, "/api/nothing?x=1"),
        (Method::PUT, "/api/session"),
        (Method::GET, "/api/session/"),
    ] {
        let expected =
            format!(r#"{{"message":"Route {method}:{url} not found","error":"Not Found","statusCode":404}}"#);
        assert_answer(&it.send(method, url, &[], "").await, 404, &expected);
    }
    let bearer = format!("Bearer {ADMIN_TOKEN}");
    assert_eq!(it.get("/api/%73ession", &[("authorization", &bearer)]).await.status, 200);
    let bad = it.get("/api/%zz", &[]).await;
    let expected = r#"{"error":"Bad Request","code":"FST_ERR_BAD_URL","message":"'/api/%zz' is not a valid url component","statusCode":400}"#;
    assert_eq!((bad.status, &bad.body[..]), (400, expected.as_bytes()));
}
