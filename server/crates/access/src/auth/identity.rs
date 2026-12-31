//! Sign-in of people and authentication of the installation agent, with one Cognito user pool.

use std::sync::{Arc, LazyLock};

use base::{Error, Result};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::Bytes;
use ctx::Ctx;
use domain::{Code, code_of, ensure};
use http::header::{ACCEPT, CONTENT_TYPE};
use http::{HeaderValue, Method, Request, StatusCode, Uri};
use httpapp::form_encode;
use httpc::{Client, HttpClient};
use jsjson::{JsStr, JsString, Object, Value, arr, obj};
use regex::Regex;
use ring::rand::{SecureRandom, SystemRandom};
use sha2::{Digest, Sha256};
use store::{Credential, Kind, Store, atomic};
use subtle::ConstantTimeEq;
use uri::Url;

use super::jwt::{self, Expected};
use super::keys::KeySet;
use super::provider;

/// The project of installation-wide records.
pub const INSTALLATION: &str = "installation";
/// The display name of the installation agent's user.
pub const AGENT_NAME: &str = "설치 에이전트";

/// How long a browser login may take.
pub(crate) const FLOW_LIFETIME_MS: i64 = 10 * 60 * 1000;
/// How long a session lasts at most.
pub(crate) const SESSION_LIFETIME_MS: i64 = 12 * 60 * 60 * 1000;

// Lengths in UTF-16 code units.
const MAX_CODE_LENGTH: usize = 8192;
const MAX_AGENT_TOKEN_LENGTH: usize = 16 * 1024;
const MAX_CLIENT_LENGTH: usize = 256;
const MAX_SUBJECT_LENGTH: usize = 200;
const MAX_EMAIL_LENGTH: usize = 320;

/// The largest integer a JSON number states exactly.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

static EMAIL: LazyLock<Regex> = LazyLock::new(|| {
    js::ascii_pattern(
        r"^(?:[A-Za-z0-9_'+\-]+\.)*[A-Za-z0-9_'+\-]*[A-Za-z0-9_+-]@(?:[A-Za-z0-9][A-Za-z0-9\-]*\.)+[A-Za-z]{2,}$",
    )
});

/// The installation agent: the pool's client that only administrator authentication can use, and the one subject it
/// authenticates.
#[derive(Clone, Debug)]
pub struct Agent {
    pub client_id: String,
    pub subject: String,
}

/// What an [`Identity`] is made of.
pub struct Options {
    /// The user pool as it names itself in its tokens.
    pub issuer: String,
    /// The client people sign in with.
    pub client_id: String,
    /// The HTTPS origin of the managed login.
    pub domain: String,
    /// Where the installation is reached; the callback is there.
    pub public_url: String,
    /// The subjects who are operators of the installation.
    pub operator_subjects: Vec<String>,
    /// None when no request is accepted as the installation agent's.
    pub agent: Option<Agent>,
    pub store: Arc<Store>,
    /// The current time in milliseconds since the epoch.
    pub now: Arc<dyn Fn() -> i64 + Send + Sync>,
    /// Sends the requests to the identity provider.
    pub client: Arc<dyn Client>,
}

impl Options {
    /// Options with the system's clock and the network's client. The issuer, the client, the domain and the public URL
    /// are the caller's to add; without them they are refused.
    pub fn new(store: Arc<Store>) -> Options {
        Options {
            issuer: String::new(),
            client_id: String::new(),
            domain: String::new(),
            public_url: String::new(),
            operator_subjects: Vec::new(),
            agent: None,
            store,
            now: Arc::new(base::system_now),
            client: Arc::new(HttpClient::new(httpc::Options { environment_proxies: true, gzip: true })),
        }
    }
}

/// Signs people in and authenticates the installation agent.
pub struct Identity {
    issuer: String,
    client_id: String,
    domain: String,
    redirect_uri: String,
    token_uri: Uri,
    operators: Vec<String>,
    agent: Option<Agent>,
    store: Arc<Store>,
    now: Arc<dyn Fn() -> i64 + Send + Sync>,
    client: Arc<dyn Client>,
    keys: KeySet,
}

/// A browser login that began. It has no `Debug`, since both hold the state.
pub struct LoginStart {
    /// Where the browser signs in.
    pub url: String,
    /// What the browser must bring back in a cookie of its own besides the URL.
    pub state: String,
}

