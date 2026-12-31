//! The exporter of an installation on AWS.

use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use awsconf::{ProvideCredentials, SharedCredentialsProvider, canonical_query};
use bytes::Bytes;
use ctx::Ctx;
use futures::StreamExt;
use futures::stream::FuturesUnordered;
use http::{Request as HttpRequest, Response};
use httpc::{Body, HttpClient};
use jsjson::Object;

use crate::answer::{self, UNANSWERED};
use crate::otlp::{otlp_metrics, otlp_spans};
use crate::port::Port;
use crate::queue::{Queue, Request};
use crate::types::{AgentSpan, Batch, Point, Resource, Span, Value};

const ATTEMPTS: usize = 2;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// The most requests one flush has under way at once.
const PARALLEL_REQUESTS: usize = 4;

/// The most requests one trace request becomes when the endpoint refuses it and it is split to find the spans it
/// refuses: enough to single out one span among the most a request holds.
const SPLIT_REQUESTS: usize = 32;

/// What became of a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// The endpoint refused it for good (a 4xx other than throttling); it is not sent again.
    Rejected,
    /// It still failed after its finite attempts (throttling, a server error or no answer).
    Dropped,
    /// A PromQL query has no readable answer.
    QueryFailed,
}

impl Event {
    /// The event's name in the log.
    pub const fn as_str(self) -> &'static str {
        match self {
            Event::Rejected => "telemetry.rejected",
            Event::Dropped => "telemetry.dropped",
            Event::QueryFailed => "telemetry.query_failed",
        }
    }
}

/// What a request was about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    Metrics,
    Traces,
    Query,
}

/// A request the provider did not take. It never carries the answer's body, the query or the data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Failure {
    pub event: Event,
    pub signal: Signal,
    /// The HTTP status of the last answer; None when none came.
    pub status: Option<u16>,
    /// Milliseconds since the epoch.
    pub at: i64,
}

impl Failure {
    /// The failure as one word of a closed set: the signal and the status, `unanswered` without one.
    pub fn code(&self) -> String {
        let signal = match self.signal {
            Signal::Metrics => "metrics",
            Signal::Traces => "traces",
            Signal::Query => "query",
        };
        match self.status {
            Some(status) => format!("{signal}.{status}"),
            None => format!("{signal}.unanswered"),
        }
    }
}

pub struct Options {
    pub client: Arc<dyn httpc::Client>,
    /// The clock, in milliseconds since the epoch.
    pub now: Arc<dyn Fn() -> i64 + Send + Sync>,
    /// Told of each request the provider does not take. It never fails or delays the sending it describes.
    pub on_failure: Option<Arc<dyn Fn(Failure) + Send + Sync>>,
}

impl Default for Options {
    fn default() -> Options {
        let client = HttpClient::new(httpc::Options { environment_proxies: true, gzip: true });
        Options { client: Arc::new(client), now: Arc::new(base::system_now), on_failure: None }
    }
}

/// Exports metrics to the CloudWatch OTLP endpoint and spans to the X-Ray OTLP endpoint of one Region, signed, and reads
/// metrics back through CloudWatch's PromQL API. Data waits in a bounded queue; what keeps failing is dropped after
/// finite attempts and never reaches the caller.
pub struct CloudWatch {
    region: String,
    credentials: SharedCredentialsProvider,
    resource: Resource,
    client: Arc<dyn httpc::Client>,
    now: Arc<dyn Fn() -> i64 + Send + Sync>,
    on_failure: Option<Arc<dyn Fn(Failure) + Send + Sync>>,
    queue: Mutex<Queue>,
    /// Held by the flush that is running.
    flushing: tokio::sync::Mutex<()>,
}

/// What an endpoint did with a request.
enum Outcome {
    Delivered,
    /// Refused for good.
    Refused(u16),
    /// Still failing after its attempts, with the last answer's status.
    Dropped(Option<u16>),
}

