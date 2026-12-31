//! The HTTP server of a local installation, where no gateway stands in front.
//!
//! What it serves is a [`Service`]: an [`App`], a [`Console`](crate::Console) before one, or a proxy.

use std::convert::Infallible;
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use http::header::{self, HeaderMap};
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::server::graceful::GracefulShutdown;
use tokio::net::{TcpListener, lookup_host};

use ctx::{Ctx, Settled};

use crate::{App, BODY_LIMIT, Headers, Request};

/// A body as it is received or sent.
pub type Body = UnsyncBoxBody<Bytes, Box<dyn std::error::Error + Send + Sync>>;

/// How long a client may take to send the head of a request.
const HEAD_WAIT: Duration = Duration::from_secs(10);
/// How long the requests that are being served may take once the server was asked to stop.
const STOP_WAIT: Duration = Duration::from_secs(5);
/// How much of a body is received at most.
const RECEIVED_LIMIT: usize = 8 * BODY_LIMIT;
/// The pause after a connection could not be accepted, such as for want of file descriptors.
const ACCEPT_PAUSE: Duration = Duration::from_millis(50);

/// Answers the requests of a local server.
#[async_trait]
pub trait Service: Send + Sync {
    async fn answer(&self, request: http::Request<Body>) -> http::Response<Body>;
}

/// Listens on the address, `host:port`. A name may have an IPv6 and an IPv4 address, as `localhost` does, and the listener is
/// on one of them alone: on the IPv4 one if it can be, which is where clients that do not resolve the name look for it.
pub async fn listen(address: &str) -> std::io::Result<TcpListener> {
    let mut addresses: Vec<_> = lookup_host(address).await?.collect();
    addresses.sort_by_key(|address| address.is_ipv6());
    TcpListener::bind(&*addresses).await
}

/// Serves HTTP/1 on the listener until `stop` is over, then waits for the requests that are being served for a few
/// seconds. The caller binds the listener, and with it decides who reaches the service.
///
/// Each request is served by a task of its own, so a client that hangs up ends nothing halfway.
pub async fn serve(listener: TcpListener, service: Arc<dyn Service>, stop: impl Future<Output = ()>) {
    let mut http = http1::Builder::new();
    // A client that has sent its request may end its side before it reads the answer. A connection that it left altogether
    // also lasts until its request is served, so a server that stops waits for that request too.
    http.timer(TokioTimer::new()).header_read_timeout(HEAD_WAIT).half_close(true);
    let connections = GracefulShutdown::new();
    let mut stop = pin!(stop);
    loop {
        let accepted = tokio::select! {
            accepted = listener.accept() => accepted,
            () = &mut stop => break,
        };
        let Ok((stream, _)) = accepted else {
            tokio::time::sleep(ACCEPT_PAUSE).await;
            continue;
        };
        // Without it a small answer may wait for the client's next packet; the answer is right either way.
        let _ = stream.set_nodelay(true);
        let service = service.clone();
        let answer = service_fn(move |request| answer(service.clone(), request));
        tokio::spawn(connections.watch(http.serve_connection(TokioIo::new(stream), answer)));
    }
    drop(listener);
    let _ = tokio::time::timeout(STOP_WAIT, connections.shutdown()).await;
}

async fn answer(
    service: Arc<dyn Service>,
    request: http::Request<Incoming>,
) -> Result<http::Response<Body>, Infallible> {
    let request = request.map(|body| body.map_err(Into::into).boxed_unsync());
    Ok(Settled::spawn(async move { service.answer(request).await }).join().await)
}

/// A body that is there already.
fn whole(body: Bytes) -> Body {
    Full::new(body).map_err(|never| match never {}).boxed_unsync()
}

/// An answer of a status and a body of bytes.
pub(crate) fn respond(status: http::StatusCode, body: impl Into<Bytes>) -> http::Response<Body> {
    let mut response = http::Response::new(whole(body.into()));
    *response.status_mut() = status;
    response
}

#[async_trait]
impl Service for App {
    async fn answer(&self, request: http::Request<Body>) -> http::Response<Body> {
        let (head, body) = request.into_parts();
        let Ok(body) = read(body).await else {
            return respond(http::StatusCode::BAD_REQUEST, "");
        };
        let url = head.uri.path_and_query().map_or("/", |target| target.as_str());
        let request = Request::new(head.method, url, joined(&head.headers), body);
        match self.serve(&Ctx::background(), request).await.into_http() {
            Ok(mut response) => {
                let length = response.body().len();
                response.headers_mut().insert(header::CONTENT_LENGTH, length.into());
                response.map(whole)
            }
            Err(_) => respond(http::StatusCode::INTERNAL_SERVER_ERROR, ""),
        }
    }
}

/// Reads a body, of one past the limit just enough for the application to refuse it. The rest of that is received and
/// dropped up to a bound, since a client that is cut off while it sends may never read the answer.
pub async fn read(mut body: Body) -> Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>> {
    let (mut kept, mut received) = (Vec::new(), 0);
    while received <= RECEIVED_LIMIT
        && let Some(frame) = body.frame().await
    {
        let data = frame?.into_data().unwrap_or_default();
        received += data.len();
        kept.extend_from_slice(&data[..data.len().min(BODY_LIMIT + 1 - kept.len())]);
    }
    Ok(kept)
}

/// The headers by name. Of a header that states one thing the first counts; the values of every other one are joined.
fn joined(headers: &HeaderMap) -> Headers {
    let value = |name: &header::HeaderName| {
        let mut values = headers.get_all(name).iter().map(|value| String::from_utf8_lossy(value.as_bytes()));
        if STATED_ONCE.contains(&name.as_str()) {
            return values.next().unwrap_or_default().into_owned();
        }
        values.collect::<Vec<_>>().join(if name == header::COOKIE { "; " } else { ", " })
    };
    headers.keys().map(|name| (name.as_str().to_owned(), value(name))).collect()
}

const STATED_ONCE: [&str; 18] = [
    "age",
    "authorization",
    "content-length",
    "content-type",
    "etag",
    "expires",
    "from",
    "host",
    "if-modified-since",
    "if-unmodified-since",
    "last-modified",
    "location",
    "max-forwards",
    "proxy-authorization",
    "referer",
    "retry-after",
    "server",
    "user-agent",
];
