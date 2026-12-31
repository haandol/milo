use jsjson::Object;

use crate::queue::{MAX_AGENT_QUEUE_CHARS, MAX_QUEUED_POINTS, Queue};
use crate::types::{AgentSpan, Attributes, Batch, Kind, Point, SpanKind};

fn agent_span(messages: usize) -> AgentSpan {
    AgentSpan {
        trace_id: "a".repeat(32),
        span_id: "c".repeat(16),
        parent_span_id: None,
        name: "invoke_agent milo-change".to_owned(),
        kind: SpanKind::Server,
        start: 0.0,
        end: 1.0,
        attributes: Object::new().with("gen_ai.input.messages", "x".repeat(messages)),
        failed: false,
    }
}

#[test]
fn the_oldest_data_is_dropped_first() {
    let mut queue = Queue::default();
    let point = |at: usize| Point {
        name: "milo.runs.finished".to_owned(),
        kind: Kind::Sum,
        value: 1.0,
        attributes: Attributes::new(),
        at: at as f64,
    };
    queue.push(Batch { points: (0..MAX_QUEUED_POINTS + 10).map(point).collect(), ..Batch::default() });
    assert_eq!(queue.points.len(), MAX_QUEUED_POINTS);
    assert_eq!(queue.points[0].at, 10.0);

    let agent_spans = vec![agent_span(0), agent_span(MAX_AGENT_QUEUE_CHARS)];
    queue.push(Batch { agent_spans, ..Batch::default() });
    assert_eq!((queue.agent_spans.len(), queue.agent_chars), (0, 0));
}
