//! Exports the OpenTelemetry data Milo records about its own work to CloudWatch and X-Ray, and reads metrics back with
//! PromQL.
//!
//! Every attribute is a fixed identifier or a value from a closed set, and an agent span's messages are metadata only
//! (lengths, tool names, call ids, exit codes and the paths a patch changes), so no request text, person, file content,
//! secret, model output or provider error ever becomes one. Export is evidence for operators only and never gates work.

mod answer;
mod cloudwatch;
mod otlp;
mod port;
mod queue;
#[doc(hidden)]
pub mod testing;
mod types;

pub use cloudwatch::{CloudWatch, Event, Failure, Options, Signal};
pub use otlp::{otlp_metrics, otlp_spans};
pub use port::{DISABLED_REASON, Disabled, Port};
pub use queue::{AGENT_SPAN_ALLOWANCE_CHARS, MAX_AGENT_QUEUE_CHARS};
pub use types::{
    AGENT_MESSAGE_ATTRIBUTES, AGENT_SPAN_ATTRIBUTES, ATTRIBUTES, AgentSpan, Attributes, Batch, Component, Kind,
    MESSAGES_MAX_CHARS, Point, ROUND_MESSAGES_MAX_CHARS, Resource, Source, Span, SpanKind, Value, service_name,
};

#[cfg(test)]
mod otlp_tests;
#[cfg(test)]
mod queue_tests;
