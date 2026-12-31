//! What waits to be sent, bounded: when the provider cannot keep up, the oldest data is dropped first.

use std::collections::VecDeque;

use jsjson::{Value, format_number};

use crate::types::{AGENT_MESSAGE_ATTRIBUTES, AgentSpan, Batch, Point, Span};

/// The most points of a request.
const MAX_POINTS: usize = 900;

/// The most points that wait.
pub(crate) const MAX_QUEUED_POINTS: usize = MAX_POINTS * 4;

/// The most execution spans that wait and the most spans of either kind in a request.
const MAX_SPANS: usize = 5_000;

/// About how many characters of agent spans wait, so one round's many model calls without messages fit as well as fewer
/// with their message metadata.
pub const MAX_AGENT_QUEUE_CHARS: usize = 32_000_000;

/// The most characters an agent span takes in a request besides its messages.
pub const AGENT_SPAN_ALLOWANCE_CHARS: usize = 1_000;

const MAX_AGENT_REQUEST_CHARS: usize = 1_000_000;

/// The data of one request.
pub(crate) enum Request {
    Metrics(Vec<Point>),
    Traces(Vec<Span>, Vec<AgentSpan>),
}

#[derive(Default)]
pub(crate) struct Queue {
    pub(crate) points: VecDeque<Point>,
    pub(crate) spans: VecDeque<Span>,
    /// Agent spans with their size in a request, as [`agent_size`] estimates it.
    pub(crate) agent_spans: VecDeque<(usize, AgentSpan)>,
    /// The size of all agent spans.
    pub(crate) agent_chars: usize,
}

impl Queue {
    pub(crate) fn push(&mut self, batch: Batch) {
        self.points.extend(batch.points);
        self.points.drain(..self.points.len().saturating_sub(MAX_QUEUED_POINTS));
        self.spans.extend(batch.spans);
        self.spans.drain(..self.spans.len().saturating_sub(MAX_SPANS));
        for span in batch.agent_spans {
            let size = agent_size(&span);
            self.agent_chars += size;
            self.agent_spans.push_back((size, span));
        }
        while self.agent_chars > MAX_AGENT_QUEUE_CHARS && self.pop_agent_span().is_some() {}
    }

    fn pop_agent_span(&mut self) -> Option<AgentSpan> {
        let (size, span) = self.agent_spans.pop_front()?;
        self.agent_chars -= size;
        Some(span)
    }

    /// Takes the data of the next request; None when nothing waits.
    pub(crate) fn next_request(&mut self) -> Option<Request> {
        if !self.points.is_empty() {
            return Some(Request::Metrics(self.points.drain(..self.points.len().min(MAX_POINTS)).collect()));
        }
        let spans: Vec<Span> = self.spans.drain(..).collect();
        let agent_spans = self.next_agent_spans();
        if spans.is_empty() && agent_spans.is_empty() { None } else { Some(Request::Traces(spans, agent_spans)) }
    }

    /// Takes the agent spans of the next request: one, then more while they fit its size.
    fn next_agent_spans(&mut self) -> Vec<AgentSpan> {
        let mut taken = Vec::new();
        let mut chars = 0;
        while let Some((size, _)) = self.agent_spans.front()
            && taken.len() < MAX_SPANS
            && (taken.is_empty() || chars + size <= MAX_AGENT_REQUEST_CHARS)
        {
            chars += size;
            taken.extend(self.pop_agent_span());
        }
        taken
    }
}

/// Roughly the characters an agent span takes in a request: its messages and a fixed allowance.
fn agent_size(span: &AgentSpan) -> usize {
    let messages = AGENT_MESSAGE_ATTRIBUTES.iter().map(|key| match span.attributes.member(key) {
        Value::String(text) => text.length(),
        Value::Number(number) => format_number(*number).len(),
        _ => 0,
    });
    AGENT_SPAN_ALLOWANCE_CHARS + messages.sum::<usize>()
}
