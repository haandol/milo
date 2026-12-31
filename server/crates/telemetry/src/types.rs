//! What is exported and from where.

use std::collections::BTreeMap;

use jsjson::Object;

/// How a metric point aggregates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A value observed now.
    Gauge,
    /// A monotonic delta count.
    Sum,
}

/// The only attribute keys of points and execution spans; values are identifiers or closed-set words.
pub const ATTRIBUTES: [&str; 4] = ["milo.project.id", "milo.run.kind", "milo.outcome", "milo.tier"];

/// Attributes by their key. Any key but those of [`ATTRIBUTES`] is dropped before it is sent.
pub type Attributes = BTreeMap<&'static str, String>;

/// One metric value.
#[derive(Clone, Debug, PartialEq)]
pub struct Point {
    pub name: String,
    pub kind: Kind,
    pub value: f64,
    pub attributes: Attributes,
    /// Milliseconds since the epoch.
    pub at: f64,
}

/// One span of a run's trace.
#[derive(Clone, Debug, PartialEq)]
pub struct Span {
    /// 32 lowercase hexadecimal digits, one trace per run.
    pub trace_id: String,
    /// 16 lowercase hexadecimal digits.
    pub span_id: String,
    /// None for a root span.
    pub parent_span_id: Option<String>,
    pub name: String,
    /// Milliseconds since the epoch.
    pub start: f64,
    /// Milliseconds since the epoch.
    pub end: f64,
    pub attributes: Attributes,
    pub failed: bool,
}

/// The round is the Code Runtime's entry span; a model call is a client call it made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpanKind {
    Server,
    Client,
}

/// One span of a round's agent trace: the round (`invoke_agent`) or one model call (`chat`).
#[derive(Clone, Debug, PartialEq)]
pub struct AgentSpan {
    pub trace_id: String,
    pub span_id: String,
    pub parent_span_id: Option<String>,
    pub name: String,
    pub kind: SpanKind,
    /// Milliseconds since the epoch.
    pub start: f64,
    /// Milliseconds since the epoch.
    pub end: f64,
    /// Texts and numbers. Any key but those of [`AGENT_SPAN_ATTRIBUTES`] is dropped before it is sent.
    pub attributes: Object,
    pub failed: bool,
}

/// Data queued for export. Agent spans are exported as the Code Runtime's service.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Batch {
    pub points: Vec<Point>,
    pub spans: Vec<Span>,
    pub agent_spans: Vec<AgentSpan>,
}

/// What a PromQL query says: one number, or why it is unknown.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Known(f64),
    Unknown(String),
}

/// A platform component that exports telemetry, each its own service in the installation's namespace. The Code Runtime
/// exports nothing itself: the control service sends the agent traces of its rounds on its behalf.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Component {
    Api,
    Dispatcher,
    ConductorStep,
    CodeRuntime,
}

impl Component {
    pub const ALL: [Component; 4] =
        [Component::Api, Component::Dispatcher, Component::ConductorStep, Component::CodeRuntime];

    pub const fn as_str(self) -> &'static str {
        match self {
            Component::Api => "api",
            Component::Dispatcher => "dispatcher",
            Component::ConductorStep => "conductor-step",
            Component::CodeRuntime => "code-runtime",
        }
    }
}

/// The installation that telemetry comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    /// `service.namespace`.
    pub namespace: String,
    /// `deployment.environment.name`.
    pub environment: String,
}

/// The installation and component the data comes from, the attributes the application map groups by. Its component is
/// never the Code Runtime.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resource {
    pub source: Source,
    pub component: Component,
}

/// A component's `service.name`, distinct per component within one installation.
pub fn service_name(namespace: &str, component: Component) -> String {
    format!("{namespace}-{}", component.as_str())
}

/// The most characters of one message attribute, the JSON of one side's message metadata.
pub const MESSAGES_MAX_CHARS: usize = 16_000;

/// The most characters of message attributes one round's agent trace sends.
pub const ROUND_MESSAGES_MAX_CHARS: usize = 8_000_000;

/// The only attribute keys of agent spans, in the order they are exported: Milo's own and those of the OpenTelemetry
/// GenAI semantic conventions.
pub const AGENT_SPAN_ATTRIBUTES: [&str; 12] = [
    "milo.project.id",
    "milo.run.kind",
    "milo.messages",
    "milo.messages.history",
    "milo.messages.earlier",
    "gen_ai.operation.name",
    "gen_ai.agent.name",
    "gen_ai.request.model",
    "gen_ai.usage.input_tokens",
    "gen_ai.usage.output_tokens",
    "gen_ai.input.messages",
    "gen_ai.output.messages",
];

/// The attributes that carry message metadata, which [`MESSAGES_MAX_CHARS`] bounds instead of 200 characters.
pub const AGENT_MESSAGE_ATTRIBUTES: [&str; 2] = ["gen_ai.input.messages", "gen_ai.output.messages"];
