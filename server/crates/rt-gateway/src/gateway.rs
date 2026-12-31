//! The gateway itself: its listener and the requests it forwards.

use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use base::ResultExt;
use bytes::{Bytes, BytesMut};
use cruntime::ModelCall;
use ctx::{CancelGuard, Ctx};
use futures::{FutureExt, stream};
use http::header::{CACHE_CONTROL, CONTENT_TYPE};
use http::{HeaderValue, Method, Request, Response, StatusCode, request};
use http_body::Frame;
use http_body_util::{BodyExt, StreamBody};
use httpc::Body;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use rt_modelcalls::{Capture, Recorder};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio_util::task::TaskTracker;

use crate::forward::forward_body;
use crate::retry::{self, Pace, SystemPace};

/// The largest request body that is forwarded.
const REQUEST_BYTES: usize = 8 * 1024 * 1024;
/// How much of a body is received at most. What is beyond [`REQUEST_BYTES`] is dropped: a client that is cut off while it
/// sends may never read the refusal.
const RECEIVED_BYTES: usize = 8 * REQUEST_BYTES;
/// The largest answer that is relayed; a longer one is cut off as broken.
const ANSWER_BYTES: usize = 32 * 1024 * 1024;
/// How long a probe of the model may take.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long receiving a request's body may take.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// How long receiving a request's head may take.
const HEAD_TIMEOUT: Duration = Duration::from_secs(10);
/// The largest head of a request. Of its headers the gateway reads and forwards none.
const HEAD_BYTES: usize = 16 * 1024;
/// The pause after a connection could not be accepted, such as for want of file descriptors.
const ACCEPT_PAUSE: Duration = Duration::from_millis(50);
/// The only route the gateway serves.
const RESPONSES_PATH: &str = "/v1/responses";
/// What every refusal answers.
const REFUSAL: &str = r#"{"error":{"message":"Model request unavailable."}}"#;

/// Authenticates model requests for the gateway. What it authenticates them with stays in the supervisor; the task never
/// sees it.
#[async_trait]
pub trait Backend: Send + Sync {
    /// Verifies the identity of the configured model without inference.
    async fn probe(&self, ctx: &Ctx) -> base::Result<()>;

    /// Sends the body of one Responses request to the model provider and answers what the provider does as soon as its
    /// head is there, a refusal or a redirect too. The gateway calls it again for the same body after a transient
    /// refusal, so each call authenticates on its own. A failure of the network, after which the gateway also tries
    /// again, has an [`httpc::Error`] among its causes.
    async fn respond(&self, ctx: &Ctx, request: Bytes) -> base::Result<Response<Body>>;
}

/// Verifies the identity of the configured model without inference, within ten seconds. The runtime calls it only after
/// the native sandbox probe.
pub async fn probe_model(ctx: &Ctx, backend: &dyn Backend) -> base::Result<()> {
    backend.probe(&ctx.with_timeout(PROBE_TIMEOUT)).await
}

/// A running Responses broker on the loopback address. It accepts only `POST /v1/responses` for its model, with function,
/// custom or namespace tools wherever a request declares them and never in the background, forwards each request with
/// `store` set to false, and relays an event stream or JSON answer of at most 32 MiB as it arrives. Request headers,
/// redirects, other URLs and hosted tools cannot widen what it forwards. A request the provider refuses transiently
/// before it answers is tried again within a bounded budget, as one recorded call. Every refusal answers a fixed message.
///
/// It ends when it is closed or dropped; only [`Gateway::close`] waits for that.
pub struct Gateway {
    base_url: String,
    broker: Arc<Broker>,
    open: CancelGuard,
}

impl Gateway {
    /// Listens on a free loopback port and serves the gateway for `model` through `backend`. Once `ctx` ends, the gateway
    /// refuses new requests and cancels those it is forwarding.
    pub async fn start(ctx: &Ctx, model: &str, backend: Arc<dyn Backend>) -> base::Result<Gateway> {
        Gateway::start_with(ctx, model, backend, Arc::new(SystemPace)).await
    }

