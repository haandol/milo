//! The user pool, the clock and the application the tests share.

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use access::auth::{Agent, Identity};
use access::{Access, auth, register};
use apitest::{IdentityProvider, Keys, json};
use base::Result;
use ctx::Ctx;
use domain::{Code, Failure};
use httpapp::{Answer, App, Method, Request};
use jsjson::{Object, Raw, arr, obj};
use store::{Kind, Store, atomic};
use storetest::{State, Table};

pub const ISSUER: &str = "https://cognito-idp.eu-west-9.example.test/pool";
pub const KEYS_URL: &str = "https://cognito-idp.eu-west-9.example.test/pool/.well-known/jwks.json";
pub const DOMAIN: &str = "https://sign-in.example.test";
pub const TOKEN_URL: &str = "https://sign-in.example.test/oauth2/token";
pub const PUBLIC_URL: &str = "https://milo.example.test";
pub const BROWSER_CLIENT: &str = "browser-client";
pub const AGENT_CLIENT: &str = "agent-client";
pub const AGENT_SUBJECT: &str = "agent-subject";
pub const WEB_ORIGIN: &str = "http://127.0.0.1:4312";
pub const ADMIN_TOKEN: &str = "test-admin-token";

/// The time every test begins at, a whole second in milliseconds.
pub const NOW: i64 = 1_793_664_000_000;
pub const HOUR: i64 = 60 * 60 * 1000;

pub static KEYS: LazyLock<Keys> = LazyLock::new(|| Keys::new("test-key"));
/// Another pair under the same name.
pub static OTHER_KEYS: LazyLock<Keys> = LazyLock::new(|| Keys::new("test-key"));

/// The header of a token the pool issues.
pub fn header() -> Object {
    obj! { "alg" => "RS256", "kid" => "test-key" }
}

/// A clock that stands still until it is moved.
#[derive(Clone)]
pub struct Clock(Arc<AtomicI64>);

impl Clock {
    pub fn new() -> Clock {
        Clock(Arc::new(AtomicI64::new(NOW)))
    }

    pub fn advance(&self, milliseconds: i64) {
        self.0.fetch_add(milliseconds, Ordering::Relaxed);
    }

    pub fn reader(&self) -> Arc<dyn Fn() -> i64 + Send + Sync> {
        let clock = self.clone();
        Arc::new(move || clock.0.load(Ordering::Relaxed))
    }
}

/// What the pool issues for the code of the next login.
pub struct Login {
    pub nonce: String,
    /// The claims beside the usual ones, or in their place; an undefined one is left out.
    pub claims: Object,
    pub header: Object,
    pub keys: &'static Keys,
}

/// A user pool that publishes its keys and exchanges any code for the ID token of the next login.
#[derive(Clone)]
pub struct Pool {
    pub provider: IdentityProvider,
    pub login: Arc<Mutex<Login>>,
}

impl Pool {
    pub fn new() -> Pool {
        let login = Login { nonce: String::new(), claims: Object::new(), header: header(), keys: &KEYS };
        let pool = Pool { provider: IdentityProvider::default(), login: Arc::new(Mutex::new(login)) };
        pool.provider.reply(KEYS_URL, |_| Ok(json(obj! { "keys" => arr![KEYS.jwk()] })));
        let login = pool.login.clone();
        pool.provider.reply(TOKEN_URL, move |_| {
            Ok(json(obj! {
                "id_token" => issue(&login.lock().unwrap()), "access_token" => "access-token-sentinel",
                "refresh_token" => "refresh-token-sentinel", "token_type" => "Bearer", "expires_in" => 3600,
            }))
        });
        pool
    }

    /// Lets the pool issue the token of the login that this address began.
    pub fn expect(&self, address: &str) {
        self.login.lock().unwrap().nonce = parameter(address, "nonce");
    }

    pub fn claim(&self, name: &str, value: impl Into<jsjson::Value>) {
        self.login.lock().unwrap().claims.set(name, value);
    }
}

/// The ID token of the login: of a verified person who authenticated now.
pub fn issue(login: &Login) -> String {
    let claims = obj! {
        "iss" => ISSUER, "aud" => BROWSER_CLIENT, "sub" => "subject-one", "token_use" => "id",
        "nonce" => login.nonce.as_str(), "exp" => (NOW + HOUR) / 1000, "iat" => NOW / 1000,
        "email" => "verified@example.test", "email_verified" => true,
    };
    login.keys.sign(&login.header, &with(claims, &login.claims))
}

/// A query parameter of the address.
pub fn parameter(address: &str, name: &str) -> String {
    uri::parse(address).unwrap().query().get(name).unwrap_or_default().to_owned()
}

/// The options of the pool's identity, without an agent.
pub fn identity_options(store: &Arc<Store>, pool: &Pool, clock: &Clock) -> auth::Options {
    auth::Options {
        issuer: ISSUER.to_owned(),
        client_id: BROWSER_CLIENT.to_owned(),
        domain: DOMAIN.to_owned(),
        public_url: PUBLIC_URL.to_owned(),
        now: clock.reader(),
        client: Arc::new(pool.provider.clone()),
        ..auth::Options::new(store.clone())
    }
}

pub fn installation_agent() -> Agent {
    Agent { client_id: AGENT_CLIENT.to_owned(), subject: AGENT_SUBJECT.to_owned() }
}

/// The agent's ID token with these claims beside the usual ones or in their place.
pub fn agent_token(claims: Object) -> String {
    KEYS.sign(&header(), &agent_claims(claims))
}

