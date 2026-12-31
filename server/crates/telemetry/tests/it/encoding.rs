//! The OTLP/JSON of points and spans, and the signatures of the requests that carry it.

use awsconf::{Credentials, canonical_query, sign};
use bytes::Bytes;
use http::Request;
use jsjson::{JsStr, Object, Value};
use telemetry::{
    AGENT_SPAN_ALLOWANCE_CHARS, ATTRIBUTES, AgentSpan, Attributes, Component, Kind, MAX_AGENT_QUEUE_CHARS,
    MESSAGES_MAX_CHARS, Point, ROUND_MESSAGES_MAX_CHARS, Resource, Source, Span, SpanKind, otlp_metrics,
    otlp_spans, service_name,
};

use crate::{agent_span, attributes, number, point, recorded, resource, span, spans_of};

/// Attributes by the keys of the recording, which has some the exporter does not send.
fn recorded_attributes(case: &Object) -> Attributes {
    const DROPPED: [&str; 3] = ["request.title", "user.email", "milo.unknown"];
    let known = |key: &JsStr| ATTRIBUTES.iter().chain(&DROPPED).find(|name| key.to_str() == Some(name)).copied();
    let recorded = case.object("attributes").unwrap();
    let texts = recorded.iter().filter_map(|(key, value)| Some((key, value.as_js()?)));
    texts.map(|(key, value)| (known(key).unwrap_or("milo.unknown"), value.well_formed().into_owned())).collect()
}

fn recorded_resource(case: &Object) -> Resource {
    let source = case.object("source").unwrap();
    let component = Component::ALL.into_iter().find(|one| one.as_str() == source.text("component")).unwrap();
    let source = Source { namespace: source.text("namespace"), environment: source.text("environment") };
    Resource { source, component }
}

fn recorded_point(case: &Object) -> Point {
    Point {
        name: case.text("name"),
        kind: if case.text("kind") == "gauge" { Kind::Gauge } else { Kind::Sum },
        value: number(case.member("value")),
        attributes: recorded_attributes(case),
        at: number(case.member("at")),
    }
}

fn recorded_span(case: &Object) -> Span {
    Span {
        trace_id: case.text("traceId"),
        span_id: case.text("spanId"),
        parent_span_id: Some(case.text("parentSpanId")).filter(|id| !id.is_empty()),
        name: case.text("name"),
        start: number(case.member("start")),
        end: number(case.member("end")),
        attributes: recorded_attributes(case),
        failed: case.truthy("failed"),
    }
}

fn recorded_agent_span(case: &Object) -> AgentSpan {
    AgentSpan {
        trace_id: case.text("traceId"),
        span_id: case.text("spanId"),
        parent_span_id: Some(case.text("parentSpanId")).filter(|id| !id.is_empty()),
        name: case.text("name"),
        kind: if case.text("kind") == "server" { SpanKind::Server } else { SpanKind::Client },
        start: number(case.member("start")),
        end: number(case.member("end")),
        attributes: case.object("attributes").unwrap().clone(),
        failed: case.truthy("failed"),
    }
}

fn objects(case: &Object, list: &str) -> impl Iterator<Item = Object> {
    case.array(list).unwrap().iter().map(|item| item.as_object().unwrap().clone())
}

#[test]
fn points_are_encoded_as_recorded() {
    for (index, case) in recorded("metrics").enumerate() {
        let points: Vec<Point> = objects(case, "points").map(|point| recorded_point(&point)).collect();
        assert_eq!(otlp_metrics(&points, &recorded_resource(case)).to_json(), case.text("json"), "case {index}");
    }
}

#[test]
fn spans_are_encoded_as_recorded() {
    for (index, case) in recorded("spans").enumerate() {
        let spans: Vec<Span> = objects(case, "spans").map(|span| recorded_span(&span)).collect();
        let agent_spans: Vec<AgentSpan> =
            objects(case, "agentSpans").map(|span| recorded_agent_span(&span)).collect();
        let encoded = otlp_spans(&spans, &recorded_resource(case), &agent_spans).to_json();
        assert!(encoded == without_continued_messages(&case.text("json")), "case {index}: {encoded:.2000}");
    }
}

/// A recorded encoding without the attributes that continued a side's messages past its first attribute
/// (`milo.messages.input.<n>`, `milo.messages.output.<n>`): an agent span carries one side's message metadata in one
/// attribute (the observability decision, metadata only).
fn without_continued_messages(encoded: &str) -> String {
    let mut document = jsjson::parse(encoded).unwrap();
    let continued = |attribute: &Value| {
        let key = attribute.member("key").as_js().unwrap();
        key.starts_with("milo.messages.input.") || key.starts_with("milo.messages.output.")
    };
    for sent in list_of(&mut document, "resourceSpans") {
        for scope in list_of(sent, "scopeSpans") {
            for span in list_of(scope, "spans") {
                list_of(span, "attributes").retain(|attribute| !continued(attribute));
            }
        }
    }
    document.to_json()
}