    pub(crate) async fn start_with(
        ctx: &Ctx,
        model: &str,
        backend: Arc<dyn Backend>,
        pace: Arc<dyn Pace>,
    ) -> base::Result<Gateway> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.context("listen for the model gateway")?;
        let address = listener.local_addr().context("the address of the model gateway")?;
        let (listening, open) = Ctx::background().with_cancel();
        let broker = Arc::new(Broker {
            model: model.to_owned(),
            backend,
            pace,
            ctx: ctx.linked(&listening),
            recorder: Arc::default(),
            tokens: Mutex::default(),
            tasks: TaskTracker::new(),
        });
        broker.tasks.spawn(broker.clone().accept(listener, listening));
        Ok(Gateway { base_url: format!("http://{address}/v1"), broker, open })
    }

    /// Limits the work's model calls to `limit` tokens: once the calls that were forwarded reported that many input and
    /// output tokens together, every later call is refused and `exhausted` is called, once. Calls that are being
    /// forwarded finish. Another limit replaces this one.
    pub fn limit_tokens(&self, limit: i64, exhausted: impl FnOnce() + Send + 'static) {
        *self.broker.tokens() = TokenLimit::Open { limit, exhausted: Box::new(exhausted) };
        self.broker.settle_tokens();
    }

    /// The input and output tokens the forwarded calls reported.
    pub fn tokens(&self) -> (i64, i64) {
        self.broker.recorder.tokens()
    }

    /// The Responses base URL the coding CLI uses, `http://127.0.0.1:<port>/v1`.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// The calls that were forwarded, as metadata without content or reasoning: evidence for the agent trace only.
    pub fn calls(&self) -> Vec<ModelCall> {
        self.broker.recorder.calls()
    }

    /// Cancels every request that is being forwarded, closes every connection, and waits until all of them ended and
    /// their calls are recorded. Closing again does nothing.
    pub async fn close(&self) {
        self.open.cancel();
        self.broker.tasks.close();
        self.broker.tasks.wait().await;
    }
}

/// The tokens the calls may report before further ones are refused.
#[derive(Default)]
enum TokenLimit {
    #[default]
    None,
    Open {
        limit: i64,
        exhausted: Box<dyn FnOnce() + Send>,
    },
    Reached,
}

/// What every request of a gateway shares.
struct Broker {
    model: String,
    backend: Arc<dyn Backend>,
    pace: Arc<dyn Pace>,
    /// Ends with the work and with the gateway.
    ctx: Ctx,
    recorder: Arc<Recorder>,
    tokens: Mutex<TokenLimit>,
    /// The listener, the connections and the requests.
    tasks: TaskTracker,
}

impl Broker {
    fn tokens(&self) -> MutexGuard<'_, TokenLimit> {
        self.tokens.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Marks the token limit reached once the calls reported it, and says so once.
    fn settle_tokens(&self) {
        let (input, output) = self.recorder.tokens();
        let reached = {
            let mut tokens = self.tokens();
            match &*tokens {
                TokenLimit::Open { limit, .. } if input.saturating_add(output) >= *limit => {
                    std::mem::replace(&mut *tokens, TokenLimit::Reached)
                }
                _ => return,
            }
        };
        if let TokenLimit::Open { exhausted, .. } = reached {
            exhausted();
        }
    }

