//! The pure rules of what an installation observes of its own work: the alarm gauges the control service reads from
//! canonical state and writes as alarm metrics, the factory canary's request and judgment, and the agent traces of the
//! rounds that call a model.
//!
//! Nothing here does I/O. Times are milliseconds since the epoch. Traces and gauges are evidence for operators only and
//! never gate work.

mod agent_trace;
mod alarm_metrics;
mod canary;

pub use agent_trace::{
    AGENT_MESSAGE_MAX_CHARS, AGENT_MESSAGES_MAX_CHARS, AGENT_ROUND_MESSAGES_MAX_CHARS, AgentSpan,
    INPUT_MESSAGES_KEY, ModelCallRound, OUTPUT_MESSAGES_KEY, SpanKind, TraceSubject, agent_trace, traced_kind,
    validation_trace_id,
};
pub use alarm_metrics::alarm_gauges;
pub use canary::{
    CANARY_BOUND_MS, CANARY_TITLE_PREFIX, CanaryRequest, canary_day, canary_failing, canary_passed, canary_request,
};