/// A session a verified ID token became. It has no `Debug`, since the token is a credential.
pub struct Session {
    /// The user's record.
    pub user: Object,
    pub token: String,
    /// In milliseconds since the epoch; not after the ID token's end.
    pub expires_at: i64,
}

/// What a verified ID token says of whoever it was issued to.
struct Issued {
    claims: Object,
    subject: JsString,
    /// In milliseconds since the epoch.
    expires_at: i64,
}

/// A person whose ID token was verified.
struct Person {
    subject: JsString,
    email: String,
    /// When the ID token ends, in milliseconds since the epoch.
    expires_at: i64,
}

impl Identity {
    /// The identity of the options; `not_ready` for a configuration it cannot use.
    pub fn new(options: Options) -> Result<Identity> {
        let Options { client_id, operator_subjects: operators, agent, store, now, client, .. } = options;
        let (issuer, domain) = (configured(&options.issuer)?, configured(&options.domain)?);
        let public = configured(&options.public_url)?;
        ensure(issuer.path() != "/" && domain.path() == "/", Code::NotReady)?;
        ensure(has_length(&client_id, MAX_CLIENT_LENGTH), Code::NotReady)?;
        ensure(operators.iter().all(|subject| has_length(subject, MAX_SUBJECT_LENGTH)), Code::NotReady)?;
        let is_apart = |agent: &Agent| {
            has_length(&agent.client_id, MAX_CLIENT_LENGTH)
                && agent.client_id != client_id
                && has_length(&agent.subject, MAX_SUBJECT_LENGTH)
        };
        ensure(agent.as_ref().is_none_or(is_apart), Code::NotReady)?;

        let issuer = issuer.to_string();
        let issuer = issuer.strip_suffix('/').unwrap_or(&issuer).to_owned();
        let domain = origin(&domain);
        Ok(Identity {
            keys: KeySet::new(target(&format!("{issuer}/.well-known/jwks.json"))?, client.clone()),
            token_uri: target(&format!("{domain}/oauth2/token"))?,
            redirect_uri: format!("{}/api/auth/callback", origin(&public)),
            issuer,
            client_id,
            domain,
            operators,
            agent,
            store,
            now,
            client,
        })
    }

    /// Whether the installation has an agent whose requests are accepted.
    pub fn has_agent(&self) -> bool {
        self.agent.is_some()
    }

    /// Starts a browser login: the verifier and the nonce are sealed and the flow is recorded with them, and of the
    /// verifier only its S256 challenge leaves.
    pub async fn begin(&self, ctx: &Ctx) -> Result<LoginStart> {
        let (state, verifier, nonce) = (random_token()?, random_token()?, random_token()?);
        let query = form_encode([
            ("response_type", "code"),
            ("client_id", &self.client_id),
            ("redirect_uri", &self.redirect_uri),
            ("scope", "openid email"),
            ("state", &state),
            ("nonce", &nonce),
            ("code_challenge", &URL_SAFE_NO_PAD.encode(Sha256::digest(&verifier))),
            ("code_challenge_method", "S256"),
        ]);
        let (id, now) = (self.flow_id(&state), (self.now)());
        let flow = obj! {
            "id" => &id, "projectId" => INSTALLATION, "revision" => 0, "createdAt" => now, "updatedAt" => now,
            "expiresAt" => now + FLOW_LIFETIME_MS, "consumed" => false,
        };
        let credential = Credential { token: verifier, username: None, webhook_secret: Some(nonce) };
        let (id, flow, credential) = (&id, &flow, &credential);
        atomic(&*self.store, ctx, |ctx| async move {
            self.store.save_secret(&ctx, INSTALLATION, id, credential).await?;
            self.put(&ctx, Kind::AuthFlows, flow, 0).await
        })
        .await
        .map_err(public)?;
        Ok(LoginStart { url: format!("{}/oauth2/authorize?{query}", self.domain), state })
    }

