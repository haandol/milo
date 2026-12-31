//! The browser login: a flow is used once, before its code is exchanged, and only a verified ID token becomes a user and a
//! session, together or not at all.

use std::sync::{Arc, Mutex};

use access::auth::{Agent, Identity, LoginStart, Options, Session};
use apitest::{answer, json};
use base::{Result, err};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::Bytes;
use ctx::Ctx;
use domain::Code;
use http::{Request, Response, StatusCode};
use httpc::{Body, Client};
use jsjson::{JsStr, Object, Value, arr, obj};
use sha2::{Digest, Sha256};
use store::{Kind, Store};
use storetest::Table;

use crate::faults::Faults;
use crate::support::*;

/// A user pool, a clock and a store the identities of a test share.
struct SignIn {
    table: Table,
    store: Arc<Store>,
    faults: Arc<Faults>,
    pool: Pool,
    clock: Clock,
}

impl SignIn {
    /// None without a local DynamoDB.
    async fn new() -> Option<SignIn> {
        let table = Table::create().await?;
        let (store, faults) = Faults::store(&table);
        Some(SignIn { table, store, faults, pool: Pool::new(), clock: Clock::new() })
    }

    fn options(&self) -> Options {
        identity_options(&self.store, &self.pool, &self.clock)
    }

    /// The identity of an installation with these operators.
    fn identity(&self, operators: &[&str]) -> Identity {
        let operator_subjects = operators.iter().map(|subject| subject.to_string()).collect();
        Identity::new(Options { operator_subjects, ..self.options() }).unwrap()
    }

    /// Begins a login, for whose code the pool then issues its token.
    async fn begin(&self, identity: &Identity) -> LoginStart {
        let login = identity.begin(&Ctx::background()).await.unwrap();
        self.pool.expect(&login.url);
        login
    }

    async fn log_in(&self, identity: &Identity) -> Result<Session> {
        let login = self.begin(identity).await;
        finish(identity, &login).await
    }

    async fn list(&self, kind: Kind) -> Vec<Object> {
        let listed = self.store.list(&Ctx::background(), kind, Some("installation")).await.unwrap();
        listed.iter().map(|record| record.object().unwrap()).collect()
    }

    /// Whether the one login that began was used.
    async fn is_used(&self) -> bool {
        let [flow] = &self.list(Kind::AuthFlows).await[..] else { panic!("one login") };
        flow.bool("consumed").unwrap()
    }

    async fn authenticated(&self, session: &Session, at: i64) -> Option<String> {
        let user = self.store.authenticate(&Ctx::background(), &session.token, at).await.unwrap();
        user.map(|user| user.object().unwrap().to_json())
    }

    fn exchanges(&self) -> usize {
        self.pool.provider.requests_to(TOKEN_URL).len()
    }
}

/// Comes back from the managed login with a code and the browser's own cookie.
async fn finish(identity: &Identity, login: &LoginStart) -> Result<Session> {
    identity.complete(&Ctx::background(), "code", &login.state, &login.state).await
}

fn is_opaque(text: &str) -> bool {
    URL_SAFE_NO_PAD.decode(text).is_ok_and(|bytes| bytes.len() == 32)
}

#[tokio::test]
async fn a_login_keeps_its_verifier_and_nonce_sealed_and_publishes_only_the_challenge() {
    let Some(it) = SignIn::new().await else { return };
    let login = it.begin(&it.identity(&[])).await;

    let [flow] = &it.list(Kind::AuthFlows).await[..] else { panic!("one login") };
    let sealed = it.store.secret(&Ctx::background(), "installation", &flow.text("id")).await.unwrap();
    let (verifier, nonce) = (sealed.token, sealed.webhook_secret.unwrap());
    assert!([&login.state, &verifier, &nonce].into_iter().all(|value| is_opaque(value)));
    assert!(login.state != verifier && verifier != nonce && nonce != login.state);
    assert_eq!(flow.bool("consumed"), Some(false));
    assert_eq!(flow.number("expiresAt"), Some((NOW + 600_000) as f64));

    assert!(login.url.starts_with(&format!("{DOMAIN}/oauth2/authorize?")));
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(&verifier));
    let address = uri::parse(&login.url).unwrap();
    let asked = address.query();
    let mut asked: Vec<_> = asked.iter().collect();
    asked.sort();
    assert_eq!(
        asked,
        [
            ("client_id", BROWSER_CLIENT),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("nonce", &nonce),
            ("redirect_uri", "https://milo.example.test/api/auth/callback"),
            ("response_type", "code"),
            ("scope", "openid email"),
            ("state", &login.state),
        ]
    );
    assert!(!login.url.contains(&verifier));
    let everything = it.table.everything().await;
    assert!(!everything.contains(&verifier) && !everything.contains(&nonce) && !everything.contains(&login.state));
    assert!(it.pool.provider.requests().is_empty());
}

