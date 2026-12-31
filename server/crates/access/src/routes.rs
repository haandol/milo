use std::sync::Arc;

use base::Result;
use chttp::{AuthCallbackQuery, Document, SessionRequest};
use ctx::Ctx;
use domain::{Code, ensure};
use httpapp::{App, CookieOptions, Method, Reply, Request, Response, SameSite, handler};
use jsjson::{Object, Value, obj};
use store::{Kind, atomic};

use crate::auth::{self, FLOW_LIFETIME_MS, INSTALLATION, SESSION_LIFETIME_MS};
use crate::{Access, SESSION_COOKIE};

/// The cookie of a browser login's state, from the login to its callback.
const STATE_COOKIE: &str = "milo_auth_state";
/// What the state cookie is sent to: the routes of the browser login.
const STATE_PATH: &str = "/api/auth";

/// Holds the installation agent to its allowlist before every route of the application, those registered later too, and
/// serves the health check, the browser login, the session and the installation's users.
pub fn register(app: &mut App, access: &Arc<Access>) {
    app.set_pre_handler(access.clone());
    app.handle(Method::GET, "/health", handler((), health));
    app.handle(Method::GET, "/api/auth/config", handler(access.clone(), config));
    app.handle(Method::GET, "/api/auth/login", handler(access.clone(), login));
    app.handle(Method::GET, "/api/auth/callback", handler(access.clone(), callback));
    app.handle(Method::POST, "/api/session", handler(access.clone(), sign_in));
    app.handle(Method::GET, "/api/session", handler(access.clone(), session));
    app.handle(Method::DELETE, "/api/session", handler(access.clone(), sign_out));
    app.handle(Method::GET, "/api/users", handler(access.clone(), users));
}

async fn health(_: &(), _: &Ctx, _: &Request, _: &mut Response) -> Result<Object> {
    Ok(obj! { "ready" => true })
}

/// How a person signs in here.
async fn config(access: &Arc<Access>, _: &Ctx, _: &Request, _: &mut Response) -> Result<Object> {
    Ok(obj! { "mode" => if access.options.identity.is_some() { "cognito" } else { "local" } })
}

/// Sends the browser to the managed login.
async fn login(access: &Arc<Access>, ctx: &Ctx, _: &Request, response: &mut Response) -> Result<Reply> {
    let identity = access.options.identity.as_ref().ok_or(Code::NotReady)?;
    let login = identity.begin(ctx).await?;
    let options = CookieOptions {
        http_only: true,
        secure: true,
        same_site: SameSite::Lax,
        path: Some(STATE_PATH),
        max_age: Some(FLOW_LIFETIME_MS / 1000),
    };
    response.set_cookie(STATE_COOKIE, login.state, options);
    Ok(Reply::Redirect(login.url))
}

/// Where the browser comes back from the managed login: a session, when the login is the one this browser began.
async fn callback(access: &Arc<Access>, ctx: &Ctx, request: &Request, response: &mut Response) -> Result<Reply> {
    let options = &access.options;
    let identity = options.identity.as_ref().ok_or(Code::NotReady)?;
    let AuthCallbackQuery { code, state } = input(&request.query_value().into())?;
    let cookie_state = request.cookie(STATE_COOKIE).unwrap_or_default();
    let session = identity.complete(ctx, &code, &state, &cookie_state).await;
    if let Ok(session) = &session {
        let seconds = (session.expires_at - (options.now)()).div_euclid(1000).max(0);
        response.set_cookie(SESSION_COOKIE, &session.token, session_cookie(true, seconds));
    }
    // Whatever became of the login, its state was used.
    response.clear_cookie(STATE_COOKIE, CookieOptions { path: Some(STATE_PATH), ..CookieOptions::default() });
    session?;
    let home = if options.public_url.is_empty() { "/" } else { &options.public_url };
    Ok(Reply::Redirect(home.to_owned()))
}

/// Signs in with a local token, where no browser login is set up.
async fn sign_in(access: &Arc<Access>, ctx: &Ctx, request: &Request, response: &mut Response) -> Result<Object> {
    let options = &access.options;
    ensure(!options.local_login_disabled && options.identity.is_none(), Code::Forbidden)?;
    let SessionRequest { token } = input(&request.json_body()?)?;
    let store = &*options.store;
    let user = store.authenticate(ctx, &token, (options.now)()).await?.ok_or(Code::Unauthenticated)?;
    let id = &user.object().ok_or(Code::InternalError)?.text("id");
    let session = &auth::random_token()?;
    let expires_at = (options.now)() + SESSION_LIFETIME_MS;
    atomic(store, ctx, |ctx| async move { store.add_token(&ctx, session, id, Some(expires_at)).await }).await?;
    let options = session_cookie(options.secure_cookies, SESSION_LIFETIME_MS / 1000);
    response.set_cookie(SESSION_COOKIE, session, options);
    Ok(obj! { "user" => user })
}

/// The request's user.
async fn session(access: &Arc<Access>, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Object> {
    Ok(obj! { "user" => access.actor(ctx, request).await? })
}

/// Ends the session of the cookie, if there is one.
async fn sign_out(access: &Arc<Access>, ctx: &Ctx, request: &Request, response: &mut Response) -> Result<Object> {
    if let Some(token) = request.cookie(SESSION_COOKIE).filter(|token| !token.is_empty()) {
        access.options.store.revoke_token(ctx, &token).await?;
    }
    response.clear_cookie(SESSION_COOKIE, CookieOptions { path: Some("/"), ..CookieOptions::default() });
    Ok(obj! { "ok" => true })
}

/// Everyone who has signed in to the installation, for its operators.
async fn users(access: &Arc<Access>, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Object> {
    let user = access.actor(ctx, request).await?;
    ensure(user.truthy("operator"), Code::Forbidden)?;
    Ok(obj! { "users" => access.options.store.list(ctx, Kind::Users, Some(INSTALLATION)).await? })
}

/// The cookie of a session: sent back only to this site and out of reach of its scripts.
fn session_cookie(secure: bool, seconds: i64) -> CookieOptions {
    CookieOptions { http_only: true, secure, same_site: SameSite::Strict, path: Some("/"), max_age: Some(seconds) }
}

/// Reads what a request brings as its document of the HTTP contract states it. What the document refuses, and a missing
/// body, is invalid input.
fn input<T: Document>(value: &Value) -> Result<T> {
    let text = jsjson::stringify(value).map_err(|_| Code::InvalidInput)?;
    Ok(chttp::decode(text.as_bytes()).map_err(|_| Code::InvalidInput)?)
}