    /// Finishes a browser login: the flow is used up before the code is exchanged, the ID token is verified, and the
    /// user and the session are written together.
    pub async fn complete(&self, ctx: &Ctx, code: &str, state: &str, cookie_state: &str) -> Result<Session> {
        ensure(has_length(code, MAX_CODE_LENGTH), Code::Unauthenticated)?;
        let (verifier, nonce) = self.consume(ctx, state, cookie_state).await?;
        let token = self.exchange(ctx, code, &verifier).await?;
        let issued = self.verified(ctx, &token, &self.client_id).await?;
        let person = person(issued, &nonce).ok_or(Code::Unauthenticated)?;
        // The agent can sign in on the managed login's page, but that never becomes a person's session.
        let is_agent = self.agent.as_ref().is_some_and(|agent| person.subject == agent.subject);
        ensure(!is_agent, Code::Unauthenticated)?;
        let person = &person;
        atomic(&*self.store, ctx, |ctx| async move { self.sign_in(&ctx, person).await }).await.map_err(public)
    }

    /// Uses up the flow of the state and answers its verifier and nonce. A flow is used once: of two callbacks at the
    /// same time one is refused.
    async fn consume(&self, ctx: &Ctx, state: &str, cookie_state: &str) -> Result<(String, String)> {
        ensure(same_opaque(state, cookie_state), Code::Unauthenticated)?;
        let id = &self.flow_id(state);
        let sealed = atomic(&*self.store, ctx, |ctx| async move {
            let flow = self.record(&ctx, Kind::AuthFlows, id).await?.ok_or(Code::Unauthenticated)?;
            let now = (self.now)();
            let is_open = flow.string("projectId") == Some(JsStr::new(INSTALLATION))
                && flow.bool("consumed") == Some(false)
                && flow.number("expiresAt").is_some_and(|expires| expires.is_finite() && expires > now as f64);
            ensure(is_open, Code::Unauthenticated)?;
            let secret = self.store.secret(&ctx, INSTALLATION, id).await?;
            let nonce = secret.webhook_secret.ok_or(Code::Unauthenticated)?;
            ensure(is_opaque(&secret.token) && is_opaque(&nonce), Code::Unauthenticated)?;
            let revision = revision(&flow);
            self.put(&ctx, Kind::AuthFlows, &flow.with("consumed", true).with("updatedAt", now), revision).await?;
            Ok((secret.token, nonce))
        });
        sealed.await.map_err(|error| match code_of(&error) {
            Code::Conflict => Code::Unauthenticated.error(),
            code => code.error(),
        })
    }

    /// Exchanges the code for an ID token. The provider's other tokens become neither a session nor a record.
    async fn exchange(&self, ctx: &Ctx, code: &str, verifier: &str) -> Result<String> {
        let ctx = &ctx.with_timeout(provider::TIME_LIMIT);
        let form = form_encode([
            ("grant_type", "authorization_code"),
            ("client_id", &self.client_id),
            ("code", code),
            ("redirect_uri", &self.redirect_uri),
            ("code_verifier", verifier),
        ]);
        let mut request = Request::new(Bytes::from(form));
        *request.method_mut() = Method::POST;
        *request.uri_mut() = self.token_uri.clone();
        let headers = request.headers_mut();
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/x-www-form-urlencoded"));
        let answer = provider::send(ctx, &*self.client, request).await.ok_or(Code::ProviderUnavailable)?;
        let refused = [StatusCode::BAD_REQUEST, StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN];
        ensure(!refused.contains(&answer.status()), Code::Unauthenticated)?;
        let answer = provider::json(ctx, answer).await?;
        let token = answer.member("id_token").as_js().filter(|token| !token.is_empty());
        Ok(token.ok_or(Code::ProviderUnavailable)?.lossy().into_owned())
    }

