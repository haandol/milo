use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use base::Result;
use ctx::Ctx;
use domain::{Code, ensure, fail};
use httpapp::gateway::AGENT_TOKEN_HEADER;
use httpapp::{Check, Method, Request};
use jsjson::Object;
use store::Store;

use crate::auth::Identity;

/// The cookie of a person's session token.
pub const SESSION_COOKIE: &str = "milo_session";

/// The reads the installation agent needs to set a project up. It may make no other.
const AGENT_READS: [&str; 8] = [
    "/api/session",
    "/api/users",
    "/api/projects",
    "/api/projects/:projectId/state",
    "/api/projects/:projectId/collections/:kind",
    "/api/projects/:projectId/factory-draft",
    "/api/projects/:projectId/control-jobs/:id",
    "/api/projects/:projectId/audit",
];

/// How requests are authenticated and people sign in.
pub struct Options {
    pub store: Arc<Store>,
    /// The sign-in with Cognito. Without it a person signs in with a local token.
    pub identity: Option<Identity>,
    /// Refuses the sign-in with a local token also without Cognito.
    pub local_login_disabled: bool,
    /// Whether the cookie of a local session is sent over HTTPS only.
    pub secure_cookies: bool,
    /// Where a finished browser login goes; "/" when empty.
    pub public_url: String,
    /// The current time in milliseconds since the epoch.
    pub now: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl Options {
    /// The options of a local installation with the system's clock.
    pub fn new(store: Arc<Store>) -> Options {
        Options {
            store,
            identity: None,
            local_login_disabled: false,
            secure_cookies: false,
            public_url: String::new(),
            now: Arc::new(base::system_now),
        }
    }
}

/// Authenticates requests and holds the installation agent to its allowlist: as a [`Check`] it is the application's
/// check before every handler.
pub struct Access {
    pub(crate) options: Options,
    /// What the agent may write, as "METHOD /route", and what decides about each request of it.
    writes: HashMap<String, Option<Arc<dyn Check>>>,
}

/// The agent's user, or why its token was refused, as found for one request.
#[derive(Clone)]
struct AgentUser(Result<Object>);

impl Access {
    /// The access of the options, whose agent may read what a setup needs and write nothing: the features that serve a
    /// write allow it.
    pub fn new(options: Options) -> Access {
        Access { options, writes: HashMap::new() }
    }

    /// Lets the installation agent make this write. The route still makes its own checks of permission, revision and
    /// input.
    pub fn allow(&mut self, method: Method, route: &str) {
        self.writes.insert(format!("{method} {route}"), None);
    }

    /// Lets the installation agent make this write when the check passes, whose failure is answered otherwise:
    /// `forbidden` for what the agent may not do.
    pub fn allow_if(&mut self, method: Method, route: &str, check: Arc<dyn Check>) {
        self.writes.insert(format!("{method} {route}"), Some(check));
    }

    /// What the installation agent may call, as "METHOD /route".
    pub fn agent_routes(&self) -> Vec<String> {
        AGENT_READS.iter().map(|route| format!("GET {route}")).chain(self.writes.keys().cloned()).collect()
    }

    /// The record of the request's user; `unauthenticated` when it has none.
    ///
    /// A request with the agent's header is the agent's and carries one credential, the agent's ID token. With a
    /// session cookie or a bearer token besides, it is refused, so the agent never acts as a person and a browser's
    /// session never with the agent's authority. The agent's token is verified once for a request; a person's session
    /// is looked up each time, so one that was revoked while the request ran is seen.
    pub async fn actor(&self, ctx: &Ctx, request: &Request) -> Result<Object> {
        match request.header(AGENT_TOKEN_HEADER) {
            Some(token) => {
                let user = async { AgentUser(self.agent(ctx, request, token).await) };
                request.memo(user).await.0
            }
            None => self.person(ctx, request).await,
        }
    }

    async fn agent(&self, ctx: &Ctx, request: &Request, token: &str) -> Result<Object> {
        let has_another = request.header("authorization").is_some() || request.cookie(SESSION_COOKIE).is_some();
        ensure(!has_another, Code::Unauthenticated)?;
        let identity = self.options.identity.as_ref().ok_or(Code::Unauthenticated)?;
        identity.agent_user(ctx, token).await
    }

    async fn person(&self, ctx: &Ctx, request: &Request) -> Result<Object> {
        let bearer = request.header("authorization").and_then(|value| value.strip_prefix("Bearer "));
        let token = match bearer {
            Some(token) => token.to_owned(),
            None => request.cookie(SESSION_COOKIE).unwrap_or_default(),
        };
        let user = self.options.store.authenticate(ctx, &token, (self.options.now)()).await;
        let user = user.map_err(|error| domain::safe(&error))?.ok_or(Code::Unauthenticated)?;
        let user = user.object().ok_or(Code::InternalError)?;
        ensure(!user.truthy("agent"), Code::Unauthenticated)?;
        Ok(user)
    }
}

/// Refuses a request of the installation agent that is not on its allowlist, before its route runs, so it changes
/// nothing.
#[async_trait]
impl Check for Access {
    async fn check(&self, ctx: &Ctx, request: &Request) -> Result<()> {
        if request.header(AGENT_TOKEN_HEADER).is_none() {
            return Ok(());
        }
        let user = self.actor(ctx, request).await?;
        ensure(user.bool("agent") == Some(true), Code::Forbidden)?;
        let route = request.route().ok_or(Code::Forbidden)?;
        if matches!(request.method, Method::GET | Method::HEAD) {
            return ensure(AGENT_READS.contains(&route), Code::Forbidden);
        }
        match self.writes.get(&format!("{} {route}", request.method)) {
            Some(Some(check)) => check.check(ctx, request).await,
            Some(None) => Ok(()),
            None => fail(Code::Forbidden),
        }
    }
}
