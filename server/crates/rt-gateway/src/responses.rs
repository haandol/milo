//! The backend for development: an OpenAI Responses endpoint behind a bearer key.

use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use base::ResultExt;
use bytes::Bytes;
use ctx::Ctx;
use domain::{Code, ensure};
use http::header::{AUTHORIZATION, CONTENT_TYPE};
use http::{HeaderValue, Method, Request, Response};
use httpc::{Body, Client, HttpClient};
use rt_grants::urls::{has_credentials, is_loopback_url, origin, parse_absolute};
use uri::Url;

use crate::Backend;

/// The only Responses endpoint a production key goes to.
const OPENAI_ENDPOINT: &str = "https://api.openai.com/v1/";

/// The most bytes of a model's description a probe reads.
const DESCRIPTION_BYTES: usize = 64 * 1024;

/// Reads the bearer key of an endpoint, from a local file or from memory.
pub type LoadKey = Arc<dyn Fn() -> base::Result<String> + Send + Sync>;

pub struct ResponsesKeyOptions {
    /// The configured model, which the backend verifies and serves.
    pub model: String,
    /// Called on every probe and never earlier.
    pub load_key: LoadKey,
    /// The base URL of the API, which ends in a slash; None is OpenAI's.
    pub endpoint: Option<String>,
    /// Lets the endpoint be a plain HTTP loopback URL, for tests and local development.
    pub allow_local_test_urls: bool,
}

/// An OpenAI Responses endpoint behind a bearer key. Each probe reads the key again and checks the endpoint; requests go
/// with what the latest probe read, or with what the first of them reads when none ran.
pub struct ResponsesKeyBackend {
    options: ResponsesKeyOptions,
    client: Arc<dyn Client>,
    authorized: Mutex<Option<Authorized>>,
}

/// A checked endpoint with the header that authenticates its requests.
#[derive(Clone)]
struct Authorized {
    endpoint: Url,
    bearer: HeaderValue,
}

impl ResponsesKeyBackend {
    /// Reads no key and checks nothing until it is used.
    pub fn new(options: ResponsesKeyOptions) -> ResponsesKeyBackend {
        ResponsesKeyBackend { options, client: provider_client(), authorized: Mutex::default() }
    }

    /// Reads the key and checks the endpoint. A failure of the key's loader is answered as it is. An endpoint that is not
    /// allowed is `invalid_input`; an empty key or model, or a key across lines, is `not_ready`.
    fn authorize(&self) -> base::Result<Authorized> {
        let key = (self.options.load_key)()?;
        let endpoint = parse_absolute(self.options.endpoint.as_deref().unwrap_or(OPENAI_ENDPOINT))
            .filter(|endpoint| self.is_allowed(endpoint))
            .ok_or(Code::InvalidInput)?;
        let is_ready = !key.is_empty() && !self.options.model.is_empty() && !key.contains(['\r', '\n']);
        ensure(is_ready, Code::NotReady)?;
        let mut bearer =
            HeaderValue::from_bytes(format!("Bearer {key}").as_bytes()).map_err(|_| Code::ToolUnavailable)?;
        bearer.set_sensitive(true);
        let authorized = Authorized { endpoint, bearer };
        *self.authorized.lock().unwrap_or_else(PoisonError::into_inner) = Some(authorized.clone());
        Ok(authorized)
    }

    /// Whether the key may go to the endpoint: OpenAI's or an allowed loopback URL, with nothing but a path that ends in
    /// a slash.
    fn is_allowed(&self, endpoint: &Url) -> bool {
        let path = endpoint.escaped_path();
        let is_plain = !has_credentials(endpoint)
            && endpoint.fragment().is_empty()
            && endpoint.raw_query().is_empty()
            && path.ends_with('/');
        let is_openai = format!("{}{path}", origin(endpoint)) == OPENAI_ENDPOINT;
        is_plain && (is_openai || (self.options.allow_local_test_urls && is_loopback_url(endpoint)))
    }

    /// The id the endpoint gives the configured model.
    async fn described_id(&self, ctx: &Ctx, authorized: &Authorized) -> base::Result<String> {
        let model = js::encode_uri_component(&self.options.model);
        let request = authorized.request(Method::GET, &format!("models/{model}"), Bytes::new())?;
        let answer = ctx.run(self.client.send(request)).await??;
        ensure(answer.status().is_success(), Code::ToolUnavailable)?;
        let description = ctx.run(answer.into_body().read_all(DESCRIPTION_BYTES)).await??;
        let description = jsjson::parse_bytes(&description)?;
        let id = description.member("id").as_js().ok_or(Code::ToolUnavailable)?;
        Ok(id.well_formed().into_owned())
    }
}

impl Authorized {
    /// A request for a path below the endpoint.
    fn request(&self, method: Method, path: &str, body: Bytes) -> base::Result<Request<Bytes>> {
        let target = httpc::target(&self.endpoint.resolve_reference(&uri::parse(path)?))?;
        Request::builder()
            .method(method)
            .uri(target)
            .header(AUTHORIZATION, &self.bearer)
            .body(body)
            .context("a request of a model")
    }
}

#[async_trait]
impl Backend for ResponsesKeyBackend {
    /// Verifies that the endpoint describes the configured model. An endpoint that refuses, answers too much or describes
    /// another model is `tool_unavailable`.
    async fn probe(&self, ctx: &Ctx) -> base::Result<()> {
        let authorized = self.authorize()?;
        let id = self.described_id(ctx, &authorized).await.map_err(|_| Code::ToolUnavailable)?;
        ensure(id == self.options.model, Code::ToolUnavailable)
    }

    async fn respond(&self, ctx: &Ctx, request: Bytes) -> base::Result<Response<Body>> {
        let latest = self.authorized.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let authorized = latest.map_or_else(|| self.authorize(), Ok)?;
        let mut request = authorized.request(Method::POST, "responses", request)?;
        request.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        Ok(ctx.run(self.client.send(request)).await??)
    }
}

/// The client of the model providers. Like the supervisor's other provider calls, it ignores the proxies the environment
/// names.
pub(crate) fn provider_client() -> Arc<dyn Client> {
    Arc::new(HttpClient::new(httpc::Options { gzip: true, ..httpc::Options::default() }))
}
