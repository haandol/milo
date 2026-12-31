use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use bytes::Bytes;
use futures::FutureExt;
use futures::future::BoxFuture;
use http::Method;

use base::{Error, Result, err};
use ctx::Ctx;
use domain::Code;
use jsjson::obj;

use crate::request::{Matched, Params};
use crate::response::JSON;
use crate::url::{decode_uri_component, route_path};
use crate::{Answer, Check, Handler, Header, Reply, Request, Response};

/// The policy every answer carries.
pub const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
     img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'";

/// How long an answer waits for the announcement of its change. It waits at all because a function is frozen once it
/// answered; a send that takes longer is let go, and the scheduled pass finds the committed change.
const WAKE_WAIT: Duration = Duration::from_millis(500);

/// Announces a committed change.
pub type Wake = Arc<dyn Fn(&Ctx) -> BoxFuture<'_, Result<()>> + Send + Sync>;

/// Starts to track what a request changes: the context to serve it under, and what tells once it was served whether it
/// changed something the control loop reacts to.
pub type Changes = Arc<dyn Fn(&Ctx) -> (Ctx, Changed) + Send + Sync>;
pub type Changed = Box<dyn Fn() -> bool + Send + Sync>;

/// How an [`App`] answers.
#[derive(Clone)]
pub struct Options {
    /// The origins an unsafe request with an Origin header may come from.
    pub web_origins: Vec<String>,
    /// Announces a change after a successful unsafe request. An answer waits for it for at most half a second and
    /// ignores its failure.
    pub wake: Option<Wake>,
    /// Without it every successful unsafe request is announced.
    pub changes: Option<Changes>,
    /// Answers an unknown path under /api/ with the public failure `not_found` instead of the route's name.
    pub api_not_found: bool,
    /// The clock of the Date header, in milliseconds since the epoch.
    pub now: Arc<dyn Fn() -> i64 + Send + Sync>,
    /// The own text of a public failure that people read instead of its category's. Only a failure whose text Milo
    /// fixes or that names Milo's own rules has one, never a provider's or an internal error.
    pub message: fn(&Error) -> Option<String>,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            web_origins: Vec::new(),
            wake: None,
            changes: None,
            api_not_found: false,
            now: Arc::new(base::system_now),
            message: |_| None,
        }
    }
}

struct Route {
    method: Method,
    pattern: String,
    handler: Box<dyn Handler>,
}

impl Route {
    /// The path parameters when the path has the route's pattern, and how many segments the pattern states literally.
    fn params(&self, path: &str) -> Option<(usize, Params)> {
        if self.pattern.split('/').count() != path.split('/').count() {
            return None;
        }
        let (mut literal, mut params) = (0, Params::new());
        for (expected, segment) in self.pattern.split('/').zip(path.split('/')) {
            match expected.strip_prefix(':') {
                Some(_) if segment.is_empty() => return None,
                Some(name) => {
                    let value = decode_uri_component(segment).unwrap_or_else(|| segment.to_owned());
                    params.insert(name.to_owned(), value);
                }
                None if expected == segment => literal += 1,
                None => return None,
            }
        }
        Some((literal, params))
    }
}

/// The routes registered on it, behind the guards every request passes.
pub struct App {
    options: Options,
    routes: Vec<Route>,
    pre_handler: Option<Arc<dyn Check>>,
    response_check: Option<Arc<dyn Check>>,
}

impl App {
    pub fn new(options: Options) -> App {
        App { options, routes: Vec::new(), pre_handler: None, response_check: None }
    }

    /// Sets the check that runs before the handler of every request, one that no route matches included.
    pub fn set_pre_handler(&mut self, check: Arc<dyn Check>) {
        self.pre_handler = Some(check);
    }

    /// Sets the check of every answer below 400. It runs once the change was announced; its failure replaces the
    /// status and the body, and the other headers stay.
    pub fn set_response_check(&mut self, check: Arc<dyn Check>) {
        self.response_check = Some(check);
    }

    /// Registers a route. A segment ":name" of the pattern is a path parameter. A GET route also serves HEAD.
    pub fn handle(&mut self, method: Method, pattern: &str, handler: impl Handler + 'static) {
        self.routes.push(Route { method, pattern: pattern.to_owned(), handler: Box::new(handler) });
    }

    /// The registered routes as "METHOD /pattern".
    pub fn routes(&self) -> Vec<String> {
        self.routes.iter().map(|route| format!("{} {}", route.method, route.pattern)).collect()
    }

    /// The route of the method and the decoded path: the one with the most literal segments, and among those the one
    /// registered first.
    fn find(&self, method: &Method, path: &str) -> Option<(&Route, Params)> {
        let method = if method == Method::HEAD { &Method::GET } else { method };
        let mut best: Option<(usize, &Route, Params)> = None;
        for route in self.routes.iter().filter(|route| route.method == *method) {
            if let Some((literal, params)) = route.params(path)
                && best.as_ref().is_none_or(|(most, ..)| literal > *most)
            {
                best = Some((literal, route, params));
            }
        }
        best.map(|(_, route, params)| (route, params))
    }

