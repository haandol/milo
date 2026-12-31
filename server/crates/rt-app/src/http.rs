//! The private HTTP surface AgentCore calls: `GET /ping` and `POST /invocations`.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use base::{Result, ResultExt};
use bytes::Bytes;
use cruntime::{RuntimeControl, RuntimeError};
use ctx::{CancelGuard, Ctx, Settled};
use http::header::{AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE};
use http::request::Parts;
use http::{HeaderValue, Method, Request, Response};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use jsjson::{JsStr, is_space};
use serde::Serialize;
use subtle::ConstantTimeEq;
use tokio::net::TcpListener;
use tokio_util::task::TaskTracker;

use crate::errors::{code_of, status_of};
use crate::runtime::fail;
use crate::service::Service;

/// The port AgentCore calls the runtime on.
pub const PORT: u16 = 8080;

/// The header with the AgentCore session a control belongs to.
pub const SESSION_HEADER: &str = "x-amzn-bedrock-agentcore-runtime-session-id";

/// The largest control.
const CONTROL_BYTES: usize = 64 * 1024;
/// How much more than what is read of a request's body is received and dropped at most.
const DROPPED_BYTES: usize = 8 * CONTROL_BYTES;
/// How long receiving a request's body may take.
const BODY_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a connection may take to send the head of its next request, the time it is idle included.
const HEAD_TIMEOUT: Duration = Duration::from_secs(5);
/// The largest head of a request.
const HEAD_BYTES: usize = 16 * 1024;
/// The pause after a connection could not be accepted, such as for want of file descriptors.
const ACCEPT_PAUSE: Duration = Duration::from_millis(50);

/// The HTTP surface on its address. It ends when it is closed or dropped.
pub struct Server {
    address: SocketAddr,
    service: Arc<dyn Service>,
    open: CancelGuard,
    /// The listener and the connections.
    tasks: TaskTracker,
}

impl Server {
    /// Serves the service on the address. With a bearer token, which the development assembly requires, only a control
    /// that states it is read; production has none, as AgentCore authenticates its callers with IAM before it calls. A
    /// token of other than 32 to 1024 characters without spaces is `invalid_input`.
    pub async fn listen(
        service: Arc<dyn Service>,
        address: SocketAddr,
        bearer_token: Option<&str>,
    ) -> Result<Server> {
        if bearer_token.is_some_and(|token| !is_token(JsStr::new(token))) {
            return Err(fail(RuntimeError::InvalidInput));
        }
        let authorization = bearer_token.map(|token| format!("Bearer {token}"));
        let endpoint = Arc::new(Endpoint { service: service.clone(), authorization });
        let listener = TcpListener::bind(address).await.context("listen for AgentCore")?;
        let address = listener.local_addr().context("the address AgentCore calls")?;
        let (listening, open) = Ctx::background().with_cancel();
        let tasks = TaskTracker::new();
        tasks.spawn(accept(listener, endpoint, listening, tasks.clone()));
        Ok(Server { address, service, open, tasks })
    }

    /// The address the server listens on.
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    pub(crate) fn service(&self) -> &dyn Service {
        &*self.service
    }

    /// Stops listening and drops every connection. A control that is being served still runs to its answer.
    pub async fn close(&self) {
        self.open.cancel();
        self.tasks.close();
        self.tasks.wait().await;
    }
}

fn is_token(token: &JsStr) -> bool {
    (32..=1024).contains(&token.length()) && !token.code_points().any(is_space)
}

async fn accept(listener: TcpListener, endpoint: Arc<Endpoint>, listening: Ctx, connections: TaskTracker) {
    let mut http = http1::Builder::new();
    http.timer(TokioTimer::new()).header_read_timeout(HEAD_TIMEOUT).max_header_size(HEAD_BYTES);
    // A client that sends nothing more may still read its answer.
    http.half_close(true);
    while let Ok(accepted) = listening.run(listener.accept()).await {
        let Ok((stream, _)) = accepted else {
            tokio::time::sleep(ACCEPT_PAUSE).await;
            continue;
        };
        // Without it a small answer may wait for the client's next packet; the answer is right either way.
        let _ = stream.set_nodelay(true);
        let endpoint = endpoint.clone();
        // A request is served by a task of its own, so a client that hangs up ends nothing halfway. One that panics
        // takes only its connection down.
        let answer = service_fn(move |request| {
            let endpoint = endpoint.clone();
            let answer = Settled::spawn(async move { endpoint.answer(request).await });
            async move { Ok::<_, std::convert::Infallible>(answer.join().await) }
        });
        let connection = http.serve_connection(TokioIo::new(stream), answer);
        let listening = listening.clone();
        connections.spawn(async move {
            // How a connection ended is never logged: the reason may echo what its client sent.
            let _ = listening.run(connection).await;
        });
    }
}

