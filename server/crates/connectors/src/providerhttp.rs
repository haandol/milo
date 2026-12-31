//! The client every connector to a provider's JSON API over HTTP sends through. It reaches only the origins the operator
//! allowed, gives credentials to no redirect, bounds each request's time and the size of its answer, and answers a fixed
//! category of failure instead of the provider's text.

use std::sync::Arc;
use std::time::Duration;

use base::{Result, bail, err};
use bytes::Bytes;
use ctx::Ctx;
use domain::{Code, Failure, ensure, fail};
use http::header::{ACCEPT, CONTENT_TYPE};
use http::{HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode};
use httpc::Body;
use jsjson::{Value, parse_bytes, stringify};
use uri::Url;

use crate::source::Authority;
use crate::values::{NotAbsoluteUrl, origin, parse_web_url};

/// How long one provider request may take, the reading of its answer included.
pub const TIMEOUT: Duration = Duration::from_secs(15);

/// The largest provider answer that is read.
pub const MAX_BYTES: usize = 16 * 1024 * 1024;

/// The context one provider request runs under: it ends after [`TIMEOUT`], or sooner when `ctx` does.
pub fn bounded(ctx: &Ctx) -> Ctx {
    ctx.with_timeout(TIMEOUT)
}

/// Sends provider requests to allowed origins.
pub struct Client {
    http: Arc<dyn httpc::Client>,
    allowed_origins: Vec<String>,
    allow_loopback: bool,
}

