//! The client that sends requests over the network.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use http::header::{ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_LENGTH, PROXY_AUTHORIZATION, RANGE, USER_AGENT};
use http::{HeaderMap, HeaderValue, Method, Request, Response, Uri};
use http_body_util::Full;
use hyper_util::client::legacy;
use hyper_util::rt::{TokioExecutor, TokioTimer};

use crate::connect::Connector;
use crate::proxies::Proxies;
use crate::{Body, Client, Error};

/// A connection that was idle for longer is not used again. Servers close idle connections after five seconds and more,
/// and a function that is frozen between two invocations does not see them do it: its next request would be lost on a
/// connection that is gone.
const IDLE_TIMEOUT: Duration = Duration::from_secs(4);

/// How many headers an answer may have, and how large they may be together over HTTP/2: above what any provider sends,
/// where the library's own limits (100 and 16 KiB) are near to answers with long policies, cookies and links.
const MAX_HEADERS: usize = 1000;
const MAX_HEADER_BYTES: u32 = 1 << 20;

/// What a client does beyond sending requests.
#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    /// Goes through the proxies `HTTPS_PROXY`, `HTTP_PROXY` and `NO_PROXY` name.
    pub environment_proxies: bool,
    /// Asks for bodies in gzip format and decompresses them: their answers state neither an encoding nor a length.
    /// Requests that state an encoding or a range themselves get what they asked for.
    pub gzip: bool,
}

/// Sends requests over HTTP/1.1, or HTTP/2 where the server prefers it in the TLS handshake, on connections it keeps for
/// a few seconds. Its connections belong to the Tokio runtime its first requests ran on.
pub struct HttpClient {
    client: legacy::Client<Connector, Full<Bytes>>,
    proxies: Arc<Proxies>,
    gzip: bool,
}

impl HttpClient {
    pub fn new(options: Options) -> HttpClient {
        let proxies = if options.environment_proxies { Proxies::from_environment() } else { Proxies::default() };
        HttpClient::with_proxies(proxies, options.gzip)
    }

    #[doc(hidden)]
    pub fn with_proxies(proxies: Proxies, gzip: bool) -> HttpClient {
        let proxies = Arc::new(proxies);
        let client = legacy::Client::builder(TokioExecutor::new())
            .pool_idle_timeout(IDLE_TIMEOUT)
            .pool_timer(TokioTimer::new())
            .http1_max_headers(MAX_HEADERS)
            .http2_max_header_list_size(MAX_HEADER_BYTES)
            .build(Connector::new(proxies.clone()));
        HttpClient { client, proxies, gzip }
    }

    /// States who asks to a proxy that forwards the request; one that only passes the bytes on is told by the connector.
    fn authorize(&self, target: &Uri, headers: &mut HeaderMap) {
        if let Some(proxy) = self.proxies.of(target)
            && proxy.forwards(target)
            && let Some(authorization) = proxy.authorization()
        {
            headers.insert(PROXY_AUTHORIZATION, authorization);
        }
    }
}

#[async_trait]
impl Client for HttpClient {
    async fn send(&self, mut request: Request<Bytes>) -> Result<Response<Body>, Error> {
        let target = request.uri().clone();
        let is_head = request.method() == Method::HEAD;
        let headers = request.headers_mut();
        headers.entry(USER_AGENT).or_insert(HeaderValue::from_static("milo"));
        self.authorize(&target, headers);
        let gunzip =
            self.gzip && !is_head && !headers.contains_key(ACCEPT_ENCODING) && !headers.contains_key(RANGE);
        if gunzip {
            headers.insert(ACCEPT_ENCODING, HeaderValue::from_static("gzip"));
        }
        let answer = self.client.request(request.map(Full::new)).await.map_err(unanswered)?;
        let (mut head, body) = answer.into_parts();
        let body = Body::new(body);
        let is_gzip = |encoding: &HeaderValue| encoding.as_bytes().eq_ignore_ascii_case(b"gzip");
        if !gunzip || !head.headers.get(CONTENT_ENCODING).is_some_and(is_gzip) {
            return Ok(Response::from_parts(head, body));
        }
        head.headers.remove(CONTENT_ENCODING);
        head.headers.remove(CONTENT_LENGTH);
        Ok(Response::from_parts(head, body.gunzip()))
    }
}

/// A request that got no connection, or whose connection was gone before anything of it was written, was not sent.
fn unanswered(error: legacy::Error) -> Error {
    let source = std::error::Error::source(&error).and_then(|source| source.downcast_ref::<hyper::Error>());
    let unsent = error.connect_info().is_none() || source.is_some_and(hyper::Error::is_canceled);
    let cause = base::Error::because(reason(&error), []);
    if unsent { Error::unsent(cause) } else { Error::unanswered(cause) }
}

/// The innermost cause, which says what happened; the outer ones say only that a request failed.
fn reason(error: &legacy::Error) -> String {
    let mut cause: &dyn std::error::Error = error;
    while let Some(source) = cause.source() {
        cause = source;
    }
    cause.to_string()
}