/// Reads the requests and writes the answers.
struct Endpoint {
    service: Arc<dyn Service>,
    /// What the `Authorization` header must state; None accepts every caller that reaches the listener.
    authorization: Option<String>,
}

impl Endpoint {
    async fn answer(&self, request: Request<Incoming>) -> Response<Full<Bytes>> {
        let (head, mut body) = request.into_parts();
        let receiving = Ctx::background().with_timeout(BODY_TIMEOUT);
        let answer = self.serve(&head, &mut body, &receiving).await;
        // A client that is cut off while it still sends may never read the answer.
        let mut dropped = 0;
        while dropped <= DROPPED_BYTES
            && let Ok(Some(Ok(frame))) = receiving.run(body.frame()).await
        {
            dropped += frame.data_ref().map_or(0, Bytes::len);
        }
        let (status, text) = match answer {
            Ok(text) => (http::StatusCode::OK, text),
            Err(code) => (status_of(code), format!(r#"{{"version":1,"error":"{code}"}}"#)),
        };
        let mut response = Response::new(Full::from(text));
        *response.status_mut() = status;
        response.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        response.headers_mut().insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        response
    }

    /// Answers a request's JSON, or the code it is refused with. A control's authorization is checked before its body is
    /// read.
    async fn serve(&self, head: &Parts, body: &mut Incoming, receiving: &Ctx) -> Result<String, RuntimeError> {
        let target = head.uri.path_and_query().filter(|_| head.uri.authority().is_none());
        match (&head.method, target.map(|target| target.as_str())) {
            (&Method::GET, Some("/ping")) => return json(&self.service.ping().await),
            (&Method::POST, Some("/invocations")) => {}
            _ => return Err(RuntimeError::NotFound),
        }
        if let Some(authorization) = &self.authorization {
            let stated = head.headers.get(AUTHORIZATION).map_or(&b""[..], HeaderValue::as_bytes);
            if !bool::from(stated.ct_eq(authorization.as_bytes())) {
                return Err(RuntimeError::Unauthenticated);
            }
        }
        let sessions = head.headers.get_all(SESSION_HEADER).iter();
        let sessions: Vec<_> = sessions.map(|value| String::from_utf8_lossy(value.as_bytes())).collect();
        if sessions.is_empty() || !is_json(head) {
            return Err(RuntimeError::InvalidInput);
        }
        let control = read_control(body, receiving).await?;
        let answer = self.service.clone().invoke(control, &sessions.join(", ")).await;
        // A failure without a code of the runtime never reaches the caller.
        json(&answer.map_err(|error| code_of(&error).unwrap_or(RuntimeError::InternalError))?)
    }
}

/// Whether the request states a JSON body, with any parameters.
fn is_json(head: &Parts) -> bool {
    let stated = head.headers.get(CONTENT_TYPE).map_or(&b""[..], HeaderValue::as_bytes);
    let kind = stated.split(|byte| *byte == b';').next().unwrap_or_default();
    kind.trim_ascii().eq_ignore_ascii_case(b"application/json")
}

/// Reads a control. A body that is too long or no control in UTF-8, before which a byte order mark is dropped, is
/// `invalid_input`; one that breaks off is an internal error.
async fn read_control(body: &mut Incoming, receiving: &Ctx) -> Result<RuntimeControl, RuntimeError> {
    let mut text = Vec::new();
    while let Some(frame) = receiving.run(body.frame()).await.map_err(|_| RuntimeError::InternalError)? {
        let data = frame.map_err(|_| RuntimeError::InternalError)?.into_data().unwrap_or_default();
        if text.len() + data.len() > CONTROL_BYTES {
            return Err(RuntimeError::InvalidInput);
        }
        text.extend_from_slice(&data);
    }
    let text = std::str::from_utf8(&text).map_err(|_| RuntimeError::InvalidInput)?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    cruntime::decode(text.as_bytes()).map_err(|_| RuntimeError::InvalidInput)
}

fn json(answer: &impl Serialize) -> Result<String, RuntimeError> {
    jsjson::encode(answer).map_err(|_| RuntimeError::InternalError)
}