pub fn agent_claims(others: Object) -> Object {
    let claims = obj! {
        "iss" => ISSUER, "aud" => AGENT_CLIENT, "sub" => AGENT_SUBJECT, "token_use" => "id",
        "auth_time" => NOW / 1000, "iat" => NOW / 1000, "exp" => NOW / 1000 + 900,
        "cognito:username" => "installation-agent@milo.invalid", "email" => "installation-agent@milo.invalid",
        "email_verified" => true,
    };
    with(claims, &others)
}

/// The object with these members beside its own, or in their place.
fn with(mut object: Object, members: &Object) -> Object {
    for (name, value) in members.iter() {
        object.set(name.to_owned(), value.clone());
    }
    object
}

/// How people sign in to the application of a [`Fixture`].
#[derive(Clone, Copy, PartialEq)]
pub enum Mode {
    Local,
    Cognito,
    CognitoWithAgent,
}

/// The application of the authentication routes, whose store has one operator with a token without end.
pub struct Fixture {
    pub table: Table,
    pub store: Arc<Store>,
    pub pool: Pool,
    pub clock: Clock,
    pub app: App,
}

impl Fixture {
    /// None without a local DynamoDB.
    pub async fn new(mode: Mode) -> Option<Fixture> {
        let table = Table::create().await?;
        let (store, pool, clock) = (apitest::store(&table), Pool::new(), Clock::new());
        add_user(&store, "admin", obj! { "operator" => true }, ADMIN_TOKEN).await;
        let access = Access::new(access::Options {
            identity: identity(mode, &store, &pool, &clock),
            now: clock.reader(),
            ..access::Options::new(store.clone())
        });
        let web_origins = vec![WEB_ORIGIN.to_owned()];
        let mut app = App::new(httpapp::Options { web_origins, ..httpapp::Options::default() });
        register(&mut app, &Arc::new(access));
        Some(Fixture { table, store, pool, clock, app })
    }

    pub async fn send(&self, method: Method, url: &str, headers: &[(&str, &str)], body: &str) -> Answer {
        let mut headers: httpapp::Headers =
            headers.iter().map(|(name, value)| (name.to_string(), value.to_string())).collect();
        if !body.is_empty() {
            headers.insert("content-length".to_owned(), body.len().to_string());
        }
        self.app.serve(&Ctx::background(), Request::new(method, url, headers, body.to_owned())).await
    }

    pub async fn get(&self, url: &str, headers: &[(&str, &str)]) -> Answer {
        self.send(Method::GET, url, headers, "").await
    }

    /// Goes through a browser login of the claims and answers what its callback does.
    pub async fn log_in(&self, claims: Object) -> Answer {
        let started = self.get("/api/auth/login", &[]).await;
        assert_eq!(started.status, 302);
        let address = started.header("location").unwrap();
        self.pool.login.lock().unwrap().claims = claims;
        self.pool.expect(address);
        let state = parameter(address, "state");
        let callback = format!("/api/auth/callback?code=code&state={state}");
        self.get(&callback, &[("cookie", &format!("milo_auth_state={state}"))]).await
    }
}

pub fn identity(mode: Mode, store: &Arc<Store>, pool: &Pool, clock: &Clock) -> Option<Identity> {
    let agent = (mode == Mode::CognitoWithAgent).then(installation_agent);
    let options = auth::Options { agent, ..identity_options(store, pool, clock) };
    (mode != Mode::Local).then(|| Identity::new(options).unwrap())
}

/// Adds an enabled user of the installation, with these members beside the usual ones, and a token of it without end.
pub async fn add_user(store: &Store, id: &str, members: Object, token: &str) {
    let user = obj! {
        "id" => id, "projectId" => auth::INSTALLATION, "revision" => 0, "createdAt" => NOW, "updatedAt" => NOW,
        "name" => id, "operator" => false, "enabled" => true,
    };
    put(store, Kind::Users, with(user, &members)).await;
    let ctx = &Ctx::background();
    let added = atomic(store, ctx, |ctx| async move { store.add_token(&ctx, token, id, None).await });
    added.await.unwrap();
}

/// Writes the record as its next revision and answers it as stored.
pub async fn put(store: &Store, kind: Kind, record: Object) -> Object {
    let revision = record.number("revision").unwrap() as i64;
    let (ctx, record) = (&Ctx::background(), &Raw::from(record.to_json()));
    let stored = atomic(store, ctx, |ctx| async move { store.put(&ctx, kind, record.clone(), revision).await });
    stored.await.unwrap().object().unwrap()
}

/// What the table holds of people: their records with their history, their memberships and their sessions.
pub async fn people(table: &Table) -> State {
    let mut state = table.state().await;
    state.documents.retain(|document| ["users", "memberships"].contains(&document.kind.as_str()));
    state.revisions.retain(|revision| revision.kind == "users");
    State { documents: state.documents, revisions: state.revisions, tokens: state.tokens, ..State::default() }
}

/// The cookie an answer sets first, as a browser sends it back.
pub fn first_cookie(answer: &Answer) -> &str {
    answer.cookies[0].split(';').next().unwrap()
}

/// The failure a refusal answers people with; nothing of what was behind it is left.
#[track_caller]
pub fn refusal<T>(answer: Result<T>) -> Code {
    let error = answer.err().expect("a refusal");
    let said = format!("{error} {error:?}");
    assert!(!said.contains("sentinel"), "{said}");
    error.find::<Failure>().expect("a public failure").code
}
