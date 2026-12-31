testmods::dir!("tests/it");

use std::sync::{Arc, LazyLock, Mutex};

use awsconf::Credentials;
use bytes::Bytes;
use http::{Request, Response};
use httpc::Body;
use jsjson::{Object, Value};
use telemetry::{
    AgentSpan, Attributes, CloudWatch, Component, Failure, Kind, Options, Point, Resource, Source, Span, SpanKind,
};

/// What the exporter is recorded to answer for the same inputs.
static RECORDED: LazyLock<Object> = LazyLock::new(|| {
    let recorded = include_bytes!("../../testdata/typescript-telemetry.json");
    jsjson::parse_bytes(recorded).unwrap().as_object().unwrap().clone()
});

fn recorded(list: &str) -> impl Iterator<Item = &'static Object> {
    RECORDED.array(list).unwrap().iter().map(|case| case.as_object().unwrap())
}

/// 2026-11-23T01:02:03Z.
const AT: i64 = 1_795_395_723_000;

fn resource() -> Resource {
    let source = Source { namespace: "milo".to_owned(), environment: "production".to_owned() };
    Resource { source, component: Component::ConductorStep }
}

fn attributes(values: &[(&'static str, &str)]) -> Attributes {
    values.iter().map(|(key, value)| (*key, (*value).to_owned())).collect()
}

fn point() -> Point {
    Point {
        name: "milo.runs.finished".to_owned(),
        kind: Kind::Sum,
        value: 1.0,
        attributes: attributes(&[("milo.project.id", "project-1"), ("milo.outcome", "completed")]),
        at: 1_700_000_000_000.0,
    }
}

fn span() -> Span {
    Span {
        trace_id: "a".repeat(32),
        span_id: "b".repeat(16),
        parent_span_id: None,
        name: "milo.run.change".to_owned(),
        start: 1_700_000_000_000.0,
        end: 1_700_000_005_000.0,
        attributes: attributes(&[("milo.project.id", "project-1"), ("milo.run.kind", "change")]),
        failed: true,
    }
}

fn agent_span() -> AgentSpan {
    AgentSpan {
        trace_id: "a".repeat(32),
        span_id: "c".repeat(16),
        parent_span_id: None,
        name: "invoke_agent milo-change".to_owned(),
        kind: SpanKind::Server,
        start: 1_700_000_000_000.0,
        end: 1_700_000_003_000.0,
        attributes: Object::new()
            .with("milo.project.id", "project-1")
            .with("gen_ai.operation.name", "invoke_agent")
            .with("gen_ai.agent.name", "milo-change")
            .with("gen_ai.usage.input_tokens", 1_900),
        failed: false,
    }
}

/// The spans of an OTLP/JSON document, of either resource.
fn spans_of(document: &Object) -> Vec<Object> {
    let scopes = document
        .array("resourceSpans")
        .unwrap()
        .iter()
        .map(|sent| &sent.member("scopeSpans").as_array().unwrap()[0]);
    let spans = scopes.flat_map(|scope| scope.member("spans").as_array().unwrap());
    spans.map(|span| span.as_object().unwrap().clone()).collect()
}

struct Call {
    request: Request<Bytes>,
}

impl Call {
    fn url(&self) -> String {
        self.request.uri().to_string()
    }

    fn header(&self, name: &str) -> &str {
        self.request.headers().get(name).map_or("", |value| value.to_str().unwrap())
    }

    fn body(&self) -> &str {
        std::str::from_utf8(self.request.body()).unwrap()
    }

    fn spans(&self) -> Vec<Object> {
        spans_of(jsjson::parse(self.body()).unwrap().as_object().unwrap())
    }
}

/// What a request is answered; None when it gets no answer.
type Answer = Option<(u16, String)>;

/// Answers requests in place of CloudWatch and records them.
struct Endpoint {
    calls: Mutex<Vec<Call>>,
    answer: Box<dyn Fn(&Call, usize) -> Answer + Send + Sync>,
}

impl Endpoint {
    fn new(answer: impl Fn(&Call, usize) -> Answer + Send + Sync + 'static) -> Arc<Endpoint> {
        Arc::new(Endpoint { calls: Mutex::default(), answer: Box::new(answer) })
    }

    fn answering(status: u16) -> Arc<Endpoint> {
        Endpoint::new(move |_, _| Some((status, "{}".to_owned())))
    }

    fn unreachable() -> Arc<Endpoint> {
        Endpoint::new(|_, _| None)
    }

    fn count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }

    /// The identifiers of the spans it was sent, in the order of its requests.
    fn span_ids(&self) -> Vec<String> {
        let calls = self.calls.lock().unwrap();
        calls.iter().flat_map(|call| call.spans()).map(|span| span.text("spanId")).collect()
    }
}

#[async_trait::async_trait]
impl httpc::Client for Endpoint {
    async fn send(&self, request: Request<Bytes>) -> Result<Response<Body>, httpc::Error> {
        let call = Call { request };
        let mut calls = self.calls.lock().unwrap();
        let answer = (self.answer)(&call, calls.len());
        calls.push(call);
        respond(answer)
    }
}

fn respond(answer: Answer) -> Result<Response<Body>, httpc::Error> {
    let (status, body) = answer.ok_or_else(|| httpc::Error::unanswered(base::err!("ECONNRESET")))?;
    Ok(Response::builder().status(status).body(Body::from(body)).unwrap())
}

fn credentials() -> Credentials {
    let secret = "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY";
    Credentials::new("AKIDEXAMPLE", secret, Some("session-token".to_owned()), None, "test")
}

fn exporter(client: Arc<dyn httpc::Client>) -> CloudWatch {
    let options = Options { client, now: Arc::new(|| AT), ..Options::default() };
    CloudWatch::new("ap-northeast-2", credentials(), resource(), options)
}

/// The failures an exporter reports.
type Failures = Arc<Mutex<Vec<Failure>>>;

fn reporting(client: Arc<dyn httpc::Client>) -> (CloudWatch, Failures) {
    let failures = Failures::default();
    let seen = failures.clone();
    let on_failure = Arc::new(move |failure| seen.lock().unwrap().push(failure));
    let options = Options { client, now: Arc::new(|| AT), on_failure: Some(on_failure) };
    (CloudWatch::new("ap-northeast-2", credentials(), resource(), options), failures)
}

/// The failures as the log names them.
fn codes(failures: &Failures) -> Vec<String> {
    let failures = failures.lock().unwrap();
    assert!(failures.iter().all(|failure| failure.at == AT));
    failures.iter().map(|failure| format!("{} {}", failure.event.as_str(), failure.code())).collect()
}

/// A number the recording holds, or writes as a text where JSON has none.
fn number(value: &Value) -> f64 {
    match value {
        Value::Number(number) => *number,
        Value::String(text) => match text.to_str().unwrap() {
            "Infinity" => f64::INFINITY,
            "-Infinity" => f64::NEG_INFINITY,
            _ => f64::NAN,
        },
        _ => f64::NAN,
    }
}