    /// Writes the session of the person, and the user with it at the first sign-in and when the person became an
    /// operator or is none any more.
    async fn sign_in(&self, ctx: &Ctx, person: &Person) -> Result<Session> {
        let id = user_id(&self.issuer, &person.subject);
        let existing = self.record(ctx, Kind::Users, &id).await?;
        let now = (self.now)();
        // Its key set was read since the token was found current.
        ensure(person.expires_at > now, Code::Unauthenticated)?;
        let may_sign_in = |user: &Object| is_enabled(user) && !user.truthy("agent");
        ensure(existing.as_ref().is_none_or(may_sign_in), Code::Unauthenticated)?;
        let operator = self.operators.iter().any(|subject| person.subject == *subject);
        let user = match existing {
            None => {
                let user = obj! {
                    "id" => &id, "projectId" => INSTALLATION, "revision" => 0, "createdAt" => now,
                    "updatedAt" => now, "name" => &person.email, "operator" => operator, "enabled" => true,
                };
                self.put(ctx, Kind::Users, &user, 0).await?
            }
            Some(user) if user.bool("operator") != Some(operator) => {
                let revision = revision(&user);
                let user = user.with("operator", operator).with("updatedAt", now);
                self.put(ctx, Kind::Users, &user, revision).await?
            }
            Some(user) => user,
        };
        let token = random_token()?;
        let expires_at = person.expires_at.min(now + SESSION_LIFETIME_MS);
        self.store.add_token(ctx, &token, &id, Some(expires_at)).await?;
        Ok(Session { user, token, expires_at })
    }

    /// The installation agent's user for one request that carries this ID token. It is accepted only when this pool
    /// issued it to the agent's client for the agent's subject and it has not ended. Nothing is remembered between
    /// requests and no session is made. The first accepted request records the agent's user; a record in its place that
    /// is not the agent's is refused.
    pub async fn agent_user(&self, ctx: &Ctx, token: &str) -> Result<Object> {
        let agent = self.agent.as_ref().ok_or(Code::Unauthenticated)?;
        let is_short = JsStr::new(token).length() <= MAX_AGENT_TOKEN_LENGTH;
        ensure(is_short && is_compact_token(token), Code::Unauthenticated)?;
        let issued = self.verified(ctx, token, &agent.client_id).await?;
        let is_current = issued.expires_at > (self.now)();
        ensure(is_current && issued.subject == agent.subject, Code::Unauthenticated)?;

        let id = &user_id(&self.issuer, &issued.subject);
        if let Some(user) = self.record(ctx, Kind::Users, id).await.map_err(public)? {
            return admitted(user);
        }
        let recorded = atomic(&*self.store, ctx, |ctx| async move {
            let now = (self.now)();
            let user = obj! {
                "id" => id, "projectId" => INSTALLATION, "revision" => 0, "createdAt" => now, "updatedAt" => now,
                "name" => AGENT_NAME, "operator" => true, "enabled" => true, "agent" => true,
            };
            self.put(&ctx, Kind::Users, &user, 0).await
        });
        match recorded.await {
            // Another first request recorded the user at the same time; that record decides.
            Err(error) if code_of(&error) == Code::Conflict => {
                let user = self.record(ctx, Kind::Users, id).await.map_err(public)?;
                admitted(user.ok_or(Code::Unauthenticated)?)
            }
            recorded => recorded.map_err(public),
        }
    }

    /// What an ID token says that the pool issued to the client and that is current.
    async fn verified(&self, ctx: &Ctx, token: &str, client: &str) -> Result<Issued, Code> {
        let expected = Expected { issuer: &self.issuer, audience: client, now: (self.now)() };
        let claims = jwt::verify(ctx, &self.keys, token, expected).await?;
        issued(claims).ok_or(Code::Unauthenticated)
    }

    fn flow_id(&self, state: &str) -> String {
        hash(arr![&self.issuer, &self.client_id, &self.domain, &self.redirect_uri, state])
    }

    async fn record(&self, ctx: &Ctx, kind: Kind, id: &str) -> Result<Option<Object>> {
        let stored = self.store.get(ctx, kind, id).await?;
        stored.map(|stored| stored.object().ok_or_else(|| Code::InternalError.error())).transpose()
    }

    /// Writes the record as its next revision and answers it as stored.
    async fn put(&self, ctx: &Ctx, kind: Kind, record: &Object, expected: i64) -> Result<Object> {
        let stored = self.store.put(ctx, kind, record.to_json().into(), expected).await?;
        stored.object().ok_or_else(|| Code::InternalError.error())
    }
}

/// The id of the user record of a user pool's subject.
pub fn user_id(issuer: &str, subject: impl AsRef<JsStr>) -> String {
    hash(obj! { "issuer" => issuer, "sub" => subject.as_ref() })
}

/// Records are found by this hash: the JSON it is made of stays as it is.
fn hash(value: impl Into<Value>) -> String {
    hex::encode(Sha256::digest(value.into().to_json()))
}