/// The provider's tokens end with the login: neither the user nor any record holds them.
#[tokio::test]
async fn a_finished_login_is_a_user_and_a_session_that_ends_with_the_id_token() {
    let Some(it) = SignIn::new().await else { return };
    // The pool, looking at the login when it is asked to exchange its code.
    let used = Arc::new(Mutex::new(None));
    let (provider, store, seen) = (it.pool.provider.clone(), it.store.clone(), used.clone());
    let client = move |request: Request<Bytes>| {
        let (provider, store, seen) = (provider.clone(), store.clone(), seen.clone());
        async move {
            if request.uri() == TOKEN_URL {
                let flows = store.list(&Ctx::background(), Kind::AuthFlows, None).await.unwrap();
                let flow = flows[0].object().unwrap();
                *seen.lock().unwrap() = Some((flow.bool("consumed"), flow.number("revision")));
            }
            provider.send(request).await
        }
    };
    let identity = Identity::new(Options { client: Arc::new(client), ..it.options() }).unwrap();
    let login = it.begin(&identity).await;
    let session =
        identity.complete(&Ctx::background(), "code=&+literal", &login.state, &login.state).await.unwrap();

    assert_eq!(*used.lock().unwrap(), Some((Some(true), Some(2.0))));
    let user = &session.user;
    assert_eq!(
        (user.text("projectId"), user.text("name")),
        ("installation".into(), "verified@example.test".into())
    );
    assert_eq!((user.bool("operator"), user.bool("enabled")), (Some(false), Some(true)));
    assert_eq!(user.text("id"), access::auth::user_id(ISSUER, JsStr::new("subject-one")));
    assert!(is_opaque(&session.token));
    assert_eq!(session.expires_at, NOW + HOUR);
    assert_eq!(it.authenticated(&session, NOW).await, Some(user.to_json()));
    assert_eq!(it.authenticated(&session, session.expires_at - 1).await, Some(user.to_json()));
    assert_eq!(it.authenticated(&session, session.expires_at).await, None);

    let [exchange] = &it.pool.provider.requests_to(TOKEN_URL)[..] else { panic!("one exchange") };
    assert_eq!(exchange.method(), "POST");
    assert_eq!(exchange.headers()["content-type"], "application/x-www-form-urlencoded");
    assert_eq!(exchange.headers()["accept"], "application/json");
    assert!(!exchange.headers().contains_key("authorization"));
    let id = it.list(Kind::AuthFlows).await[0].text("id");
    let verifier = it.store.secret(&Ctx::background(), "installation", &id).await.unwrap().token;
    let form = uri::parse_query(std::str::from_utf8(exchange.body()).unwrap()).unwrap();
    let mut form: Vec<_> = form.iter().collect();
    form.sort();
    assert_eq!(
        form,
        [
            ("client_id", BROWSER_CLIENT),
            ("code", "code=&+literal"),
            ("code_verifier", &verifier),
            ("grant_type", "authorization_code"),
            ("redirect_uri", "https://milo.example.test/api/auth/callback"),
        ]
    );
    assert_eq!(it.pool.provider.requests_to(KEYS_URL).len(), 1);
    let everything = it.table.everything().await;
    for token in [&issue(&it.pool.login.lock().unwrap()), "sentinel", session.token.as_str()] {
        assert!(!everything.contains(token));
    }
    assert!(people(&it.table).await.documents.iter().all(|document| document.kind == "users"));
}

