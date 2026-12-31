//! The agent trace of a round that called a model: one span for the round and one for each model call, with the
//! OpenTelemetry GenAI attributes. It carries the metadata of messages only, never their content or any reasoning.

mod messages;

use cruntime::{ModelCall, RuntimeOutput};
use cstore::Run;
use jsjson::{JsStr, Object, obj};
use rules::telemetry::{run_root_span_id, run_trace_id};
use sha2::{Digest, Sha256};

use messages::Exchange;
pub use messages::{AGENT_MESSAGE_MAX_CHARS, AGENT_MESSAGES_MAX_CHARS, AGENT_ROUND_MESSAGES_MAX_CHARS};

/// The attribute of a model call's span that holds the metadata of the request messages it added.
pub const INPUT_MESSAGES_KEY: &str = "gen_ai.input.messages";
/// The attribute of a model call's span that holds the metadata of its response.
pub const OUTPUT_MESSAGES_KEY: &str = "gen_ai.output.messages";

/// The model calls of one execution, as the trusted gateway recorded them: evidence for the agent trace only, never
/// stored with the run.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelCallRound {
    /// The execution the calls belong to.
    pub work_id: String,
    /// The model the execution's result names; None when it ended without one.
    pub model: Option<String>,
    pub calls: Vec<ModelCall>,
    /// The execution ended without a complete result: interrupted, failed or with a reported error.
    pub interrupted: bool,
}

impl ModelCallRound {
    /// The round the collected output of an execution describes.
    pub fn of(work_id: &str, output: &RuntimeOutput, interrupted: bool) -> ModelCallRound {
        ModelCallRound {
            work_id: work_id.to_owned(),
            model: output.result.as_ref().and_then(|result| result.model.clone()),
            calls: output.model_calls.clone().unwrap_or_default(),
            interrupted,
        }
    }
}

/// Whose rounds an agent trace describes: a run, or a rubric validation that runs reviews without one.
#[derive(Clone, Debug, PartialEq)]
pub struct TraceSubject {
    pub trace_id: String,
    /// Distinguishes the subject's rounds from every other subject's.
    pub key: String,
    pub project_id: String,
    /// The word from a closed set that the spans carry as `milo.run.kind`; the agent is `milo-<kind>`.
    pub kind: &'static str,
    /// The span each round's `invoke_agent` span is a child of: a run's root span. None for a subject without one, whose
    /// rounds are roots of its trace.
    pub parent_span_id: Option<String>,
}

impl TraceSubject {
    /// A run's rounds, each under the run's root span.
    pub fn run(run: &Run) -> TraceSubject {
        TraceSubject {
            trace_id: run_trace_id(&run.id),
            key: run.id.clone(),
            project_id: run.project_id.clone(),
            kind: traced_kind(run),
            parent_span_id: Some(run_root_span_id(&run.id)),
        }
    }

    /// The case reviews of a rubric validation (see [`validation_trace_id`]), which belong to no run: each round is a
    /// root of the validation's trace.
    pub fn validation(project_id: &str, policy_id: &str, revision: f64, example_ids: &[String]) -> TraceSubject {
        let trace_id = validation_trace_id(policy_id, revision, example_ids);
        TraceSubject {
            key: trace_id.clone(),
            trace_id,
            project_id: project_id.to_owned(),
            kind: "rubric_validation",
            parent_span_id: None,
        }
    }
}

/// The kind a run's spans carry: `benchmark` for a benchmark replay, the run's own kind otherwise.
pub fn traced_kind(run: &Run) -> &'static str {
    if run.benchmark.is_some() { "benchmark" } else { run.kind.as_str() }
}

/// The trace of one rubric validation, which belongs to no run: named by the policy revision it judges and the
/// validation cases it judges with, in any order.
pub fn validation_trace_id(policy_id: &str, revision: f64, example_ids: &[String]) -> String {
    let mut cases: Vec<&str> = example_ids.iter().map(String::as_str).collect();
    js::sort_utf16(&mut cases);
    identifier(
        obj! { "trace" => "rubric_validation", "policyId" => policy_id, "revision" => revision, "cases" => cases },
        32,
    )
}

/// The first `length` lowercase hex digits of the SHA-256 of what a trace or span is named by.
fn identifier(named_by: Object, length: usize) -> String {
    let mut digits = hex::encode(Sha256::digest(named_by.to_json()));
    digits.truncate(length);
    digits
}

/// One span of a round's agent trace.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentSpan {
    /// The subject's trace.
    pub trace_id: String,
    pub span_id: String,
    pub parent_span_id: Option<String>,
    pub name: String,
    pub kind: SpanKind,
    pub start: f64,
    pub end: f64,
    /// Identifiers, words from closed sets and numbers, and the attributes of message metadata.
    pub attributes: Object,
    pub failed: bool,
}

/// What an [`AgentSpan`] stands for, by its OpenTelemetry span kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpanKind {
    /// The round (`invoke_agent`).
    Server,
    /// One model call (`chat`).
    Client,
}