/// The headers a connector sends with a request, its credential among them.
pub type Headers = [(&'static str, String)];

/// What a request does beyond reading a resource.
#[derive(Default)]
pub struct Options<'a> {
    pub method: Method,
    /// Sent as JSON.
    pub body: Option<Value>,
    /// Whether the request changes provider state; None means every method but GET and HEAD does. A changing request that
    /// failed without a clear answer is `outcome_unknown` and is never sent again; a read is `provider_unavailable`.
    pub mutating: Option<bool>,
    /// Answers null for a 404.
    pub missing: bool,
    /// Checked right before the request is sent; its failure keeps the request unsent.
    pub authority: Option<&'a dyn Authority>,
    /// Whether the body of a 400 answer refuses the credential, as a GraphQL server answers an operation the credential
    /// may not perform: such an answer is `provider_denied`. Any other 400 answer stays as unclear as without it.
    pub denied: Option<fn(&Value) -> bool>,
}

/// What a provider answered to a request that succeeded.
#[derive(Debug)]
pub struct Answer {
    /// A success, or 404 for a request that takes it as nothing there (see [`Options::missing`]).
    pub status: StatusCode,
    pub headers: HeaderMap,
    /// The JSON it answered; null when it answered nothing.
    pub value: Value,
}

impl Client {
    /// A client for the allowed origins. With `allow_loopback` plain HTTP to `127.0.0.1`, `localhost` or `[::1]` is allowed
    /// too, for local providers.
    pub fn new(http: Arc<dyn httpc::Client>, allowed_origins: Vec<String>, allow_loopback: bool) -> Client {
        Client { http, allowed_origins, allow_loopback }
    }

    /// The origin of `text` when it is an allowed one, without credentials and over HTTPS, or over loopback HTTP where that
    /// is allowed. Another one is `invalid_input`; a text that is no URL is an error of no public category.
    pub fn validate_origin(&self, text: &str) -> Result<String> {
        let url = parse_web_url(text)?;
        let origin = origin(&url);
        ensure(url.user().is_none() && self.allowed_origins.contains(&origin), Code::InvalidInput)?;
        let loopback = matches!(&*url.hostname(), "127.0.0.1" | "localhost" | "::1");
        let private = url.scheme() == "https" || self.allow_loopback && url.scheme() == "http" && loopback;
        ensure(private, Code::InvalidInput)?;
        Ok(origin)
    }

    /// Sends one request to `path` on `origin` and answers its JSON, null for none.
    ///
    /// No redirect is followed, and a request without a clear answer is not sent again (see [`Options::mutating`]). 401 and
    /// 403 are `provider_denied`; 405, 409, 412 and 422 are `conflict`.
    pub async fn request(
        &self,
        ctx: &Ctx,
        origin: &str,
        path: &str,
        headers: &Headers,
        options: Options<'_>,
    ) -> Result<Value> {
        Ok(self.answer(ctx, origin, path, headers, options).await?.value)
    }

    /// [`Client::request`] for a caller that reads the answer's headers too.
    pub async fn answer(
        &self,
        ctx: &Ctx,
        origin: &str,
        path: &str,
        headers: &Headers,
        options: Options<'_>,
    ) -> Result<Answer> {
        let target = self.target(origin, path)?;
        let is_read = matches!(options.method, Method::GET | Method::HEAD);
        let unclear =
            if options.mutating.unwrap_or(!is_read) { Code::OutcomeUnknown } else { Code::ProviderUnavailable };
        // A failure of no public category says nothing of whether the request had an effect.
        let answer = self.send(ctx, &target, headers, options).await;
        answer.map_err(|error| if error.has::<Failure>() { error } else { unclear.error() })
    }

    /// The URL of `path` on `origin`; a path that leads to another origin is `invalid_input`.
    fn target(&self, text: &str, path: &str) -> Result<Url> {
        let base = self.validate_origin(text)?;
        let reference = uri::parse(path).map_err(|_| NotAbsoluteUrl)?;
        let target = uri::parse(&base)?.resolve_reference(&reference);
        ensure(origin(&target) == base, Code::InvalidInput)?;
        Ok(target)
    }

    async fn send(&self, ctx: &Ctx, target: &Url, headers: &Headers, options: Options<'_>) -> Result<Answer> {
        // Not under the request's time limit: the check may wait for the store.
        if let Some(authority) = options.authority {
            authority.check(ctx).await?;
        }
        let request = written(target, headers, options.method, options.body.as_ref())?;
        let exchange = async {
            let (head, body) = self.http.send(request).await?.into_parts();
            let value = read(head.status, body, options.missing, options.denied).await?;
            Ok(Answer { status: head.status, headers: head.headers, value })
        };
        bounded(ctx).run(exchange).await?
    }

    /// The items of every numbered page of 100 of `path`, up to its first short page. An answer that is no list and a
    /// thousandth page that is full are `provider_unavailable`.
    pub async fn pages(&self, ctx: &Ctx, origin: &str, path: &str, headers: &Headers) -> Result<Vec<Value>> {
        let mut items = Vec::new();
        for number in 1..=1000 {
            let page = self.page(ctx, origin, path, headers, number).await?;
            let is_last = page.len() < 100;
            items.extend(page);
            if is_last {
                return Ok(items);
            }
        }
        fail(Code::ProviderUnavailable)
    }

    /// The items of the first page of 100 of `path`. An answer that is no list is `provider_unavailable`.
    pub async fn first_page(&self, ctx: &Ctx, origin: &str, path: &str, headers: &Headers) -> Result<Vec<Value>> {
        self.page(ctx, origin, path, headers, 1).await
    }

    async fn page(
        &self,
        ctx: &Ctx,
        origin: &str,
        path: &str,
        headers: &Headers,
        number: usize,
    ) -> Result<Vec<Value>> {
        let separator = if path.contains('?') { '&' } else { '?' };
        let path = format!("{path}{separator}per_page=100&page={number}");
        match self.request(ctx, origin, &path, headers, Options::default()).await? {
            Value::Array(items) => Ok(items),
            _ => fail(Code::ProviderUnavailable),
        }
    }
}

fn written(target: &Url, headers: &Headers, method: Method, body: Option<&Value>) -> Result<Request<Bytes>> {
    let mut request = Request::new(Bytes::new());
    *request.method_mut() = method;
    *request.uri_mut() = httpc::target(target)?;
    let sent = request.headers_mut();
    sent.insert(ACCEPT, HeaderValue::from_static("application/json"));
    for (name, value) in headers {
        // A credential beyond ASCII is sent as it is, so that the provider refuses it, not Milo.
        let mut value = HeaderValue::from_bytes(value.as_bytes())?;
        // Any of them may be the credential, which no debug output shows then.
        value.set_sensitive(true);
        sent.insert(HeaderName::try_from(*name)?, value);
    }
    if let Some(body) = body {
        sent.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        *request.body_mut() = stringify(body)?.into();
    }
    Ok(request)
}

/// The JSON of an answer with this status, or its category of failure; an error of no public category for an answer that
/// is not clear, a redirect among them.
async fn read(status: StatusCode, body: Body, missing: bool, denied: Option<fn(&Value) -> bool>) -> Result<Value> {
    match status.as_u16() {
        404 if missing => Ok(Value::Null),
        401 | 403 => fail(Code::ProviderDenied),
        405 | 409 | 412 | 422 => fail(Code::Conflict),
        400 => {
            if let Some(denied) = denied {
                let refusal = read_json(body).await.is_ok_and(|answer| !answer.is_null() && denied(&answer));
                ensure(!refusal, Code::ProviderDenied)?;
            }
            Err(err!("a request the provider does not understand"))
        }
        204 => Ok(Value::Null),
        200..=299 => read_json(body).await,
        _ => bail!("an answer with the status {status}"),
    }
}

/// The JSON of a body, null for an empty one. A body over [`MAX_BYTES`] fails.
async fn read_json(body: Body) -> Result<Value> {
    let bytes = body.read_all(MAX_BYTES).await?;
    if bytes.is_empty() {
        return Ok(Value::Null);
    }
    Ok(parse_bytes(&bytes)?)
}