#[tokio::test]
async fn a_session_lasts_twelve_hours_at_most() {
    let Some(it) = SignIn::new().await else { return };
    it.pool.claim("exp", (NOW + 24 * HOUR) / 1000);
    let session = it.log_in(&it.identity(&[])).await.unwrap();
    assert_eq!(session.expires_at, NOW + 12 * HOUR);
}

#[tokio::test]
async fn a_callback_this_browser_did_not_begin_is_refused_before_anything_is_exchanged() {
    let Some(it) = SignIn::new().await else { return };
    let identity = it.identity(&[]);
    let login = it.begin(&identity).await;
    let before = it.table.state().await;
    let state = login.state.as_str();
    let (unknown, line) = ("a".repeat(43), format!("{state}\n"));
    let long = "c".repeat(8193);
    for (what, code, state, cookie) in [
        ("no cookie", "code", state, ""),
        ("another cookie", "code", state, unknown.as_str()),
        ("a malformed state", "code", &line, state),
        ("a malformed cookie", "code", state, &line),
        ("a malformed state in both", "code", &line, &line),
        ("nothing in both", "code", "", ""),
        ("a login nobody began", "code", &unknown, &unknown),
        ("no code", "", state, state),
        ("a long code", &long, state, state),
    ] {
        let refused = identity.complete(&Ctx::background(), code, state, cookie).await;
        assert_eq!(refusal(refused), Code::Unauthenticated, "{what}");
    }
    it.clock.advance(600_000);
    assert_eq!(refusal(finish(&identity, &login).await), Code::Unauthenticated);
    assert_eq!(it.table.state().await, before);
    assert!(it.pool.provider.requests().is_empty());
}

/// The login belongs to the pool, the client and the address it began with.
#[tokio::test]
async fn a_login_of_another_configuration_is_unknown() {
    let Some(it) = SignIn::new().await else { return };
    let login = it.begin(&it.identity(&[])).await;
    for change in [
        |options: &mut Options| options.client_id = "another-client".to_owned(),
        |options: &mut Options| options.issuer = format!("{ISSUER}2"),
        |options: &mut Options| options.domain = "https://other.example.test".to_owned(),
        |options: &mut Options| options.public_url = "https://other.example.test".to_owned(),
    ] {
        let mut options = it.options();
        change(&mut options);
        let refused = finish(&Identity::new(options).unwrap(), &login).await;
        assert_eq!(refusal(refused), Code::Unauthenticated);
    }
    assert!(!it.is_used().await && it.pool.provider.requests().is_empty());
}

#[tokio::test]
async fn of_two_callbacks_at_the_same_time_one_signs_in_and_a_later_one_is_refused() {
    let Some(it) = SignIn::new().await else { return };
    let one = it.identity(&[]);
    // Another process of the same installation.
    let store = apitest::store(&it.table);
    let two = Identity::new(identity_options(&store, &it.pool, &it.clock)).unwrap();
    let login = it.begin(&one).await;
    let (first, second) = tokio::join!(finish(&one, &login), finish(&two, &login));
    let refused = match (first, second) {
        (Ok(_), refused) | (refused, Ok(_)) => refused,
        _ => panic!("neither signed in"),
    };
    assert_eq!(refusal(refused), Code::Unauthenticated);
    assert_eq!(refusal(finish(&one, &login).await), Code::Unauthenticated);
    assert_eq!((it.exchanges(), it.table.state().await.tokens.len()), (1, 1));
}