    /// Accepts connections until `listening` ends, and ends them with it.
    ///
    /// Each connection carries one request. One that is kept for the next request may be closed just as that is sent, and
    /// nobody sends a model request again that got no answer.
    async fn accept(self: Arc<Broker>, listener: TcpListener, listening: Ctx) {
        let mut http = http1::Builder::new();
        http.timer(TokioTimer::new())
            .header_read_timeout(HEAD_TIMEOUT)
            .max_header_size(HEAD_BYTES)
            .keep_alive(false);
        while let Ok(accepted) = listening.run(listener.accept()).await {
            let Ok((stream, _)) = accepted else {
                tokio::time::sleep(ACCEPT_PAUSE).await;
                continue;
            };
            // Without it the end of an answer may wait for the client's next packet; the answer is right either way.
            let _ = stream.set_nodelay(true);
            let broker = self.clone();
            let answer = service_fn(move |request| broker.clone().answer(request));
            let connection = http.serve_connection(TokioIo::new(stream), answer);
            let listening = listening.clone();
            self.tasks.spawn(async move {
                // Its client sees how the connection ended, and nobody else needs to know: the reason could state
                // details of a request.
                let _ = listening.run(connection).await;
            });
        }
    }

    /// Answers one request. Until the provider's answer has begun, the request is served by a task of its own, which is
    /// cancelled when the client goes away: its connection drops this future, and `client` with it.
    async fn answer(
        self: Arc<Broker>,
        request: Request<Incoming>,
    ) -> Result<Response<Body>, oneshot::error::RecvError> {
        let (ctx, client) = self.ctx.with_cancel();
        let (reply, served) = oneshot::channel();
        let task = {
            let (broker, ctx) = (self.clone(), ctx.clone());
            // An answer nobody waits for any more ends within the task, so its call is recorded when the task is over.
            async move { drop(reply.send(broker.serve(&ctx, request).await)) }
        };
        self.tasks.spawn(task);
        Ok(match served.await? {
            Ok(begun) => begun.relay(ctx, client),
            Err(status) => refusal(status),
        })
    }

    /// Forwards a request and answers the provider's answer once it has begun, or the status the request is refused with.
    async fn serve(self: Arc<Broker>, ctx: &Ctx, request: Request<Incoming>) -> Result<Begun, StatusCode> {
        let (head, body) = request.into_parts();
        let body = ctx.with_timeout(REQUEST_TIMEOUT).run(receive(body)).await;
        if !is_model_call(&head) || self.ctx.is_ended() || matches!(*self.tokens(), TokenLimit::Reached) {
            return Err(StatusCode::FORBIDDEN);
        }
        let body = body.ok().flatten().ok_or(StatusCode::BAD_GATEWAY)?;
        let body = forward_body(&body, &self.model).map_err(|_| StatusCode::BAD_GATEWAY)?;
        // Recording reads what is forwarded; it never changes or delays the client's answer. Attempts that are repeated
        // are one call, timed from the first of them, as the client made one request.
        let mut call = Call::begin(self.clone(), &body);
        let answer =
            retry::respond(ctx, &*self.backend, &*self.pace, body).await.map_err(|_| StatusCode::BAD_GATEWAY)?;
        let kind = answer.headers().get(CONTENT_TYPE).cloned().ok_or(StatusCode::BAD_GATEWAY)?;
        let is_stream = kind.as_bytes().starts_with(b"text/event-stream");
        let is_json = kind.as_bytes().starts_with(b"application/json");
        if !answer.status().is_success() || !(is_stream || is_json) {
            return Err(StatusCode::BAD_GATEWAY);
        }
        call.streaming(is_stream);
        Ok(Begun { kind, body: answer.into_body(), call })
    }
}

/// Whether a request states the one method and target the gateway serves.
fn is_model_call(head: &request::Parts) -> bool {
    let is_responses = head.uri.path_and_query().is_some_and(|target| target.as_str() == RESPONSES_PATH);
    head.method == Method::POST && head.uri.authority().is_none() && is_responses
}

/// Receives a request's body. None when it broke off or is longer than what is forwarded.
async fn receive(mut body: Incoming) -> Option<Bytes> {
    let mut kept = BytesMut::new();
    let mut received = 0;
    while let Some(frame) = body.frame().await {
        let data = frame.ok()?.into_data().unwrap_or_default();
        received += data.len();
        if received > RECEIVED_BYTES {
            return None;
        }
        if received <= REQUEST_BYTES {
            kept.extend_from_slice(&data);
        }
    }
    (received <= REQUEST_BYTES).then(|| kept.freeze())
}