/// A query without an answer to read: the status, if one came, and what people are told.
struct Unanswered {
    status: Option<u16>,
    reason: String,
}

impl CloudWatch {
    /// The exporter of one Region. Making it reads no credentials and sends nothing.
    pub fn new(
        region: &str,
        credentials: impl ProvideCredentials + 'static,
        resource: Resource,
        options: Options,
    ) -> CloudWatch {
        CloudWatch {
            region: region.to_owned(),
            credentials: awsconf::kept(credentials),
            resource,
            client: options.client,
            now: options.now,
            on_failure: options.on_failure,
            queue: Mutex::default(),
            flushing: tokio::sync::Mutex::default(),
        }
    }

    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn report(&self, event: Event, signal: Signal, status: Option<u16>) {
        if let Some(report) = &self.on_failure {
            let failure = Failure { event, signal, status, at: (self.now)() };
            // A reporter that panics is no reason to stop sending.
            let _ = catch_unwind(AssertUnwindSafe(|| report(failure)));
        }
    }

    fn report_outcome(&self, signal: Signal, outcome: &Outcome) {
        match outcome {
            Outcome::Delivered => {}
            Outcome::Refused(status) => self.report(Event::Rejected, signal, Some(*status)),
            Outcome::Dropped(status) => self.report(Event::Dropped, signal, *status),
        }
    }

    async fn send(&self, request: Request) {
        match request {
            Request::Metrics(points) => self.send_metrics(&points).await,
            Request::Traces(spans, agent_spans) => self.send_traces(spans, agent_spans).await,
        }
    }

    async fn send_metrics(&self, points: &[Point]) {
        let outcome = self.deliver("monitoring", "/v1/metrics", otlp_metrics(points, &self.resource)).await;
        self.report_outcome(Signal::Metrics, &outcome);
    }

    /// Sends spans in one request. When the endpoint refuses a request of several spans as invalid or too large, which
    /// one span over its limits does to all of them, each half is sent again on its own while the budget of requests
    /// lasts, so the other spans still arrive; only what is still refused is dropped.
    async fn send_traces(&self, spans: Vec<Span>, agent_spans: Vec<AgentSpan>) {
        let mut budget = SPLIT_REQUESTS - 1;
        let mut waiting = vec![(spans, agent_spans)];
        while let Some((spans, agent_spans)) = waiting.pop() {
            let outcome =
                self.deliver("xray", "/v1/traces", otlp_spans(&spans, &self.resource, &agent_spans)).await;
            if matches!(outcome, Outcome::Refused(400 | 413)) && spans.len() + agent_spans.len() > 1 && budget >= 2
            {
                budget -= 2;
                let (first, rest) = halves(spans, agent_spans);
                waiting.extend([rest, first]);
            } else {
                self.report_outcome(Signal::Traces, &outcome);
            }
        }
    }

    /// Sends one request, again when it was throttled, met a server error or got no answer.
    async fn deliver(&self, service: &str, path: &str, payload: Object) -> Outcome {
        let url = format!("https://{service}.{}.amazonaws.com{path}", self.region);
        let body = Bytes::from(payload.to_json());
        let mut last = None;
        for _ in 0..ATTEMPTS {
            last = self.post(&url, service, body.clone()).await.ok();
            match last {
                Some(429 | 500..) | None => {}
                Some(status @ 400..) => return Outcome::Refused(status),
                Some(_) => return Outcome::Delivered,
            }
        }
        Outcome::Dropped(last)
    }

    async fn post(&self, url: &str, service: &str, body: Bytes) -> base::Result<u16> {
        let ctx = Ctx::background().with_timeout(REQUEST_TIMEOUT);
        let request = HttpRequest::post(url).header("content-type", "application/json").body(body);
        let answer = self.signed(&ctx, service, request.map_err(base::Error::new)?).await?;
        let status = answer.status().as_u16();
        // The body says nothing that is used; reading it leaves the connection for the next request.
        let mut body = answer.into_body();
        while let Ok(Ok(Some(_))) = ctx.run(body.chunk()).await {}
        Ok(status)
    }