#[tokio::test]
async fn an_id_token_that_does_not_name_a_verified_person_of_this_login_changes_nobody() {
    let Some(it) = SignIn::new().await else { return };
    let identity = it.identity(&[]);
    let before = people(&it.table).await;
    let claims = [
        ("iss", Value::from(format!("{ISSUER}-other"))),
        ("aud", Value::from("other-client")),
        ("aud", Value::from(AGENT_CLIENT)),
        ("aud", arr![BROWSER_CLIENT]),
        ("token_use", Value::from("access")),
        ("token_use", Value::Undefined),
        ("nonce", Value::from("x".repeat(43))),
        ("nonce", Value::from("")),
        ("nonce", Value::Undefined),
        ("exp", Value::from(NOW / 1000)),
        ("exp", Value::from(NOW as f64 / 1000.0 + 0.5)),
        ("exp", Value::from(1e300)),
        ("exp", Value::Undefined),
        ("sub", Value::Undefined),
        ("sub", Value::from("")),
        ("sub", Value::from("s".repeat(201))),
        ("sub", Value::from(1)),
        ("email", Value::from("not-an-email")),
        ("email", Value::from("a@example.test\n")),
        ("email", Value::from(format!("{}@example.test", "a".repeat(320)))),
        ("email", Value::Undefined),
        ("email_verified", Value::from(false)),
        ("email_verified", Value::from("true")),
        ("email_verified", Value::Undefined),
    ];
    let count = claims.len();
    for (name, value) in claims {
        it.pool.login.lock().unwrap().claims = obj! { name => value.clone() };
        assert_eq!(refusal(it.log_in(&identity).await), Code::Unauthenticated, "{name} {value:?}");
    }
    assert_eq!(people(&it.table).await, before);
    assert_eq!(it.exchanges(), count);
    assert!(it.list(Kind::AuthFlows).await.iter().all(|flow| flow.bool("consumed") == Some(true)));
}

#[tokio::test]
async fn an_id_token_another_key_or_algorithm_signed_signs_nobody_in() {
    let Some(it) = SignIn::new().await else { return };
    let identity = it.identity(&[]);
    it.pool.login.lock().unwrap().keys = &OTHER_KEYS;
    assert_eq!(refusal(it.log_in(&identity).await), Code::Unauthenticated);
    {
        let mut login = it.pool.login.lock().unwrap();
        login.keys = &KEYS;
        login.header = header().with("alg", "HS256");
    }
    assert_eq!(refusal(it.log_in(&identity).await), Code::Unauthenticated);
    assert_eq!(people(&it.table).await, Default::default());
}

#[tokio::test]
async fn what_a_token_claims_beside_who_it_is_gives_no_authority() {
    let Some(it) = SignIn::new().await else { return };
    let identity = it.identity(&[]);
    let first = it.log_in(&identity).await.unwrap().user;
    let membership = obj! {
        "id" => "existing-membership", "projectId" => "existing-project", "userId" => first.text("id"),
        "role" => "admin", "revision" => 0, "createdAt" => NOW, "updatedAt" => NOW,
    };
    put(&it.store, Kind::Memberships, membership).await;
    let memberships = |state: storetest::State| {
        state.documents.into_iter().filter(|document| document.kind == "memberships").collect::<Vec<_>>()
    };
    let before = memberships(it.table.state().await);

    it.pool.login.lock().unwrap().claims = obj! {
        "sub" => "subject-two", "cognito:groups" => arr!["admin"], "operator" => true, "role" => "admin",
        "userId" => first.text("id"), "projectId" => "existing-project",
    };
    let second = it.log_in(&identity).await.unwrap().user;
    // The same email address does not make them one.
    assert!(second.text("id") != first.text("id") && second.text("name") == first.text("name"));
    assert_eq!((second.bool("operator"), second.text("projectId")), (Some(false), "installation".into()));
    assert_eq!(it.list(Kind::Users).await.len(), 2);
    assert_eq!(memberships(it.table.state().await), before);

    it.pool.claim("sub", "subject-one");
    assert_eq!(it.log_in(&identity).await.unwrap().user.text("id"), first.text("id"));
}

