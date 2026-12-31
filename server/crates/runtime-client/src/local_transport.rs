//! The transport to a development host.

use std::fmt;

use async_trait::async_trait;
use base::Result;
use bytes::Bytes;
use cruntime::RuntimeControl;
use ctx::Ctx;
use domain::{Code, ensure};
use http::header::{AUTHORIZATION, CONTENT_TYPE, HeaderValue, LOCATION};
use http::{Request, Response, StatusCode};
use httpc::{Body, Client, HttpClient};
use uri::Url;

use crate::protocol;
use crate::transport::{Reply, SESSION_HEADER, Target, Transport};

/// The explicit development transport: one HTTP host serves every session, authenticated with a bearer token.
pub struct LocalTransport {
    target: Target,
    endpoint: Url,
    token: String,
    client: HttpClient,
}

impl fmt::Debug for LocalTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalTransport").field("target", &self.target).field("token", &"…").finish()
    }
}

impl LocalTransport {
    /// The transport of the development host at `url`, an http URL of a host with no credentials, query, fragment or
    /// path; the token is 32 to 1024 characters without whitespace and `revision` the host's image revision
    /// (`not_ready` otherwise). The target names the host, never the URL.
    pub fn new(url: &str, token: &str, revision: &str) -> Result<LocalTransport> {
        let base = uri::parse(url).map_err(|_| Code::NotReady)?;
        let has_credentials = base.user().is_some_and(|user| {
            !user.name().is_empty() || user.password().is_some_and(|password| !password.is_empty())
        });
        let is_host = base.scheme() == "http"
            && !base.host().is_empty()
            && base.opaque().is_empty()
            && !has_credentials
            && base.raw_query().is_empty()
            && base.fragment().is_empty()
            && matches!(&*base.path(), "" | "/");
        let is_token = (32..=1024).contains(&token.encode_utf16().count())
            && !token.chars().any(|character| jsjson::is_space(character.into()));
        ensure(is_host && is_token && protocol::is_revision(revision), Code::NotReady)?;
        let host = base.host().to_lowercase();
        let host = host.strip_suffix(":80").unwrap_or(&host);
        let endpoint = uri::parse(&format!("http://{host}/invocations")).map_err(|_| Code::NotReady)?;
        Ok(LocalTransport {
            target: Target {
                arn: format!("local:{host}"),
                qualifier: "local".to_owned(),
                revision: revision.to_owned(),
            },
            endpoint,
            token: token.to_owned(),
            client: HttpClient::new(httpc::Options { environment_proxies: true, gzip: true }),
        })
    }

    async fn exchange(&self, ctx: &Ctx, session: &str, control: &RuntimeControl, body: String) -> Result<Reply> {
        let mut authorization = HeaderValue::from_maybe_shared(Bytes::from(format!("Bearer {}", self.token)))?;
        authorization.set_sensitive(true);
        let request = Request::post(httpc::target(&self.endpoint)?)
            .header(AUTHORIZATION, authorization)
            .header(CONTENT_TYPE, "application/json")
            .header(SESSION_HEADER, session)
            .body(Bytes::from(body))?;
        let answer = protocol::wait(ctx, self.client.send(request)).await??;
        ensure(!is_redirect(&answer), Code::ProviderUnavailable)?;
        ensure(protocol::is_json(&content_type(&answer)), Code::ProviderUnavailable)?;
        let status = answer.status().as_u16();
        let body = protocol::read_json(ctx, answer.into_body()).await?;
        protocol::reply(session, control, status, &body)
    }
}

/// Whether the answer sends the caller elsewhere. A control is never redirected, and what sends it elsewhere says
/// nothing about the control, whatever its body states.
fn is_redirect(answer: &Response<Body>) -> bool {
    let is_moved = matches!(
        answer.status(),
        StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT
    );
    is_moved && answer.headers().get(LOCATION).is_some_and(|location| !location.is_empty())
}

fn content_type(answer: &Response<Body>) -> String {
    let stated = answer.headers().get_all(CONTENT_TYPE).iter();
    stated.map(|value| String::from_utf8_lossy(value.as_bytes())).collect::<Vec<_>>().join(", ")
}

#[async_trait]
impl Transport for LocalTransport {
    fn target(&self) -> &Target {
        &self.target
    }

    async fn invoke(&self, ctx: &Ctx, session: &str, control: &RuntimeControl) -> Result<Reply> {
        let body = protocol::request_body(ctx, session, control, &self.target)?;
        let bounded = ctx.with_timeout(protocol::control_timeout(&control.operation));
        let exchange = self.exchange(&bounded, session, control, body).await;
        exchange.map_err(|error| protocol::failure(error, None, &bounded, ctx))
    }

    /// Does nothing: cancelling the exact work belongs to the caller, and the shared host keeps running and replaces a
    /// session's finished runtime when its next work starts. It proves no termination.
    async fn stop(&self, _: &Ctx, _: &str, _: Option<&str>) -> Result<()> {
        Ok(())
    }
}
