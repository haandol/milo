// Package telemetry exports the OpenTelemetry data Milo records about its own work to CloudWatch and X-Ray, and
// reads metrics back with PromQL.
//
// The data types and fixed attribute keys here are the core telemetry contract, which no Go domain package holds
// yet: every attribute is a fixed identifier or a value from a closed set, and an agent span's messages are
// metadata only (lengths, tool names, call ids, exit codes and the paths a patch changes), so no request text,
// person, file content, secret, model output or provider error ever becomes one. Export is evidence for
// operators only and never gates work.
package telemetry

// Kind is how a metric point aggregates.
type Kind string

// The metric point kinds.
const (
	// Gauge is a value observed now.
	Gauge Kind = "gauge"
	// Sum is a monotonic delta count.
	Sum Kind = "sum"
)

// Attributes are the only attribute keys Milo exports; values are identifiers or closed-set words.
var Attributes = []string{"milo.project.id", "milo.run.kind", "milo.outcome", "milo.tier"}

// Point is one metric value. At is milliseconds since the epoch.
type Point struct {
	Name       string
	Kind       Kind
	Value      float64
	Attributes map[string]string
	At         float64
}

// Span is one span of a run's trace: TraceID has 32 lowercase hex digits (one trace per run), SpanID 16, and
// ParentSpanID is empty for a root span. Start and End are milliseconds since the epoch.
type Span struct {
	TraceID      string
	SpanID       string
	ParentSpanID string
	Name         string
	Start        float64
	End          float64
	Attributes   map[string]string
	Failed       bool
}

// SpanKind is an agent span's kind: the round is the Code Runtime's entry span, a model call a client call it made.
type SpanKind string

// The agent span kinds.
const (
	Server SpanKind = "server"
	Client SpanKind = "client"
)

// AgentSpan is one span of a round's agent trace: the round (`invoke_agent`) or one model call (`chat`). Attribute
// values are strings or numbers.
type AgentSpan struct {
	TraceID      string
	SpanID       string
	ParentSpanID string
	Name         string
	Kind         SpanKind
	Start        float64
	End          float64
	Attributes   map[string]any
	Failed       bool
}

// Batch is data queued for export; AgentSpans are exported as the Code Runtime's service.
type Batch struct {
	Points     []Point
	Spans      []Span
	AgentSpans []AgentSpan
}

// Value is a PromQL result: the scalar Value, or nil and why it is unknown.
type Value struct {
	Value  *float64
	Reason string
}

// Component is a platform component that exports telemetry; each is its own service in the installation's
// namespace. The Code Runtime exports nothing itself: the control service sends the agent traces of its rounds on
// its behalf.
type Component string

// The components that export telemetry.
const (
	API           Component = "api"
	Dispatcher    Component = "dispatcher"
	ConductorStep Component = "conductor-step"
	CodeRuntime   Component = "code-runtime"
)

// Components lists every component.
var Components = []Component{API, Dispatcher, ConductorStep, CodeRuntime}

// Source is where exported telemetry comes from: the installation's namespace (`service.namespace`) and
// environment (`deployment.environment.name`).
type Source struct {
	Namespace   string
	Environment string
}

// Resource is the installation and component the data comes from, the attributes the application map groups by.
// Its component is never the Code Runtime.
type Resource struct {
	Source
	Component Component
}

// ServiceName is a component's `service.name`: distinct per component within one installation.
func ServiceName(namespace string, component Component) string {
	return namespace + "-" + string(component)
}

// MessagesMaxChars is the most characters of one message attribute, the JSON of one side's message metadata.
const MessagesMaxChars = 16_000

// RoundMessagesMaxChars is the most characters of message attributes one round's agent trace sends.
const RoundMessagesMaxChars = 8_000_000

// AgentSpanAttributes are the only attribute keys of agent-trace spans, in the order they are exported: Milo's own
// and the OpenTelemetry GenAI semantic conventions'.
var AgentSpanAttributes = []string{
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
}

// AgentMessageAttributes are the message attributes, which carry message metadata and are bounded by
// MessagesMaxChars instead of 200 characters.
var AgentMessageAttributes = []string{"gen_ai.input.messages", "gen_ai.output.messages"}

var messageKeys = func() map[string]bool {
	keys := map[string]bool{}
	for _, key := range AgentMessageAttributes {
		keys[key] = true
	}
	return keys
}()