#[tokio::test]
async fn the_configured_subjects_are_the_operators_at_each_sign_in_and_nothing_else_of_a_user_changes() {
    let Some(it) = SignIn::new().await else { return };
    let user = it.log_in(&it.identity(&["subject-one"])).await.unwrap().user;
    assert_eq!(user.bool("operator"), Some(true));
    let saved = put(&it.store, Kind::Users, user.with("name", "Local display name")).await;
    it.clock.advance(1000);
    it.pool.claim("cognito:groups", arr!["admin"]);
    let next = it.log_in(&it.identity(&[])).await.unwrap().user;
    let expected = saved.with("operator", false).with("updatedAt", NOW + 1000).with("revision", 3);
    assert_eq!(next.to_json(), expected.to_json());
    // Nothing is written for a user who stays the same.
    let before = people(&it.table).await;
    it.log_in(&it.identity(&[])).await.unwrap();
    assert_eq!(people(&it.table).await.revisions, before.revisions);
}

#[tokio::test]
async fn a_disabled_user_stays_disabled_and_gets_no_session() {
    let Some(it) = SignIn::new().await else { return };
    let user = it.log_in(&it.identity(&["subject-one"])).await.unwrap().user;
    put(&it.store, Kind::Users, user.with("enabled", false)).await;
    let before = people(&it.table).await;
    // Not even the operator status it lost is written.
    assert_eq!(refusal(it.log_in(&it.identity(&[])).await), Code::Unauthenticated);
    assert_eq!(people(&it.table).await, before);
}

#[tokio::test]
async fn a_user_whose_later_token_has_no_verified_email_keeps_its_status_and_sessions() {
    let Some(it) = SignIn::new().await else { return };
    it.log_in(&it.identity(&["subject-one"])).await.unwrap();
    let before = people(&it.table).await;
    it.pool.claim("email_verified", false);
    assert_eq!(refusal(it.log_in(&it.identity(&[])).await), Code::Unauthenticated);
    assert_eq!(people(&it.table).await, before);
}

#[tokio::test]
async fn the_same_subject_of_another_pool_is_another_person() {
    let Some(it) = SignIn::new().await else { return };
    let first = it.log_in(&it.identity(&[])).await.unwrap().user;
    let (issuer, domain) = (format!("{ISSUER}Second"), "https://second.example.test");
    let login = it.pool.login.clone();
    it.pool
        .provider
        .reply(&format!("{issuer}/.well-known/jwks.json"), |_| Ok(json(obj! { "keys" => arr![KEYS.jwk()] })));
    it.pool.provider.reply(&format!("{domain}/oauth2/token"), move |_| {
        Ok(json(obj! { "id_token" => issue(&login.lock().unwrap()) }))
    });
    it.pool.claim("iss", issuer.as_str());
    let options = Options { issuer, domain: domain.to_owned(), ..it.options() };
    let second = it.log_in(&Identity::new(options).unwrap()).await.unwrap().user;
    assert!(second.text("id") != first.text("id") && second.text("name") == first.text("name"));
    assert_eq!(it.list(Kind::Users).await.len(), 2);
}

/// A body that never ends, which tells when it is given up.
struct Endless(Arc<Mutex<bool>>);

impl Drop for Endless {
    fn drop(&mut self) {
        *self.0.lock().unwrap() = true;
    }
}

impl http_body::Body for Endless {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Bytes>, Self::Error>>> {
        std::task::Poll::Ready(Some(Ok(http_body::Frame::data(Bytes::from_static(&[b' '; 4096])))))
    }
}