    async fn signed(
        &self,
        ctx: &Ctx,
        service: &str,
        mut request: HttpRequest<Bytes>,
    ) -> base::Result<Response<Body>> {
        let credentials = ctx.run(self.credentials.provide_credentials()).await?.map_err(base::Error::new)?;
        awsconf::sign(&mut request, &credentials, &self.region, service, (self.now)())?;
        ctx.run(self.client.send(request)).await?.map_err(base::Error::new)
    }

    async fn ask(&self, ctx: &Ctx, promql: &str) -> Result<Value, Unanswered> {
        let unanswered = |status| move |_| Unanswered { status, reason: UNANSWERED.to_owned() };
        let ctx = ctx.with_timeout(REQUEST_TIMEOUT);
        let seconds = (self.now)().div_euclid(1000).to_string();
        let query = canonical_query([("query", promql), ("time", &seconds)]);
        let url = format!("https://monitoring.{}.amazonaws.com/api/v1/query?{query}", self.region);
        let request =
            HttpRequest::get(url).body(Bytes::new()).map_err(base::Error::new).map_err(unanswered(None))?;
        let answer = self.signed(&ctx, "monitoring", request).await.map_err(unanswered(None))?;
        let status = answer.status();
        if !status.is_success() {
            let reason = format!("CloudWatch 지표 조회가 거절되었습니다 ({}).", status.as_u16());
            return Err(Unanswered { status: Some(status.as_u16()), reason });
        }
        let status = Some(status.as_u16());
        let body = ctx.run(answer.into_body().read_all(usize::MAX)).await.map_err(unanswered(status))?;
        let body = body.map_err(base::Error::new).map_err(unanswered(status))?;
        answer::read(&body).map_err(|reason| Unanswered { status, reason: reason.to_owned() })
    }
}

/// A request's spans in two halves, in order: execution spans first, then agent spans.
fn halves(
    mut spans: Vec<Span>,
    mut agent_spans: Vec<AgentSpan>,
) -> ((Vec<Span>, Vec<AgentSpan>), (Vec<Span>, Vec<AgentSpan>)) {
    let half = (spans.len() + agent_spans.len()).div_ceil(2);
    let rest_spans = spans.split_off(half.min(spans.len()));
    let rest_agent_spans = agent_spans.split_off(half - spans.len());
    ((spans, agent_spans), (rest_spans, rest_agent_spans))
}

#[async_trait]
impl Port for CloudWatch {
    fn enabled(&self) -> bool {
        true
    }

    fn region(&self) -> Option<&str> {
        Some(&self.region)
    }

    fn namespace(&self) -> Option<&str> {
        Some(&self.resource.source.namespace)
    }

    fn emit(&self, batch: Batch) {
        self.queue().push(batch);
    }

    /// Sends what is queued, including what is emitted while it sends, in several requests at once, so a long round's
    /// many requests fit the short wait an invocation gives them. A flush while one is running waits for that one.
    async fn flush(&self) {
        let _flushing = self.flushing.lock().await;
        let mut under_way = FuturesUnordered::new();
        loop {
            while under_way.len() < PARALLEL_REQUESTS
                && let Some(request) = self.queue().next_request()
            {
                under_way.push(self.send(request));
            }
            if under_way.next().await.is_none() {
                return;
            }
        }
    }

    async fn query(&self, ctx: &Ctx, promql: &str) -> Value {
        match self.ask(ctx, promql).await {
            Ok(value) => value,
            Err(unanswered) => {
                self.report(Event::QueryFailed, Signal::Query, unanswered.status);
                Value::Unknown(unanswered.reason)
            }
        }
    }
}

impl fmt::Debug for CloudWatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CloudWatch")
            .field("region", &self.region)
            .field("resource", &self.resource)
            .finish_non_exhaustive()
    }
}