/// The answer to a request that is not forwarded, or whose provider gave none that can be relayed.
fn refusal(status: StatusCode) -> Response<Body> {
    let mut response = Response::new(Body::from(REFUSAL));
    *response.status_mut() = status;
    response.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}

/// A call that is being forwarded. However it ends, by its answer's end, a failure or a client that goes away, dropping
/// it records the call and counts its tokens; it is a failed one unless its answer was complete (see [`Capture::end`]).
struct Call {
    broker: Arc<Broker>,
    /// None once the call is recorded.
    capture: Option<Capture>,
    is_complete: bool,
}

impl Call {
    fn begin(broker: Arc<Broker>, body: &[u8]) -> Call {
        let capture = broker.recorder.begin(body);
        Call { broker, capture: Some(capture), is_complete: false }
    }

    fn streaming(&mut self, is_stream: bool) {
        if let Some(capture) = &mut self.capture {
            capture.streaming(is_stream);
        }
    }

    fn chunk(&mut self, bytes: &[u8]) {
        if let Some(capture) = &mut self.capture {
            capture.chunk(bytes);
        }
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        if let Some(capture) = self.capture.take() {
            capture.end(self.is_complete);
            self.broker.settle_tokens();
        }
    }
}

/// A provider's answer whose head is there.
struct Begun {
    /// Its content type.
    kind: HeaderValue,
    body: Body,
    call: Call,
}

impl Begun {
    /// The answer for the client, whose body is read from the provider as the client takes it. It ends as the
    /// provider's does: one that breaks off, or grows past the limit, breaks the client's connection, as an answer that
    /// has begun cannot be refused any more and must not look complete.
    fn relay(self, ctx: Ctx, client: CancelGuard) -> Response<Body> {
        let relay = Relay { ctx, _client: client, body: self.body, is_open: true, call: self.call, relayed: 0 };
        let frames = stream::try_unfold(relay, |mut relay| async move {
            let next = relay.next().await;
            if let Ok(Some(chunk)) = next {
                return Ok(Some((Frame::data(chunk), relay)));
            }
            // The call is recorded before the client sees the answer end.
            drop(relay);
            if next.is_err() {
                // The connection breaks at once, so let it first write what it was given before.
                tokio::task::yield_now().await;
            }
            next.map(|_| None)
        });
        let mut response = Response::new(Body::new(StreamBody::new(frames)));
        response.headers_mut().insert(CONTENT_TYPE, self.kind);
        response.headers_mut().insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        response
    }
}

/// An answer on its way to the client.
struct Relay {
    ctx: Ctx,
    /// Cancels `ctx` when the answer is over or the client goes away.
    _client: CancelGuard,
    body: Body,
    /// Whether the answer goes on: its end has not been read and nothing broke it off.
    is_open: bool,
    call: Call,
    relayed: usize,
}

impl Relay {
    /// The next bytes of the answer; None at its end.
    async fn next(&mut self) -> base::Result<Option<Bytes>> {
        let next = self.read().await;
        self.is_open = matches!(next, Ok(Some(_)));
        self.call.is_complete = matches!(next, Ok(None));
        next
    }

    async fn read(&mut self) -> base::Result<Option<Bytes>> {
        let Some(chunk) = self.ctx.run(self.body.chunk()).await?? else { return Ok(None) };
        self.relayed += chunk.len();
        if self.relayed > ANSWER_BYTES {
            base::bail!("a model answer that is too long");
        }
        self.call.chunk(&chunk);
        Ok(Some(chunk))
    }
}

impl Drop for Relay {
    /// A client may go away as soon as it has the whole answer. One that is no event stream is complete only when its end
    /// has arrived by then (see [`Capture::end`]).
    fn drop(&mut self) {
        if self.is_open {
            self.call.is_complete = matches!(self.body.chunk().now_or_never(), Some(Ok(None)));
        }
    }
}

#[cfg(test)]
#[path = "gateway_tests.rs"]
mod gateway_tests;