/// The code may have been used, so it is not sent again: the person begins anew.
#[tokio::test]
async fn a_failure_of_the_provider_ends_the_login_without_a_second_exchange() {
    type Reply = Box<dyn Fn() -> Result<Response<Body>, httpc::Error> + Send + Sync>;
    let given_up = Arc::new(Mutex::new(false));
    let dropped = given_up.clone();
    let provider_error = || obj! { "error" => "provider-sentinel", "id_token" => "sentinel" };
    let with_status = move |status: StatusCode| -> Reply {
        Box::new(move || {
            let mut answer = json(provider_error());
            *answer.status_mut() = status;
            Ok(answer)
        })
    };
    let failures: Vec<(&str, Reply, Code)> = vec![
        ("no answer", Box::new(|| Err(httpc::Error::unanswered(err!("sentinel")))), Code::ProviderUnavailable),
        (
            "a redirect",
            Box::new(|| {
                let mut answer = answer(302, "", "");
                answer
                    .headers_mut()
                    .insert("location", http::HeaderValue::from_static("https://other.example.test"));
                Ok(answer)
            }),
            Code::ProviderUnavailable,
        ),
        ("its own failure", with_status(StatusCode::SERVICE_UNAVAILABLE), Code::ProviderUnavailable),
        ("no JSON", Box::new(|| Ok(answer(200, "application/json", "sentinel"))), Code::ProviderUnavailable),
        ("no object", Box::new(|| Ok(json("sentinel"))), Code::ProviderUnavailable),
        ("no ID token", Box::new(|| Ok(json(obj! { "access_token" => "sentinel" }))), Code::ProviderUnavailable),
        ("an empty ID token", Box::new(|| Ok(json(obj! { "id_token" => "" }))), Code::ProviderUnavailable),
        (
            "a length past the limit",
            Box::new(|| {
                let mut answer = json(obj! { "id_token" => "sentinel" });
                answer.headers_mut().insert("content-length", 131_072.into());
                Ok(answer)
            }),
            Code::ProviderUnavailable,
        ),
        (
            "an endless body",
            Box::new(move || {
                let body = Body::new(Endless(dropped.clone()));
                Ok(Response::builder().header("content-type", "application/json").body(body).unwrap())
            }),
            Code::ProviderUnavailable,
        ),
        ("an invalid code", with_status(StatusCode::BAD_REQUEST), Code::Unauthenticated),
        ("an unknown client", with_status(StatusCode::UNAUTHORIZED), Code::Unauthenticated),
        ("a forbidden code", with_status(StatusCode::FORBIDDEN), Code::Unauthenticated),
    ];
    let Some(it) = SignIn::new().await else { return };
    let identity = it.identity(&[]);
    for (at, (what, reply, code)) in failures.into_iter().enumerate() {
        it.pool.provider.reply(TOKEN_URL, move |_| reply());
        let login = it.begin(&identity).await;
        assert_eq!(refusal(finish(&identity, &login).await), code, "{what}");
        assert_eq!(refusal(finish(&identity, &login).await), Code::Unauthenticated, "{what}");
        assert_eq!(it.exchanges(), at + 1, "{what}");
    }
    assert!(*given_up.lock().unwrap());
    assert_eq!(people(&it.table).await, Default::default());
    assert!(it.list(Kind::AuthFlows).await.iter().all(|flow| flow.bool("consumed") == Some(true)));
    // The redirect was not followed and no key was read for what was no token.
    assert!(it.pool.provider.requests().iter().all(|request| request.uri() == TOKEN_URL));
}

/// The person's sign-in is not refused: nobody could look at it.
#[tokio::test]
async fn a_provider_whose_keys_cannot_be_read_signs_nobody_in_and_refuses_nobody() {
    let Some(it) = SignIn::new().await else { return };
    let identity = it.identity(&[]);
    it.pool.provider.reply(KEYS_URL, |_| Err(httpc::Error::unanswered(err!("sentinel"))));
    let login = it.begin(&identity).await;
    assert_eq!(refusal(finish(&identity, &login).await), Code::ProviderUnavailable);
    it.pool.provider.reply(KEYS_URL, |_| Ok(answer(503, "text/plain", "sentinel")));
    assert_eq!(refusal(it.log_in(&identity).await), Code::ProviderUnavailable);
    assert_eq!(people(&it.table).await, Default::default());
    // The flow was used up all the same.
    assert_eq!(refusal(finish(&identity, &login).await), Code::Unauthenticated);
    assert_eq!(it.exchanges(), 2);
}

#[tokio::test]
async fn a_token_that_ends_while_the_keys_are_read_signs_nobody_in() {
    let Some(it) = SignIn::new().await else { return };
    it.pool.claim("exp", NOW / 1000 + 1);
    let clock = it.clock.clone();
    it.pool.provider.reply(KEYS_URL, move |_| {
        clock.advance(2000);
        Ok(json(obj! { "keys" => arr![KEYS.jwk()] }))
    });
    assert_eq!(refusal(it.log_in(&it.identity(&[])).await), Code::Unauthenticated);
    assert_eq!(people(&it.table).await, Default::default());
}