fn list_of<'a>(value: &'a mut Value, member: &str) -> &'a mut Vec<Value> {
    value.as_object_mut().unwrap().get_mut(member).unwrap().as_array_mut().unwrap()
}

#[test]
fn requests_are_signed_as_recorded() {
    for case in recorded("signatures") {
        let input = case.object("input").unwrap();
        let keys = input.object("credentials").unwrap();
        let token = keys.string("sessionToken").map(|token| token.to_str().unwrap().to_owned());
        let credentials =
            Credentials::new(keys.text("accessKeyId"), keys.text("secretAccessKey"), token, None, "test");
        let query = input.object("query").map(query_of).filter(|query| !query.is_empty());
        let url = format!(
            "https://{}{}{}",
            input.text("host"),
            input.text("path"),
            query.map(|query| format!("?{query}")).unwrap_or_default()
        );
        let mut request = Request::builder().method(input.text("method").as_str()).uri(url);
        if input.has("body") {
            let content_type =
                input.string("contentType").map_or("application/json", |kind| kind.to_str().unwrap());
            request = request.header("content-type", content_type);
        }
        let mut request = request.body(Bytes::from(input.text("body"))).unwrap();
        let at = js::date_parse(&input.text("now")) as i64;
        sign(&mut request, &credentials, &input.text("region"), &input.text("service"), at).unwrap();

        let mut headers: Vec<(String, String)> = request
            .headers()
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_str().unwrap().to_owned()))
            .chain([("host".to_owned(), input.text("host"))])
            .collect();
        headers.sort();
        let mut want: Vec<(String, String)> = case
            .object("headers")
            .unwrap()
            .iter()
            .map(|(name, value)| {
                (name.to_str().unwrap().to_owned(), value.as_js().unwrap().to_str().unwrap().to_owned())
            })
            .collect();
        want.sort();
        assert_eq!(headers, want);
    }
}

fn query_of(parameters: &Object) -> String {
    canonical_query(parameters.iter().map(|(name, value)| (name.lossy(), value.as_js().unwrap().lossy())))
}

#[test]
fn queries_are_written_as_recorded() {
    for case in recorded("queries") {
        assert_eq!(query_of(case.object("query").unwrap()), case.text("canonical"));
    }
}

#[test]
fn sums_and_gauges_drop_every_attribute_outside_the_fixed_set() {
    let mut smuggled = point();
    smuggled.attributes.insert("request.title", "secret title".to_owned());
    smuggled.attributes.insert("user.email", "person@example.com".to_owned());
    let gauge = Point {
        name: "milo.factory.in_flight".to_owned(),
        kind: Kind::Gauge,
        value: 4.0,
        attributes: attributes(&[("milo.project.id", "p")]),
        at: 1_700_000_000_000.0,
    };
    let encoded = otlp_metrics(&[smuggled, gauge], &resource()).to_json();
    for want in [
        r#""name":"milo.runs.finished","unit":"1","sum":{"aggregationTemporality":1,"isMonotonic":true,"#,
        r#""name":"milo.factory.in_flight","unit":"1","gauge":{"dataPoints":[{"#,
        r#""asDouble":4}"#,
        r#""timeUnixNano":"1700000000000000000""#,
    ] {
        assert!(encoded.contains(want), "{want} is not in {encoded}");
    }
    assert!(!encoded.contains("secret title") && !encoded.contains("person@example.com"), "{encoded}");
}

