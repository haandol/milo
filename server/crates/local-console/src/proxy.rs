use async_trait::async_trait;
use bytes::Bytes;
use http::header::{self, HeaderMap, HeaderName};
use http::uri::{Authority, PathAndQuery, Scheme};
use http::{Request, Response, StatusCode, Uri};
use http_body_util::{BodyExt, Empty};
use httpapp::local::{self, Body, Service};
use httpc::{Client, HttpClient, Options};
use logging::Log;

/// Sends requests on to the API with the browser's Host, Origin and cookies, their path and query as they were sent.
pub(crate) struct Proxy {
    api: Authority,
    client: HttpClient,
    log: Log,
}

/// The headers that are about one connection, and those by which a proxy vouches for a sender: the console vouches for
/// nobody, so the API is not told what a client says in its name.
const LEFT_OUT: [HeaderName; 13] = [
    header::CONNECTION,
    HeaderName::from_static("proxy-connection"),
    HeaderName::from_static("keep-alive"),
    header::PROXY_AUTHENTICATE,
    header::PROXY_AUTHORIZATION,
    header::TE,
    header::TRAILER,
    header::TRANSFER_ENCODING,
    header::UPGRADE,
    header::FORWARDED,
    HeaderName::from_static("x-forwarded-for"),
    HeaderName::from_static("x-forwarded-host"),
    HeaderName::from_static("x-forwarded-proto"),
];

impl Proxy {
    pub(crate) fn new(api: Authority, log: Log) -> Proxy {
        Proxy { api, client: HttpClient::new(Options::default()), log }
    }

    /// The API's answer; None when it has none.
    async fn pass_on(&self, request: Request<Body>) -> Option<Response<httpc::Body>> {
        let (mut head, body) = request.into_parts();
        head.uri = self.target(&head.uri)?;
        leave_out(&mut head.headers);
        // The length is that of the body that is sent on.
        head.headers.remove(header::CONTENT_LENGTH);
        head.version = http::Version::HTTP_11;
        let body = Bytes::from(local::read(body).await.ok()?);
        self.client.send(Request::from_parts(head, body)).await.ok()
    }

    fn target(&self, sent: &Uri) -> Option<Uri> {
        let path = sent.path_and_query().cloned().unwrap_or(PathAndQuery::from_static("/"));
        Uri::builder().scheme(Scheme::HTTP).authority(self.api.clone()).path_and_query(path).build().ok()
    }
}

#[async_trait]
impl Service for Proxy {
    async fn answer(&self, request: Request<Body>) -> Response<Body> {
        let Some(mut answer) = self.pass_on(request).await else {
            // The cause stays out of the log; the API's own log says why it did not answer.
            self.log.warn("milo_console_api_unavailable", &[]);
            let mut answer = Response::new(Empty::new().map_err(|never| match never {}).boxed_unsync());
            *answer.status_mut() = StatusCode::BAD_GATEWAY;
            return answer;
        };
        leave_out(answer.headers_mut());
        answer.map(|body| body.map_err(Into::into).boxed_unsync())
    }
}

/// Removes the headers that are not passed on, those the Connection header names among them.
fn leave_out(headers: &mut HeaderMap) {
    let named: Vec<HeaderName> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .filter_map(|name| name.trim().parse().ok())
        .collect();
    for name in named.iter().chain(&LEFT_OUT) {
        headers.remove(name);
    }
}
