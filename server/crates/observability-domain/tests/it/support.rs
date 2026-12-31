use cruntime::ModelCall;
use cstore::{Run, RunKind, RunStatus};
use jsjson::{Object, Value, obj};
use observability_domain::{AgentSpan, ModelCallRound, SpanKind, TraceSubject, agent_trace};
use serde::de::DeserializeOwned;

/// What the rules answered for fixed inputs, by name.
pub fn recorded(name: &str) -> Value {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/typescript-observability.json");
    #[expect(clippy::disallowed_methods, reason = "a test reads its recording")]
    let bytes = std::fs::read(path).unwrap_or_else(|error| panic!("{path}: {error}"));
    let recording = jsjson::parse_bytes(&bytes).unwrap_or_else(|error| panic!("{path}: {error}"));
    let value = recording.member(name).clone();
    assert!(!value.is_undefined(), "no recorded {name}");
    value
}

/// The recorded cases under a name.
pub fn cases(name: &str) -> Vec<Object> {
    let recorded = recorded(name);
    let cases = recorded.as_array().expect("recorded cases");
    assert!(!cases.is_empty(), "no recorded {name}");
    cases.iter().map(|case| case.as_object().expect("a recorded case is an object").clone()).collect()
}

/// A recorded record as the store's type, with the members its contract requires and the recording leaves out.
pub fn record<T: DeserializeOwned>(value: &Value, required: Object) -> T {
    let mut record = required;
    record.extend(value.as_object().expect("a record").iter());
    jsjson::from_value(record.into()).unwrap_or_else(|error| panic!("{}: {error}", value.to_json()))
}

/// A secret of the fixtures' texts, which no trace may carry.
pub const SECRET: &str = "fixture-source-secret";

pub fn redact_secret(text: &str) -> String {
    text.replace(SECRET, "[redacted]")
}

pub fn keep(text: &str) -> String {
    text.to_owned()
}

pub fn change_run() -> Run {
    Run {
        id: "run-1".to_owned(),
        project_id: "project-1".to_owned(),
        ..Run::new(RunKind::Change, RunStatus::Running)
    }
}

/// The trace of a round of these calls of [`change_run`].
pub fn traced(calls: Vec<ModelCall>, redact: &dyn Fn(&str) -> String) -> Vec<AgentSpan> {
    let model = Some("fixture-only".to_owned());
    let round = ModelCallRound { work_id: "work-1".to_owned(), model, calls, interrupted: false };
    agent_trace(&TraceSubject::run(&change_run()), &round, redact)
}

/// The spans as the recorded agent traces hold them.
pub fn spans_json(spans: &[AgentSpan]) -> Value {
    let span_json = |span: &AgentSpan| {
        let kind = match span.kind {
            SpanKind::Server => "server",
            SpanKind::Client => "client",
        };
        obj! {
            "traceId" => &span.trace_id,
            "spanId" => &span.span_id,
            "parentSpanId" => Value::or_null(span.parent_span_id.as_ref()),
            "name" => &span.name,
            "kind" => kind,
            "start" => span.start,
            "end" => span.end,
            "attributes" => &span.attributes,
            "failed" => span.failed,
        }
    };
    spans.iter().map(span_json).collect()
}