/// What the claims of an ID token say, when they are those of one.
fn issued(claims: Object) -> Option<Issued> {
    let subject = claims.string("sub").filter(|subject| has_length(subject, MAX_SUBJECT_LENGTH))?.to_owned();
    let expires = claims.number("exp")?;
    let is_exact = expires.fract() == 0.0 && expires * 1000.0 <= MAX_SAFE_INTEGER;
    let is_id_token = claims.string("token_use") == Some(JsStr::new("id"));
    (is_exact && is_id_token).then(|| Issued { claims, subject, expires_at: expires as i64 * 1000 })
}

/// The person an ID token was issued to in the login of this nonce, whose email address the provider verified.
fn person(Issued { claims, subject, expires_at }: Issued, nonce: &str) -> Option<Person> {
    let email = claims.string("email")?.to_str()?;
    let is_verified = claims.bool("email_verified") == Some(true);
    let is_ours = same_opaque(claims.string("nonce")?.to_str()?, nonce);
    (is_ours && is_verified && email.len() <= MAX_EMAIL_LENGTH && EMAIL.is_match(email)).then(|| Person {
        subject,
        email: email.to_owned(),
        expires_at,
    })
}

/// The agent's user, when the record is one and it is enabled.
fn admitted(user: Object) -> Result<Object> {
    ensure(is_enabled(&user) && user.bool("agent") == Some(true), Code::Unauthenticated)?;
    Ok(user)
}

/// Whether the record is an enabled user of the installation.
fn is_enabled(user: &Object) -> bool {
    user.string("projectId") == Some(JsStr::new(INSTALLATION)) && user.bool("enabled") == Some(true)
}

/// The revision a stored record states.
fn revision(record: &Object) -> i64 {
    record.number("revision").unwrap_or_default() as i64
}

/// Leaves of a failure only what people may read.
fn public(error: Error) -> Error {
    domain::safe(&error).into()
}

/// The configured URL, an HTTPS one without credentials, a query or a fragment, its host in lower case and without the
/// port HTTPS has anyway.
fn configured(text: &str) -> Result<Url> {
    let mut url = uri::parse(text).map_err(|_| Code::NotReady)?;
    let is_plain = url.scheme() == "https"
        && !url.host().is_empty()
        && url.opaque().is_empty()
        && url.user().is_none()
        && url.raw_query().is_empty()
        && url.fragment().is_empty();
    ensure(is_plain, Code::NotReady)?;
    let host = url.host().to_lowercase();
    url.set_host(host.strip_suffix(":443").unwrap_or(&host));
    url.set_raw_query(None);
    if url.path().is_empty() {
        url.set_path("/");
    }
    Ok(url)
}

fn origin(url: &Url) -> String {
    format!("{}://{}", url.scheme(), url.host())
}

/// Where a request to an address of the configured provider goes.
fn target(address: &str) -> Result<Uri> {
    let url = uri::parse(address).map_err(|_| Code::NotReady)?;
    Ok(httpc::target(&url).map_err(|_| Code::NotReady)?)
}

/// Whether the text has a length, of at most this many UTF-16 code units.
fn has_length(text: impl AsRef<JsStr>, most: usize) -> bool {
    (1..=most).contains(&text.as_ref().length())
}

/// 32 random bytes in base64url: a session token, or a value of a login nobody can guess.
pub(crate) fn random_token() -> Result<String> {
    let mut bytes = [0; 32];
    SystemRandom::new().fill(&mut bytes).map_err(|_| Code::InternalError)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn is_opaque(text: &str) -> bool {
    text.len() == 43 && text.bytes().all(is_base64url)
}

fn same_opaque(left: &str, right: &str) -> bool {
    is_opaque(left) && is_opaque(right) && bool::from(left.as_bytes().ct_eq(right.as_bytes()))
}

/// Whether the text is three parts of base64url, as a signed token is. It is asked before anything is read or requested
/// for a token.
fn is_compact_token(text: &str) -> bool {
    let is_part = |part: &str| !part.is_empty() && part.bytes().all(is_base64url);
    text.split('.').count() == 3 && text.split('.').all(is_part)
}

fn is_base64url(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')
}