    /// Answers one request: the Origin check, the body, the check before the handler, the route or the not-found
    /// answer, then the guards of the answer.
    ///
    /// The caller awaits it to its end: a request that is dropped halfway leaves what its handler was writing.
    pub async fn serve(&self, ctx: &Ctx, mut request: Request) -> Answer {
        let Some(path) = route_path(request.path()) else {
            return self.bad_url(&request.url);
        };
        let route = self.find(&request.method, &path).map(|(route, params)| {
            request.matched(Matched { pattern: route.pattern.clone(), params });
            route
        });
        let wake = self.options.wake.as_ref().filter(|_| !request.is_safe());
        let (served, changed) = match (wake, &self.options.changes) {
            (Some(_), Some(changes)) => {
                let (served, changed) = changes(ctx);
                (served, Some(changed))
            }
            _ => (ctx.clone(), None),
        };

        let mut response = Response::default();
        let outcome = unwinding(self.dispatch(&served, route, &mut request, &mut response)).await;
        let mut body = outcome.unwrap_or_else(|error| self.fail(&mut response, &error, JSON));
        if let Some(wake) = wake
            && response.status() < 400
            && changed.is_none_or(|changed| changed())
        {
            announce(ctx, wake.clone()).await;
        }
        if let Some(check) = &self.response_check
            && response.status() < 400
            && let Err(error) = unwinding(check.check(&served, &request)).await
        {
            body = self.fail(&mut response, &error, "application/json");
        }

        response.set_header("x-content-type-options", "nosniff");
        response.set_header("referrer-policy", "no-referrer");
        response.set_header("cache-control", "no-store");
        response.set_header("content-security-policy", CONTENT_SECURITY_POLICY);
        response.set_header("date", self.date());
        response.answer(if request.method == Method::HEAD { Bytes::new() } else { body })
    }

    async fn dispatch(
        &self,
        ctx: &Ctx,
        route: Option<&Route>,
        request: &mut Request,
        response: &mut Response,
    ) -> Result<Bytes> {
        if let Some(origin) = request.header("origin").filter(|origin| !origin.is_empty() && !request.is_safe()) {
            domain::ensure(self.options.web_origins.iter().any(|allowed| allowed == origin), Code::Forbidden)?;
        }
        request.read_body()?;
        if let Some(check) = &self.pre_handler {
            check.check(ctx, request).await?;
        }
        let reply = match route {
            Some(route) => route.handler.handle(ctx, request, response).await?,
            None => self.not_found(request, response),
        };
        response.reply(reply)
    }

    /// Makes the response the public failure of the error and answers its body: the category and the text people read,
    /// never the text of an internal error.
    fn fail(&self, response: &mut Response, error: &Error, content_type: &str) -> Bytes {
        let code = domain::code_of(error);
        let own = if code == Code::InternalError { None } else { (self.options.message)(error) };
        let message = own.unwrap_or_else(|| code.message().to_owned());
        response.set_status(code.status());
        response.set_header("content-type", content_type);
        obj! { "error" => obj! { "code" => code.as_str(), "message" => message } }.to_json().into()
    }

    fn not_found(&self, request: &Request, response: &mut Response) -> Reply {
        response.set_status(404);
        let answer = if self.options.api_not_found && request.url.starts_with("/api/") {
            let code = Code::NotFound;
            obj! { "error" => obj! { "code" => code.as_str(), "message" => code.message() } }
        } else {
            obj! {
                "message" => format!("Route {}:{} not found", request.method, request.url),
                "error" => "Not Found",
                "statusCode" => 404,
            }
        };
        answer.into()
    }

    /// The answer to a path that does not decode. No check sees the request and no guard is on the answer.
    fn bad_url(&self, url: &str) -> Answer {
        let body = obj! {
            "error" => "Bad Request",
            "code" => "FST_ERR_BAD_URL",
            "message" => format!("'{url}' is not a valid url component"),
            "statusCode" => 400,
        };
        Answer {
            status: 400,
            headers: vec![
                Header { name: "content-type", value: "application/json".to_owned() },
                Header { name: "date", value: self.date() },
            ],
            cookies: Vec::new(),
            body: body.to_json().into(),
        }
    }

    /// The value of the Date header.
    fn date(&self) -> String {
        let millis = u64::try_from((self.options.now)()).unwrap_or_default();
        httpdate::fmt_http_date(UNIX_EPOCH + Duration::from_millis(millis))
    }
}

/// Awaits the work of one request; its panic is a failure of this request alone.
pub(crate) async fn unwinding<T>(work: impl Future<Output = Result<T>>) -> Result<T> {
    AssertUnwindSafe(work)
        .catch_unwind()
        .await
        .unwrap_or_else(|_| Err(err!("httpapp: panic while serving a request")))
}

/// Announces a change and waits for that for at most [`WAKE_WAIT`]. The request's end does not end the announcement.
async fn announce(ctx: &Ctx, wake: Wake) {
    let ctx = ctx.without_cancel().with_timeout(WAKE_WAIT);
    let sending = ctx.clone();
    // An announcement that failed loses nothing: the change is committed and the scheduled pass finds it.
    let _ = ctx.settle(async move { unwinding(wake(&sending)).await }).await;
}
