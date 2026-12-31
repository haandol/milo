//! The API behind its Lambda Function URL: a [`Function`] answers the events of the URL.
//!
//! The URL authenticates with IAM and only the installation's CloudFront distribution may invoke it, signing each
//! request through Origin Access Control, so an event's caller needs no check of its own. CloudFront replaces any
//! Authorization of the viewer with its signature; a person is authenticated with its session cookie and the
//! installation agent with its token in [`AGENT_TOKEN_HEADER`]. A request with a body states the body's SHA-256 in
//! `x-amz-content-sha256`, which the signature covers. An event whose headers or body could be read two ways never
//! reaches the application.

use std::sync::Arc;

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use futures::future::BoxFuture;
use http::{HeaderValue, Method, StatusCode, header};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::sync::OnceCell;

use base::Result;
use ctx::Ctx;
use domain::Code;
use jsjson::{JsStr, Object, Value, obj};
use logging::Log;

use crate::app::unwinding;
use crate::{Answer, App, Headers, Request, request_target};

/// Carries the installation agent's ID token; CloudFront passes it on as the viewer sent it.
pub const AGENT_TOKEN_HEADER: &str = "x-milo-agent-token";

const CONTENT_DIGEST: &str = "x-amz-content-sha256";

/// A Function URL joins the values of a repeated header with commas. None of these single values holds a comma, so one
/// that does was sent more than once and could be read two ways.
const SINGLE: [&str; 4] = [AGENT_TOKEN_HEADER, CONTENT_DIGEST, "content-length", "origin"];

/// The signed transport of CloudFront's call, which the application never sees.
const TRANSPORT: [&str; 6] =
    ["authorization", "x-amz-date", "x-amz-security-token", CONTENT_DIGEST, "content-length", "host"];

/// What a stream states itself: its length, its connection and the cookies.
const STREAMED: [&str; 4] = ["content-length", "transfer-encoding", "connection", "set-cookie"];

/// The gateway's own answer to an event it does not pass on.
fn refusal(status: StatusCode, code: Code) -> http::Response<Bytes> {
    let body = obj! { "error" => obj! { "code" => code.as_str() } }.to_json();
    let mut response = http::Response::new(body.into());
    *response.status_mut() = status;
    response.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// The request the event carries; None when the event is unreadable or could be read two ways.
fn read(event: &[u8]) -> Option<Request> {
    let event = jsjson::parse_bytes(event).ok()?;
    let event = event.as_object()?;
    let method = method(event.object("requestContext")?.object("http")?.string("method")?)?;
    let path = line(event.member("rawPath"))?;
    let query = stated(event, "rawQueryString").map_or(Some(String::new()), line)?;
    let readable = event.string("version")? == "2.0"
        && path.starts_with('/')
        && !path.contains(['?', '#'])
        && !query.contains('#');
    if !readable {
        return None;
    }
    let mut headers = headers(event)?;
    let body = body(event)?;
    // A request without a body may leave its digest out; one with a body states the digest of exactly that body.
    let digest = headers.get(CONTENT_DIGEST);
    if (digest.is_some() || !body.is_empty()) && !digest.is_some_and(|digest| is_digest(digest, &body)) {
        return None;
    }
    if headers.get("content-length").is_some_and(|length| !is_length(length, body.len())) {
        return None;
    }
    headers.retain(|name, _| {
        name == AGENT_TOKEN_HEADER || !(name.starts_with("x-milo-") || TRANSPORT.contains(&name.as_str()))
    });
    if !body.is_empty() {
        headers.insert("content-length".to_owned(), body.len().to_string());
    }
    let target = if query.is_empty() { path } else { format!("{path}?{query}") };
    Some(Request::new(method, request_target(&target), headers, body))
}

fn method(name: &JsStr) -> Option<Method> {
    let known =
        [Method::GET, Method::HEAD, Method::POST, Method::PUT, Method::PATCH, Method::DELETE, Method::OPTIONS];
    known.into_iter().find(|method| *name == *method.as_str())
}

/// The event's member; None when it is absent or null.
fn stated<'a>(event: &'a Object, name: &str) -> Option<&'a Value> {
    event.get(name).filter(|value| !value.is_nullish())
}

/// The text of a single header, cookie, path or query: a string without NUL or a line break.
fn line(value: &Value) -> Option<String> {
    let text = value.as_js()?.well_formed();
    (!text.contains(['\0', '\r', '\n'])).then(|| text.into_owned())
}

