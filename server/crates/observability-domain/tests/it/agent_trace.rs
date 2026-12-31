//! The recorded traces, and what names a trace and its spans.

use cruntime::{ModelCall, ModelCallEarlier, ModelMessage, ModelMessagePart, ModelMessageRole, Nullable, Type};
use cstore::{Run, RunBenchmark, RunBenchmarkArm, RunKind};
use jsjson::{JsStr, Object, Value};
use observability_domain::*;
use rules::telemetry::{run_root_span_id, run_trace_id};

use crate::support::{SECRET, cases, change_run, keep, recorded, redact_secret, spans_json};

fn text(value: &Value) -> Option<String> {
    value.as_js().map(|text| text.well_formed().into_owned())
}

fn whole(value: &Value) -> Option<i64> {
    value.as_number().map(|number| number as i64)
}

fn items(value: &Value) -> &[Value] {
    value.as_array().expect("a recorded list")
}

/// A recorded round, which held the content of its messages, as the metadata the runtime records of it now: each part's
/// length in place of its text.
fn round_of(value: &Value) -> ModelCallRound {
    ModelCallRound {
        work_id: text(value.member("workId")).expect("a work id"),
        model: text(value.member("model")),
        calls: items(value.member("calls")).iter().map(call_of).collect(),
        interrupted: value.member("interrupted").truthy(),
    }
}

fn call_of(value: &Value) -> ModelCall {
    let number = |name: &str| whole(value.member(name));
    let messages = |side: &str| items(value.member(side)).iter().map(message_of).collect();
    ModelCall {
        model: text(value.member("model")).expect("a model"),
        started_at: number("startedAt").expect("a start"),
        duration_ms: number("durationMs").expect("a duration"),
        input_tokens: number("inputTokens"),
        output_tokens: number("outputTokens"),
        failed: value.member("failed").truthy(),
        dropped: number("dropped"),
        messages_omitted: value.member("contentOmitted").as_bool(),
        earlier: value.member("earlier").as_object().map(|earlier| ModelCallEarlier {
            call: whole(earlier.member("call")).expect("a call"),
            messages: whole(earlier.member("messages")).expect("a count"),
        }),
        input: messages("input"),
        output: messages("output"),
    }
}

fn message_of(value: &Value) -> ModelMessage {
    let role = text(value.member("role")).and_then(|role| ModelMessageRole::parse(&role)).expect("a role");
    ModelMessage { role, parts: items(value.member("parts")).iter().map(part_of).collect() }
}

fn part_of(value: &Value) -> ModelMessagePart {
    let kind = text(value.member("type")).and_then(|kind| Type::parse(&kind)).expect("a part type");
    let content = ["content", "arguments", "response"].iter().filter_map(|key| value.member(key).as_js()).last();
    ModelMessagePart {
        length: content.map_or(0, JsStr::length) as i64,
        id: match value.member("id") {
            Value::Undefined => Nullable::Absent,
            id => Nullable::or_null(text(id)),
        },
        name: text(value.member("name")),
        ..ModelMessagePart::new(kind)
    }
}

/// The spans without their message attributes and the mark of how many messages they show.
fn without_messages(mut spans: Value) -> Value {
    let is_message = |key: &JsStr| {
        [INPUT_MESSAGES_KEY, OUTPUT_MESSAGES_KEY, "milo.messages"].iter().any(|name| *key == **name)
            || key.starts_with("milo.messages.input.")
            || key.starts_with("milo.messages.output.")
    };
    for span in spans.as_array_mut().expect("spans") {
        let attributes = span.as_object_mut().and_then(|span| span.object_mut("attributes")).expect("attributes");
        attributes.retain(|key, _| !is_message(key));
    }
    spans
}