#[test]
fn a_failed_run_has_an_error_status_and_a_root_span_no_parent() {
    let spans = spans_of(&otlp_spans(&[span()], &resource(), &[]));
    let [run] = spans.as_slice() else { panic!("{spans:?}") };
    assert_eq!(run.text("traceId"), "a".repeat(32));
    assert_eq!(run.text("spanId"), "b".repeat(16));
    assert_eq!((run.text("name").as_str(), run.number("kind")), ("milo.run.change", Some(2.0)));
    assert_eq!(run.text("startTimeUnixNano"), "1700000000000000000");
    assert_eq!(run.text("endTimeUnixNano"), "1700000005000000000");
    assert_eq!(run.member("status").to_json(), r#"{"code":2}"#);
    assert!(!run.has("parentSpanId"));
}

/// The attributes by key, as the JSON of their values.
fn by_key(attributes: &Value) -> Vec<(String, String)> {
    let attributes = attributes.as_array().unwrap().iter().map(|attribute| attribute.as_object().unwrap());
    attributes.map(|attribute| (attribute.text("key"), attribute.member("value").to_json())).collect()
}

fn service_attributes(namespace: &str, service: &str, environment: &str) -> Vec<(String, String)> {
    let text = |value: &str| Object::new().with("stringValue", value).to_json();
    vec![
        ("service.name".to_owned(), text(service)),
        ("service.namespace".to_owned(), text(namespace)),
        ("deployment.environment.name".to_owned(), text(environment)),
    ]
}

#[test]
fn each_component_is_its_own_service_in_the_installation_namespace_and_environment() {
    let mut services = vec![service_name("milo-dev", Component::CodeRuntime)];
    for component in [Component::Api, Component::Dispatcher, Component::ConductorStep] {
        let source = Source { namespace: "milo-dev".to_owned(), environment: "production".to_owned() };
        let from = Resource { source, component };
        let service = format!("milo-dev-{}", component.as_str());
        let metrics = otlp_metrics(&[point()], &from);
        let spans = otlp_spans(&[span()], &from, &[]);
        for sent in [&metrics.array("resourceMetrics").unwrap()[0], &spans.array("resourceSpans").unwrap()[0]] {
            let attributes = by_key(sent.member("resource").member("attributes"));
            assert_eq!(attributes, service_attributes("milo-dev", &service, "production"));
        }
        services.push(service);
    }
    services.sort();
    services.dedup();
    assert_eq!(services.len(), Component::ALL.len());
}

#[test]
fn agent_spans_are_the_code_runtimes_with_the_genai_keys_only() {
    let chat = AgentSpan {
        span_id: "d".repeat(16),
        parent_span_id: Some("c".repeat(16)),
        name: "chat fixture-only".to_owned(),
        kind: SpanKind::Client,
        failed: true,
        attributes: Object::new()
            .with("milo.project.id", "project-1")
            .with("gen_ai.operation.name", "chat")
            .with("gen_ai.request.model", "fixture-only")
            .with("gen_ai.usage.output_tokens", 70)
            .with("gen_ai.input.messages", r#"[{"role":"user","parts":[{"type":"text","content":"x"}]}]"#)
            .with("gen_ai.output.messages", "y".repeat(MESSAGES_MAX_CHARS + 50))
            // One side's messages are one attribute; no key continues them.
            .with("milo.messages.output.2", "beyond the fixed keys")
            .with("request.title", "secret title")
            .with("gen_ai.usage.input_tokens", -1),
        ..agent_span()
    };
    let encoded = otlp_spans(&[span()], &resource(), &[agent_span(), chat]);
    let sent = encoded.array("resourceSpans").unwrap();
    let services: Vec<_> =
        sent.iter().map(|sent| by_key(sent.member("resource").member("attributes"))[0].1.clone()).collect();
    assert_eq!(services, [r#"{"stringValue":"milo-conductor-step"}"#, r#"{"stringValue":"milo-code-runtime"}"#]);

    let spans = spans_of(&encoded);
    let [execution, round, call] = spans.as_slice() else { panic!("{} spans", spans.len()) };
    assert_eq!(
        (execution.number("kind"), round.number("kind"), call.number("kind")),
        (Some(2.0), Some(2.0), Some(3.0))
    );
    assert_eq!(round.member("status").to_json(), r#"{"code":1}"#);
    assert_eq!(call.member("status").to_json(), r#"{"code":2}"#);
    assert!(!round.has("parentSpanId"));
    assert_eq!(call.text("parentSpanId"), "c".repeat(16));
    let round = by_key(round.member("attributes"));
    assert!(
        round.contains(&("gen_ai.usage.input_tokens".to_owned(), r#"{"intValue":"1900"}"#.to_owned())),
        "{round:?}"
    );

    let call = by_key(call.member("attributes"));
    let keys: Vec<&str> = call.iter().map(|(key, _)| key.as_str()).collect();
    assert_eq!(
        keys,
        [
            "milo.project.id",
            "gen_ai.operation.name",
            "gen_ai.request.model",
            "gen_ai.usage.output_tokens",
            "gen_ai.input.messages",
            "gen_ai.output.messages",
        ]
    );
    let length = |index: usize| {
        let value = jsjson::parse(call[index].1.as_str()).unwrap();
        value.member("stringValue").as_js().unwrap().length()
    };
    assert_eq!((length(4), length(5)), (57, MESSAGES_MAX_CHARS));
    // Agent spans alone travel without an empty execution resource.
    assert_eq!(otlp_spans(&[], &resource(), &[agent_span()]).array("resourceSpans").unwrap().len(), 1);
}

#[test]
fn the_queue_holds_the_agent_trace_of_the_longest_round_the_runtime_reports() {
    let most_calls = cruntime::OUTPUT_MAX_BYTES / 2 / 1_536;
    assert!(MAX_AGENT_QUEUE_CHARS >= ROUND_MESSAGES_MAX_CHARS + (most_calls + 1) * AGENT_SPAN_ALLOWANCE_CHARS);
}