/// The event's headers with its cookies. Duplicate names in another case, repeated single values and a Cookie header
/// that differs from the event's cookies are refused before any credential is chosen. A Function URL may leave the
/// header it read the cookies from in the event; the same cookies stated twice choose the same credential.
fn headers(event: &Object) -> Option<Headers> {
    let mut headers = Headers::new();
    if let Some(members) = stated(event, "headers") {
        for (name, value) in members.as_object()?.iter() {
            let (name, value) = (name.well_formed().to_lowercase(), line(value)?);
            let repeated = headers.contains_key(&name) || (SINGLE.contains(&name.as_str()) && value.contains(','));
            if repeated || !is_header_name(&name) {
                return None;
            }
            headers.insert(name, value);
        }
    }
    if let Some(cookies) = stated(event, "cookies") {
        let cookies = cookies.as_array()?.iter().map(line).collect::<Option<Vec<_>>>()?;
        if headers.get("cookie").is_some_and(|header| !same_cookies(header, &cookies)) {
            return None;
        }
        if !cookies.is_empty() {
            headers.insert("cookie".to_owned(), cookies.join("; "));
        }
    }
    // CloudFront's own signature is the only Authorization a request may carry.
    let signed = headers.get("authorization").is_none_or(|value| value.starts_with("AWS4-HMAC-SHA256 "));
    let empty_token = headers.get(AGENT_TOKEN_HEADER).is_some_and(|token| JsStr::new(token).trim().is_empty());
    (signed && !empty_token).then_some(headers)
}

fn is_header_name(name: &str) -> bool {
    let named = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"!#$%&'*+.^_`|~-".contains(&byte);
    !name.is_empty() && name.bytes().all(named)
}

/// Whether a Cookie header states exactly the event's cookies, in their order.
fn same_cookies(header: &str, cookies: &[String]) -> bool {
    header.split(';').map(str::trim).eq(cookies.iter().map(|cookie| cookie.trim()))
}

/// The event's body, decoded strictly: a lenient decoding could change the bytes that are authenticated.
fn body(event: &Object) -> Option<Bytes> {
    let encoded = event.get("isBase64Encoded").map_or(Some(false), Value::as_bool)?;
    let Some(body) = stated(event, "body") else {
        return Some(Bytes::new());
    };
    let text = body.as_js()?.to_str()?;
    if encoded {
        STANDARD.decode(text).ok().map(Bytes::from)
    } else {
        Some(Bytes::copy_from_slice(text.as_bytes()))
    }
}

/// Whether the header states the SHA-256 of the body, in lower-case hexadecimal.
fn is_digest(stated: &str, body: &[u8]) -> bool {
    hex::encode(Sha256::digest(body)).as_bytes().ct_eq(stated.as_bytes()).into()
}

/// Whether the header states the length, in decimal digits.
fn is_length(stated: &str, length: usize) -> bool {
    stated.bytes().all(|byte| byte.is_ascii_digit()) && stated.parse() == Ok(length)
}

/// Answers the requests the gateway passes on.
#[async_trait]
pub trait Server: Send + Sync {
    async fn serve(&self, ctx: &Ctx, request: Request) -> Answer;
}

#[async_trait]
impl Server for App {
    async fn serve(&self, ctx: &Ctx, request: Request) -> Answer {
        App::serve(self, ctx, request).await
    }
}

type Load = dyn Fn(&Ctx) -> BoxFuture<'_, Result<Arc<dyn Server>>> + Send + Sync;

/// The API's Lambda function. It reads each event before it loads the application, so an event the gateway refuses
/// never starts it. It keeps an application that was loaded for later invocations and loads again after a failure.
pub struct Function {
    load: Box<Load>,
    server: OnceCell<Arc<dyn Server>>,
    log: Log,
}

impl Function {
    pub fn new(
        load: impl Fn(&Ctx) -> BoxFuture<'_, Result<Arc<dyn Server>>> + Send + Sync + 'static,
        log: Log,
    ) -> Function {
        Function { load: Box::new(load), server: OnceCell::new(), log }
    }

    /// Answers one event with what a function URL streams (`lambda::Answer::Http`). A failure to load or to serve is
    /// logged as its category only, never a provider's message or what the request held, and answered `not_ready`.
    pub async fn respond(&self, ctx: &Ctx, event: &[u8]) -> http::Response<Bytes> {
        let Some(request) = read(event) else {
            return refusal(StatusCode::BAD_REQUEST, Code::InvalidInput);
        };
        unwinding(self.serve(ctx, request)).await.unwrap_or_else(|error| {
            self.log.error("milo_api_request_failed", &[("code", domain::code_of(&error).as_str())]);
            refusal(StatusCode::SERVICE_UNAVAILABLE, Code::NotReady)
        })
    }

    async fn serve(&self, ctx: &Ctx, request: Request) -> Result<http::Response<Bytes>> {
        let server = self.server.get_or_try_init(|| (self.load)(ctx)).await?;
        let mut answer = server.serve(ctx, request).await;
        answer.headers.retain(|header| !STREAMED.contains(&header.name));
        Ok(answer.into_http()?)
    }
}