#[tokio::test]
async fn a_session_that_cannot_be_written_takes_the_changes_of_its_user_with_it() {
    let Some(it) = SignIn::new().await else { return };
    let operator = it.identity(&["subject-one"]);
    let login = it.begin(&operator).await;
    it.faults.fail_next("token#");
    assert_eq!(refusal(finish(&operator, &login).await), Code::InternalError);
    assert!(it.faults.failed() && it.is_used().await);
    assert_eq!(people(&it.table).await, Default::default());

    it.log_in(&operator).await.unwrap();
    let before = people(&it.table).await;
    let nobody = it.identity(&[]);
    let login = it.begin(&nobody).await;
    it.faults.fail_next("token#");
    assert_eq!(refusal(finish(&nobody, &login).await), Code::InternalError);
    assert!(it.faults.failed());
    assert_eq!(people(&it.table).await, before);
}

#[tokio::test]
async fn a_login_that_cannot_be_recorded_leaves_no_secret() {
    let Some(it) = SignIn::new().await else { return };
    it.faults.fail_next("rev#authFlows");
    assert_eq!(refusal(it.identity(&[]).begin(&Ctx::background()).await), Code::InternalError);
    assert!(it.faults.failed());
    assert_eq!(it.table.state().await, Default::default());
    assert!(it.pool.provider.requests().is_empty());
}

#[tokio::test]
async fn a_configuration_that_cannot_be_used_is_not_ready() {
    let Some(it) = SignIn::new().await else { return };
    let agent =
        |client: &str, subject: &str| Some(Agent { client_id: client.to_owned(), subject: subject.to_owned() });
    let changes: Vec<(&str, Box<dyn Fn(&mut Options)>)> = vec![
        ("an issuer over http", Box::new(|options| options.issuer = "http://pool.example.test/pool".into())),
        ("an issuer without a path", Box::new(|options| options.issuer = "https://pool.example.test/".into())),
        ("no issuer", Box::new(|options| options.issuer = String::new())),
        ("a domain with a path", Box::new(|options| options.domain = format!("{DOMAIN}/path"))),
        ("a domain with a fragment", Box::new(|options| options.domain = format!("{DOMAIN}#x"))),
        ("credentials", Box::new(|options| options.domain = "https://user:pass@d.example.test".into())),
        ("a public address with a query", Box::new(|options| options.public_url = format!("{PUBLIC_URL}/?x=1"))),
        ("no client", Box::new(|options| options.client_id = String::new())),
        ("a long client", Box::new(|options| options.client_id = "c".repeat(257))),
        ("an empty operator", Box::new(|options| options.operator_subjects = vec![String::new()])),
        ("a long operator", Box::new(|options| options.operator_subjects = vec!["s".repeat(201)])),
        ("an agent of the browser's client", Box::new(move |options| options.agent = agent(BROWSER_CLIENT, "s"))),
        ("an agent without a client", Box::new(move |options| options.agent = agent("", "s"))),
        ("an agent without a subject", Box::new(move |options| options.agent = agent(AGENT_CLIENT, ""))),
    ];
    for (what, change) in changes {
        let mut options = it.options();
        change(&mut options);
        assert_eq!(refusal(Identity::new(options)), Code::NotReady, "{what}");
    }
}

/// The addresses are compared with what the pool states and what the browser was told, so each has one form.
#[tokio::test]
async fn the_configured_addresses_are_read_in_their_plain_form() {
    let Some(it) = SignIn::new().await else { return };
    let identity = Identity::new(Options {
        issuer: format!("{ISSUER}/").replace("https://cognito", "HTTPS://Cognito"),
        domain: "https://Sign-In.example.test:443/".to_owned(),
        public_url: "https://milo.example.test:443/console".to_owned(),
        ..it.options()
    });
    it.log_in(&identity.unwrap()).await.unwrap();
}