/// The agent trace of one round, whichever task ran it and whether it answered a result or ended without one (then
/// failed): an `invoke_agent` span in its subject's trace, under the subject's parent span when it has one, and under it
/// one `chat` span per model call. No model call, no trace.
///
/// The round's token usage sums every call's, and every call keeps its model, usage and duration. A call's input
/// messages are the ones it added; the span of the earlier call whose conversation it continues is named in
/// `milo.messages.history`. Messages are metadata only, redacted with `redact`, one side of a call in one attribute. A
/// call shown with only some of the messages it added or answered is marked `partial`, and one without messages
/// `omitted`: recorded so, or an older call of a round whose metadata exceeds [`AGENT_ROUND_MESSAGES_MAX_CHARS`].
pub fn agent_trace(
    subject: &TraceSubject,
    round: &ModelCallRound,
    redact: &dyn Fn(&str) -> String,
) -> Vec<AgentSpan> {
    let Some(last) = round.calls.last() else { return Vec::new() };
    let named = |named_by: Object| identifier(named_by, 16);
    let trace = RoundTrace {
        subject,
        span_id: named(obj! { "agent" => &subject.key, "round" => &round.work_id }),
        call_span_ids: (0..round.calls.len())
            .map(|call| named(obj! { "agent" => &subject.key, "round" => &round.work_id, "call" => call }))
            .collect(),
    };
    let model = round.model.as_deref().unwrap_or(&last.model);
    let mut spans = vec![trace.round_span(round, model)];
    for (index, (call, exchange)) in round.calls.iter().zip(messages::exchanges(&round.calls, redact)).enumerate() {
        spans.push(trace.call_span(index, call, exchange));
    }
    spans
}

/// The names the spans of one round's trace share.
struct RoundTrace<'a> {
    subject: &'a TraceSubject,
    span_id: String,
    call_span_ids: Vec<String>,
}

impl RoundTrace<'_> {
    /// The attributes every span of the trace starts with.
    fn attributes(&self) -> Object {
        obj! { "milo.project.id" => &self.subject.project_id, "milo.run.kind" => self.subject.kind }
    }

    fn round_span(&self, round: &ModelCallRound, model: &str) -> AgentSpan {
        let agent = format!("milo-{}", self.subject.kind);
        let mut attributes = self
            .attributes()
            .with("gen_ai.operation.name", "invoke_agent")
            .with("gen_ai.agent.name", &agent)
            .with("gen_ai.request.model", model_name(model));
        if let Some(tokens) = total(&round.calls, |call| call.input_tokens) {
            attributes.set("gen_ai.usage.input_tokens", tokens);
        }
        if let Some(tokens) = total(&round.calls, |call| call.output_tokens) {
            attributes.set("gen_ai.usage.output_tokens", tokens);
        }
        let start = round.calls.iter().map(|call| call.started_at as f64).fold(f64::INFINITY, f64::min);
        AgentSpan {
            trace_id: self.subject.trace_id.clone(),
            span_id: self.span_id.clone(),
            parent_span_id: self.subject.parent_span_id.clone(),
            name: format!("invoke_agent {agent}"),
            kind: SpanKind::Server,
            start,
            end: round.calls.iter().map(ended).fold(start, f64::max),
            attributes,
            failed: round.interrupted,
        }
    }

    fn call_span(&self, index: usize, call: &ModelCall, exchange: Option<Exchange>) -> AgentSpan {
        let model = model_name(&call.model);
        let mut attributes =
            self.attributes().with("gen_ai.operation.name", "chat").with("gen_ai.request.model", model);
        if let Some(tokens) = call.input_tokens {
            attributes.set("gen_ai.usage.input_tokens", tokens);
        }
        if let Some(tokens) = call.output_tokens {
            attributes.set("gen_ai.usage.output_tokens", tokens);
        }
        // The conversation the call continues is in the earlier call's span, not repeated in this one.
        if let Some(earlier) = call.earlier.as_ref().filter(|earlier| earlier.call < index as i64) {
            if let Some(span_id) = usize::try_from(earlier.call).ok().and_then(|call| self.call_span_ids.get(call))
            {
                attributes.set("milo.messages.history", span_id);
            }
            attributes.set("milo.messages.earlier", earlier.messages);
        }
        // A call whose messages were left out says so instead of showing an empty or partial exchange.
        match exchange {
            Some(exchange) => {
                attributes.set(INPUT_MESSAGES_KEY, exchange.input);
                attributes.set(OUTPUT_MESSAGES_KEY, exchange.output);
                if !exchange.whole {
                    attributes.set("milo.messages", "partial");
                }
            }
            None => {
                attributes.set("milo.messages", "omitted");
            }
        }
        let start = call.started_at as f64;
        AgentSpan {
            trace_id: self.subject.trace_id.clone(),
            span_id: self.call_span_ids[index].clone(),
            parent_span_id: Some(self.span_id.clone()),
            name: format!("chat {model}"),
            kind: SpanKind::Client,
            start,
            end: start.max(ended(call)),
            attributes,
            failed: call.failed,
        }
    }
}

fn ended(call: &ModelCall) -> f64 {
    call.started_at as f64 + call.duration_ms as f64
}

/// The sum of the calls' counts, an unknown count as 0; None when no call knows its count.
fn total(calls: &[ModelCall], count: impl Fn(&ModelCall) -> Option<i64>) -> Option<f64> {
    calls.iter().filter_map(count).map(|count| count as f64).reduce(|sum, count| sum + count)
}

/// A model id as spans carry it: 1 to 200 of `A-Z`, `a-z`, `0-9` and `._:/@-`, `unknown` otherwise.
fn model_name(id: &str) -> &str {
    let is_plain = |byte: u8| byte.is_ascii_alphanumeric() || b"._:/@-".contains(&byte);
    if (1..=200).contains(&id.len()) && id.bytes().all(is_plain) { id } else { "unknown" }
}

/// The characters (UTF-16 code units) of a text.
fn chars(text: &str) -> usize {
    JsStr::new(text).length()
}