/// Every span, its trace, ids, names, kinds, times, failure, models, token usage and conversation history is the
/// recorded one, byte for byte. The recorded spans held bounded copies of the messages' content; traces now carry
/// metadata only (platform/observability ADR), so the message attributes are left out of the comparison. The recordings
/// `rounds`, `messages` and `bounded` pin how content was bounded, a rule that no longer exists, and are not replayed.
#[test]
fn an_edge_round_has_the_recorded_spans() {
    for case in cases("edges") {
        let (name, subject) = (case.text("name"), case.object("subject").expect("a subject"));
        let kind = subject.text("kind");
        let kind = ["benchmark", "rubric_validation"]
            .into_iter()
            .chain(RunKind::ALL.iter().map(|kind| kind.as_str()))
            .find(|known| *known == kind)
            .unwrap_or_else(|| panic!("{name}: kind {kind:?}"));
        let subject = TraceSubject {
            trace_id: subject.text("traceId"),
            key: subject.text("key"),
            project_id: subject.text("projectId"),
            kind,
            parent_span_id: None,
        };
        let round = round_of(&jsjson::parse(case.text("round")).expect("a recorded round"));
        let redact = if case.bool("secret") == Some(true) { redact_secret } else { keep };
        let spans = spans_json(&agent_trace(&subject, &round, &redact));
        assert!(!spans.to_json().contains(SECRET), "{name}: the secret is exported");
        let expected = jsjson::parse(case.text("spans")).expect("recorded spans");
        assert_eq!(without_messages(spans).to_json(), without_messages(expected).to_json(), "{name}");
    }
}

#[test]
fn a_trace_is_named_by_its_run_or_by_the_policy_revision_and_cases_it_validates() {
    let recorded = recorded("ids");
    let ids = |name: &str| -> Vec<String> { items(recorded.member(name)).iter().filter_map(text).collect() };
    assert_eq!([run_trace_id("run-1"), run_trace_id("런-😀")], *ids("run"));

    let cases = |ids: &[&str]| -> Vec<String> { ids.iter().map(|id| (*id).to_owned()).collect() };
    let (first, second) =
        (cases(&["case-b", "case-a", "case-é", "case-Z"]), cases(&["case-Z", "case-é", "case-a", "case-b"]));
    let validations = [
        validation_trace_id("policy-1", 3.0, &first),
        validation_trace_id("policy-1", 3.0, &second),
        validation_trace_id("policy-1", 4.0, &first),
        validation_trace_id("policy-1", 2.5, &[]),
    ];
    assert_eq!(validations, *ids("validation"));
    assert_eq!(validations[0], validations[1], "a validation's trace depends on the order of its cases");
    assert_ne!(validations[0], validations[2], "a validation's trace does not depend on the policy's revision");
    assert_eq!(validations[0].len(), 32);
}

#[test]
fn a_subject_is_a_run_under_its_root_span_or_a_validation_without_one() {
    let run = change_run();
    let subject = TraceSubject::run(&run);
    assert_eq!((subject.kind, subject.project_id.as_str()), ("change", "project-1"));
    assert_eq!(subject.trace_id, run_trace_id("run-1"));
    assert_eq!(subject.parent_span_id, Some(run_root_span_id("run-1")));
    let replay = Run { benchmark: Some(RunBenchmark::new(RunBenchmarkArm::Current)), ..run };
    assert_eq!(TraceSubject::run(&replay).kind, "benchmark");

    let subject = TraceSubject::validation("project-1", "policy-1", 3.0, &["case-a".to_owned()]);
    assert_eq!(subject.key, subject.trace_id);
    assert_eq!((subject.kind, subject.project_id.as_str()), ("rubric_validation", "project-1"));
    assert_eq!(subject.parent_span_id, None);
}

/// A call whose record names an impossible earlier call or carries times and counts at the ends of their type, as a
/// runtime that is not trusted may report, is still traced.
#[test]
fn a_call_with_values_out_of_range_is_traced() {
    let odd = |call: i64| ModelCall {
        model: "m".to_owned(),
        started_at: i64::MAX,
        duration_ms: i64::MAX,
        input_tokens: Some(i64::MAX),
        earlier: Some(ModelCallEarlier { call, messages: 3 }),
        ..Default::default()
    };
    let round = ModelCallRound { calls: vec![odd(-1), odd(1), odd(i64::MAX)], ..Default::default() };
    let spans = agent_trace(&TraceSubject::run(&change_run()), &round, &keep);
    let attribute = |span: usize, key: &str| -> bool { Object::has(&spans[span].attributes, key) };
    assert!(attribute(1, "milo.messages.earlier") && !attribute(1, "milo.messages.history"), "a call before all");
    for span in [2, 3] {
        assert!(!attribute(span, "milo.messages.earlier"), "a call that is not earlier");
    }
}
