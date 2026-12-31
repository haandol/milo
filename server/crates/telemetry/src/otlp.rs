//! The OTLP/JSON of points and spans.

use indexmap::IndexMap;
use js::prefix_utf16;
use jsjson::{JsString, Object, Value, format_number};

use crate::types::{
    AGENT_MESSAGE_ATTRIBUTES, AGENT_SPAN_ATTRIBUTES, ATTRIBUTES, AgentSpan, Attributes, Component, Kind,
    MESSAGES_MAX_CHARS, Point, Resource, Source, Span, SpanKind, service_name,
};

/// The most characters of a name or of an attribute that carries no messages.
const TEXT_MAX_CHARS: usize = 200;

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// A millisecond time as OTLP's decimal nanoseconds, to the nearest millisecond, halves up. A time that is not a finite
/// number is the epoch.
pub(crate) fn nanos(ms: f64) -> String {
    let below = ms.floor();
    let nearest = if ms - below >= 0.5 { below + 1.0 } else { below };
    if nearest.is_finite() { (nearest as i128).saturating_mul(1_000_000).to_string() } else { "0".to_owned() }
}

fn attribute(key: &str, value: Object) -> Value {
    Object::new().with("key", key).with("value", value).into()
}

fn string_value(text: impl Into<JsString>) -> Object {
    Object::new().with("stringValue", text.into())
}

/// The fixed keys only, each value cut to its limit; anything else is dropped here.
fn encoded_attributes(attributes: &Attributes) -> Vec<Value> {
    let known = ATTRIBUTES.iter().filter_map(|key| attributes.get_key_value(key));
    known.map(|(key, value)| attribute(key, string_value(prefix_utf16(value, TEXT_MAX_CHARS)))).collect()
}

/// The fixed keys of agent spans: numbers that are non-negative safe integers, the message keys bounded as messages, and
/// every other text as a short word or identifier. Anything else is dropped here.
fn encoded_agent_attributes(attributes: &Object) -> Vec<Value> {
    let encode = |key: &str| match attributes.get(key)? {
        Value::Number(number) if number.trunc() == *number && (0.0..=MAX_SAFE_INTEGER).contains(number) => {
            Some(attribute(key, Object::new().with("intValue", format_number(*number))))
        }
        Value::String(text) => {
            let limit = if AGENT_MESSAGE_ATTRIBUTES.contains(&key) { MESSAGES_MAX_CHARS } else { TEXT_MAX_CHARS };
            Some(attribute(key, string_value(prefix_utf16(text, limit))))
        }
        _ => None,
    };
    AGENT_SPAN_ATTRIBUTES.into_iter().filter_map(encode).collect()
}

/// What a component of the installation sends under one resource and scope.
fn of_resource(
    source: &Source,
    component: Component,
    scopes: &str,
    scope: &str,
    items: &str,
    sent: Vec<Value>,
) -> Value {
    let attributes = vec![
        attribute("service.name", string_value(service_name(&source.namespace, component))),
        attribute("service.namespace", string_value(source.namespace.as_str())),
        attribute("deployment.environment.name", string_value(source.environment.as_str())),
    ];
    let scoped = Object::new().with("scope", Object::new().with("name", scope)).with(items, sent);
    Object::new()
        .with("resource", Object::new().with("attributes", attributes))
        .with(scopes, vec![Value::from(scoped)])
        .into()
}

/// The OTLP/JSON of metric points: gauges as gauges and sums as monotonic delta sums, grouped by name in the order the
/// names first appear.
pub fn otlp_metrics(points: &[Point], resource: &Resource) -> Object {
    let mut by_name: IndexMap<&str, Vec<&Point>> = IndexMap::new();
    for point in points {
        by_name.entry(&point.name).or_default().push(point);
    }
    let metrics = by_name.into_iter().map(|(name, points)| metric(name, &points)).collect();
    let sent =
        of_resource(&resource.source, resource.component, "scopeMetrics", "milo.factory", "metrics", metrics);
    Object::new().with("resourceMetrics", vec![sent])
}

/// One metric; the first of its points says how they all aggregate.
fn metric(name: &str, points: &[&Point]) -> Value {
    let data_points: Vec<Value> = points.iter().map(|point| data_point(point)).collect();
    let metric = Object::new().with("name", name).with("unit", "1");
    match points.first().map(|point| point.kind) {
        Some(Kind::Gauge) => metric.with("gauge", Object::new().with("dataPoints", data_points)),
        _ => {
            let sum = Object::new().with("aggregationTemporality", 1).with("isMonotonic", true);
            metric.with("sum", sum.with("dataPoints", data_points))
        }
    }
    .into()
}

fn data_point(point: &Point) -> Value {
    let mut data = Object::new().with("attributes", encoded_attributes(&point.attributes));
    if point.kind == Kind::Sum {
        data.set("startTimeUnixNano", nanos(point.at - 1.0));
    }
    data.with("timeUnixNano", nanos(point.at)).with("asDouble", point.value).into()
}

/// The OTLP/JSON of traces. Execution spans are the sending component's; agent spans are the Code Runtime's, whose rounds
/// they describe, although the control service sends them. A side without spans is left out.
pub fn otlp_spans(spans: &[Span], resource: &Resource, agent_spans: &[AgentSpan]) -> Object {
    let mut sent = Vec::new();
    if !spans.is_empty() {
        let encoded = spans.iter().map(execution_span).collect();
        sent.push(of_resource(
            &resource.source,
            resource.component,
            "scopeSpans",
            "milo.factory",
            "spans",
            encoded,
        ));
    }
    if !agent_spans.is_empty() {
        let encoded = agent_spans.iter().map(agent_span).collect();
        sent.push(of_resource(
            &resource.source,
            Component::CodeRuntime,
            "scopeSpans",
            "milo.agent",
            "spans",
            encoded,
        ));
    }
    Object::new().with("resourceSpans", sent)
}

fn execution_span(span: &Span) -> Value {
    let ids = ids(&span.trace_id, &span.span_id, span.parent_span_id.as_deref());
    let named = ids.with("name", span.name.as_str()).with("kind", SpanKind::Server.otlp());
    timed(named, span.start, span.end)
        .with("attributes", encoded_attributes(&span.attributes))
        .with("status", status(span.failed))
        .into()
}

fn agent_span(span: &AgentSpan) -> Value {
    let ids = ids(&span.trace_id, &span.span_id, span.parent_span_id.as_deref());
    let named = ids.with("name", prefix_utf16(&span.name, TEXT_MAX_CHARS)).with("kind", span.kind.otlp());
    timed(named, span.start, span.end)
        .with("attributes", encoded_agent_attributes(&span.attributes))
        .with("status", status(span.failed))
        .into()
}

fn ids(trace: &str, span: &str, parent: Option<&str>) -> Object {
    let mut ids = Object::new().with("traceId", trace).with("spanId", span);
    if let Some(parent) = parent {
        ids.set("parentSpanId", parent);
    }
    ids
}

/// A span never ends before it starts.
fn timed(span: Object, start: f64, end: f64) -> Object {
    span.with("startTimeUnixNano", nanos(start)).with("endTimeUnixNano", nanos(js::max(end, start)))
}

fn status(failed: bool) -> Object {
    Object::new().with("code", if failed { 2 } else { 1 })
}

impl SpanKind {
    /// The kind's number in OTLP.
    const fn otlp(self) -> i64 {
        match self {
            SpanKind::Server => 2,
            SpanKind::Client => 3,
        }
    }
}
