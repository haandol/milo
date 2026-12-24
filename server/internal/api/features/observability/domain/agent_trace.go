package observabilitydomain

import (
	"crypto/sha256"
	"encoding/hex"
	"math"
	"slices"

	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	metrics "github.com/haandol/milo/server/internal/domain/telemetry"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The bounds of an agent trace's message metadata (core's telemetry contract). A model call's span carries
// each side's metadata in one attribute, so it stays far within the provider's per-span size.
const (
	// AgentMessageMaxChars is the most characters one message's metadata keeps as JSON; files a patch changes
	// beyond it are only counted. A message of the runtime's most parts fits it without files.
	AgentMessageMaxChars = 8_000
	// AgentMessagesMaxChars is the most characters of one side's attribute, the JSON of the messages it holds.
	AgentMessagesMaxChars = 16_000
	// AgentRoundMessagesMaxChars is the most characters of message attributes one round's agent trace sends,
	// newest calls first; older calls' spans go without messages and say so.
	AgentRoundMessagesMaxChars = 8_000_000
	// AgentLabelMaxChars is the most characters of JSON a tool call's id or name keeps once redacted.
	AgentLabelMaxChars = 200
	// AgentPathMaxChars is the most characters of JSON a changed file's path keeps once redacted.
	AgentPathMaxChars = 400
)

// The attributes of a model call's span that hold the metadata of the request messages it added (input) and
// of its response (output).
const (
	InputMessagesKey  = "gen_ai.input.messages"
	OutputMessagesKey = "gen_ai.output.messages"
)

// ModelCallRound is the model calls of one execution, as the trusted gateway recorded them: agent-trace
// evidence only, never stored with the run.
//
// It is the runner port's report (runtimeplatform.ModelCalls), defined here with the agent traces made of it.
type ModelCallRound struct {
	// WorkID is the execution the calls belong to.
	WorkID string
	// Model is the model the execution's result names; nil when it ended without one.
	Model *string
	Calls []runtime.ModelCall
	// Interrupted: the execution ended without a complete result (interrupted, failed or reported an error).
	Interrupted bool
}

// AgentSpan is one span of a round's agent trace: the round (`invoke_agent`, kind server) or one model call
// (`chat`, kind client).
type AgentSpan struct {
	// TraceID is the subject's trace.
	TraceID      string
	SpanID       string
	ParentSpanID *string
	Name         string
	Kind         string
	Start        float64
	End          float64
	// Attributes are identifiers, closed-set words and numbers, and the message metadata attributes, in the
	// order the trace sets them.
	Attributes *jsjson.Object
	Failed     bool
}

// JSON is the span as the agent trace records it.
func (s AgentSpan) JSON() *jsjson.Object {
	var parent any
	if s.ParentSpanID != nil {
		parent = *s.ParentSpanID
	}
	return jsjson.Obj("traceId", s.TraceID, "spanId", s.SpanID, "parentSpanId", parent, "name", s.Name, "kind", s.Kind,
		"start", s.Start, "end", s.End, "attributes", s.Attributes, "failed", s.Failed)
}

// TraceSubject is whose rounds an agent trace describes: a run, or a rubric validation that runs reviews
// without one.
type TraceSubject struct {
	TraceID string
	// Key distinguishes the subject's rounds from every other subject's.
	Key       string
	ProjectID string
	// Kind is the closed-set word the spans carry as `milo.run.kind`; the agent is `milo-<kind>`.
	Kind string
	// ParentSpanID is the span each round's `invoke_agent` span is a child of: a run's root span; empty for a
	// subject without one, whose rounds are roots of its trace.
	ParentSpanID string
}

// RunTraceID is the run's trace: its execution spans and its rounds' agent traces share it.
func RunTraceID(runID string) string { return metrics.RunTraceID(runID) }

// RunRootSpanID is the run's root span, named by the run's id alone: its execution segments' spans and its
// rounds' `invoke_agent` spans are its children.
func RunRootSpanID(runID string) string { return metrics.RunRootSpanID(runID) }

// SpanKind is the closed-set kind a run's spans carry: `benchmark` for a benchmark replay, the run's kind
// otherwise.
func SpanKind(run *cstore.RunsClass) string {
	if run.Benchmark != nil {
		return "benchmark"
	}
	return string(run.Kind)
}

// ValidationTraceID is the trace of one rubric validation, which belongs to no run: the policy revision it
// judges and the validation cases it judges with, in any order.
func ValidationTraceID(policyID string, revision float64, exampleIDs []string) string {
	cases := slices.Clone(exampleIDs)
	slices.SortFunc(cases, js.CompareUTF16)
	return hash(jsjson.Obj("trace", "rubric_validation", "policyId", policyID, "revision", revision, "cases", cases))[:32]
}

// RunSubject is the trace subject of a run's rounds, each under the run's root span.
func RunSubject(run *cstore.RunsClass) TraceSubject {
	return TraceSubject{TraceID: RunTraceID(run.ID), Key: run.ID, ProjectID: run.ProjectID, Kind: SpanKind(run),
		ParentSpanID: RunRootSpanID(run.ID)}
}

// ValidationSubject is the trace subject of a rubric validation's case reviews, which belong to no run: each
// round is a root of the validation's trace.
func ValidationSubject(projectID, policyID string, revision float64, exampleIDs []string) TraceSubject {
	traceID := ValidationTraceID(policyID, revision, exampleIDs)
	return TraceSubject{TraceID: traceID, Key: traceID, ProjectID: projectID, Kind: "rubric_validation"}
}

// GenAIFile is a file a traced patch changes: its redacted path, how, the path an update moves it to, and the
// lines added and removed.
type GenAIFile struct {
	Path    string
	Change  string
	MovedTo *string
	Added   int64
	Removed int64
}

// JSON is the file as its message holds it.
func (f GenAIFile) JSON() *jsjson.Object {
	file := jsjson.Obj("path", f.Path, "change", f.Change)
	if f.MovedTo != nil {
		file.Set("moved_to", *f.MovedTo)
	}
	return file.Set("added", f.Added).Set("removed", f.Removed)
}

// GenAIPart is the metadata of one part of a traced message: a text, a tool call (id, name, and the files a
// patch changes) or a tool's answer (id and exit code), each with its length.
type GenAIPart struct {
	Type   string
	ID     *string
	Name   string
	Length int64
	Files  []GenAIFile
	// OmittedFiles counts the files the patch changes beyond Files.
	OmittedFiles int64
	ExitCode     *int64
}

// JSON is the part as its message holds it.
func (p GenAIPart) JSON() *jsjson.Object {
	var id any
	if p.ID != nil {
		id = *p.ID
	}
	switch p.Type {
	case "text":
		return jsjson.Obj("type", p.Type, "length", p.Length)
	case "tool_call":
		part := jsjson.Obj("type", p.Type, "id", id, "name", p.Name, "length", p.Length)
		if len(p.Files) > 0 {
			files := make([]any, len(p.Files))
			for i, file := range p.Files {
				files[i] = file.JSON()
			}
			part.Set("files", files)
		}
		if p.OmittedFiles > 0 {
			part.Set("omitted_files", p.OmittedFiles)
		}
		return part
	default:
		part := jsjson.Obj("type", p.Type, "id", id, "length", p.Length)
		if p.ExitCode != nil {
			part.Set("exit_code", *p.ExitCode)
		}
		return part
	}
}

// GenAIMessage is a message's metadata as the agent trace keeps it, in the OpenTelemetry GenAI roles and part
// types: no text, tool argument or tool answer, only their lengths.
type GenAIMessage struct {
	Role  string
	Parts []GenAIPart
	// FinishReason is the response message's finish reason; empty on a request message, which has none.
	FinishReason string
}

// JSON is the message as its side's attribute holds it.
func (m GenAIMessage) JSON() *jsjson.Object {
	parts := make([]any, len(m.Parts))
	for i, part := range m.Parts {
		parts[i] = part.JSON()
	}
	message := jsjson.Obj("role", m.Role, "parts", parts)
	if m.FinishReason != "" {
		message.Set("finish_reason", m.FinishReason)
	}
	return message
}

func size(value *jsjson.Object) int { return jsjson.Length(string(jsjson.MustStringify(value))) }

// filesAllowance is what a part's file list adds to its message besides the files and the commas between
// them (`,"files":[]`), with the count of the files it leaves out at its longest (`,"omitted_files":` and 16
// digits).
const filesAllowance = 11 + 17 + 16

// TraceMessage is a message's metadata as the agent trace keeps it. Every tool call id, tool name and changed
// file path is redacted with the project's secrets first and only then cut to AgentLabelMaxChars (a path to
// AgentPathMaxChars) of JSON, so a cut never leaves part of a secret behind. A patch keeps its files, in
// order, while the message stays within AgentMessageMaxChars; the files past it are counted with those the
// runtime left out.
func TraceMessage(message runtime.ModelMessage, redact func(string) string) GenAIMessage {
	label := func(value string, limit int) string { return cut(redact(value), limit) }
	traced := GenAIMessage{Role: string(message.Role), Parts: []GenAIPart{}}
	pending := make([][]GenAIFile, len(message.Parts))
	for index, part := range message.Parts {
		traced.Parts = append(traced.Parts, GenAIPart{Type: string(part.Type), Length: part.Length})
		p := &traced.Parts[index]
		if value, ok := part.ID.Get(); ok {
			id := label(value, AgentLabelMaxChars)
			p.ID = &id
		}
		switch part.Type {
		case "tool_call":
			if part.Name != nil {
				p.Name = label(*part.Name, AgentLabelMaxChars)
			}
			if part.OmittedFiles != nil {
				p.OmittedFiles = *part.OmittedFiles
			}
			for _, file := range part.Files {
				changed := GenAIFile{Path: label(file.Path, AgentPathMaxChars), Change: string(file.Change), Added: file.Added, Removed: file.Removed}
				if file.MovedTo != nil {
					moved := label(*file.MovedTo, AgentPathMaxChars)
					changed.MovedTo = &moved
				}
				pending[index] = append(pending[index], changed)
			}
			p.OmittedFiles += int64(len(pending[index]))
		case "tool_call_response":
			p.ExitCode = part.ExitCode
		}
	}
	remaining := AgentMessageMaxChars - size(traced.JSON())
	for index, files := range pending {
		if len(files) > 0 {
			remaining -= filesAllowance
		}
		for _, file := range files {
			cost := size(file.JSON()) + 1
			if cost > remaining {
				return traced
			}
			remaining -= cost
			traced.Parts[index].Files = append(traced.Parts[index].Files, file)
			traced.Parts[index].OmittedFiles--
		}
	}
	return traced
}

// sideMessages is the JSON of one side's messages in one attribute, in conversation order, within
// AgentMessagesMaxChars. Only the oldest messages that do not fit are left out, so a side keeps its latest
// messages; whole is false when one was. A side without messages is an empty list.
func sideMessages(messages []GenAIMessage) (attribute string, whole bool) {
	var held []string
	length := 2
	whole = true
	for i := len(messages) - 1; i >= 0; i-- {
		if len(messages[i].Parts) == 0 {
			continue
		}
		text := string(jsjson.MustStringify(messages[i].JSON()))
		cost := jsjson.Length(text)
		if len(held) > 0 {
			cost++
		}
		if length+cost > AgentMessagesMaxChars {
			whole = false
			break
		}
		held = append(held, text)
		length += cost
	}
	slices.Reverse(held)
	b := []byte{'['}
	for j, message := range held {
		if j > 0 {
			b = append(b, ',')
		}
		b = append(b, message...)
	}
	return string(append(b, ']')), whole
}

// AgentTrace is the agent trace of one round, whichever task ran it and whether it answered a result or
// ended without one (then failed): an `invoke_agent` span in its subject's trace, under the subject's parent
// span when it has one (a run's root), and, under it, one `chat`
// span per model call with the OpenTelemetry GenAI attributes. The round's token usage sums every call's, and
// every call keeps its model, usage and duration. A call's input messages are the ones it added; the span of
// the earlier call whose conversation it continues is named in `milo.messages.history`. Messages are metadata
// only (see TraceMessage), one side in one attribute (see sideMessages). A call shown with only some of the
// messages it added or answered is marked `partial`, and one without messages `omitted`: recorded so, or an
// older call of a round whose metadata exceeds AgentRoundMessagesMaxChars. No content and no reasoning is
// ever part of it. No model call, no trace.
func AgentTrace(subject TraceSubject, round ModelCallRound, redact func(string) string) []AgentSpan {
	calls := round.Calls
	if len(calls) == 0 {
		return []AgentSpan{}
	}
	agent := "milo-" + subject.Kind
	agentID := hash(jsjson.Obj("agent", subject.Key, "round", round.WorkID))[:16]
	common := func() *jsjson.Object {
		return jsjson.Obj("milo.project.id", subject.ProjectID, "milo.run.kind", subject.Kind)
	}
	start, end := math.Inf(1), math.Inf(-1)
	for _, call := range calls {
		start = math.Min(start, float64(call.StartedAt))
		end = math.Max(end, ended(call))
	}
	roundModel := calls[len(calls)-1].Model
	if round.Model != nil {
		roundModel = *round.Model
	}
	attributes := common().
		Set("gen_ai.operation.name", "invoke_agent").
		Set("gen_ai.agent.name", agent).
		Set("gen_ai.request.model", modelName(roundModel))
	if tokens, ok := total(calls, func(call runtime.ModelCall) *int64 { return call.InputTokens }); ok {
		attributes.Set("gen_ai.usage.input_tokens", tokens)
	}
	if tokens, ok := total(calls, func(call runtime.ModelCall) *int64 { return call.OutputTokens }); ok {
		attributes.Set("gen_ai.usage.output_tokens", tokens)
	}
	var root *string
	if subject.ParentSpanID != "" {
		parent := subject.ParentSpanID
		root = &parent
	}
	spans := []AgentSpan{{
		TraceID: subject.TraceID, SpanID: agentID, ParentSpanID: root, Name: "invoke_agent " + agent, Kind: "server",
		Start: start, End: math.Max(start, end), Attributes: attributes, Failed: round.Interrupted,
	}}
	spanIDs := make([]string, len(calls))
	for index := range calls {
		spanIDs[index] = hash(jsjson.Obj("agent", subject.Key, "round", round.WorkID, "call", index))[:16]
	}
	// Newest calls first, each call's bounded metadata counts against what one round's trace sends.
	type shown struct {
		input, output string
		whole         bool
	}
	contents := make([]*shown, len(calls))
	remaining := AgentRoundMessagesMaxChars
	for index := len(calls) - 1; index >= 0; index-- {
		call := calls[index]
		if call.MessagesOmitted != nil && *call.MessagesOmitted {
			continue
		}
		input := make([]GenAIMessage, len(call.Input))
		for i, message := range call.Input {
			input[i] = TraceMessage(message, redact)
		}
		output := make([]GenAIMessage, len(call.Output))
		for i, message := range call.Output {
			traced := TraceMessage(message, redact)
			switch {
			case call.Failed:
				traced.FinishReason = "error"
			case slices.ContainsFunc(traced.Parts, func(part GenAIPart) bool { return part.Type == "tool_call" }):
				traced.FinishReason = "tool_call"
			default:
				traced.FinishReason = "stop"
			}
			output[i] = traced
		}
		inputJSON, inputWhole := sideMessages(input)
		outputJSON, outputWhole := sideMessages(output)
		cost := jsjson.Length(inputJSON) + jsjson.Length(outputJSON)
		if cost > remaining {
			remaining = 0
			continue
		}
		remaining -= cost
		dropped := call.Dropped != nil && *call.Dropped != 0
		contents[index] = &shown{input: inputJSON, output: outputJSON, whole: inputWhole && outputWhole && !dropped}
	}
	for index, call := range calls {
		attributes := common().
			Set("gen_ai.operation.name", "chat").
			Set("gen_ai.request.model", modelName(call.Model))
		if call.InputTokens != nil {
			attributes.Set("gen_ai.usage.input_tokens", *call.InputTokens)
		}
		if call.OutputTokens != nil {
			attributes.Set("gen_ai.usage.output_tokens", *call.OutputTokens)
		}
		// The conversation the call continues is in the earlier call's span, not repeated in this one.
		if history := call.Earlier; history != nil && history.Call < int64(index) {
			if history.Call >= 0 {
				attributes.Set("milo.messages.history", spanIDs[history.Call])
			}
			attributes.Set("milo.messages.earlier", history.Messages)
		}
		// A call whose messages were left out says so instead of showing an empty or partial exchange.
		if shown := contents[index]; shown != nil {
			attributes.Set(InputMessagesKey, shown.input)
			attributes.Set(OutputMessagesKey, shown.output)
			if !shown.whole {
				attributes.Set("milo.messages", "partial")
			}
		} else {
			attributes.Set("milo.messages", "omitted")
		}
		parent := agentID
		spans = append(spans, AgentSpan{
			TraceID: subject.TraceID, SpanID: spanIDs[index], ParentSpanID: &parent, Name: "chat " + modelName(call.Model),
			Kind: "client", Start: float64(call.StartedAt), End: math.Max(float64(call.StartedAt), ended(call)),
			Attributes: attributes, Failed: call.Failed,
		})
	}
	return spans
}

func ended(call runtime.ModelCall) float64 { return float64(call.StartedAt) + float64(call.DurationMS) }

// total is the sum of the calls' counts, an unknown count as 0; false when no call knows its count.
func total(calls []runtime.ModelCall, count func(runtime.ModelCall) *int64) (float64, bool) {
	sum, known := 0.0, false
	for _, call := range calls {
		if value := count(call); value != nil {
			sum += float64(*value)
			known = true
		}
	}
	return sum, known
}

// modelName is a model id as spans carry it: 1 to 200 of A-Z, a-z, 0-9 and `._:/@-`, `unknown` otherwise.
func modelName(value string) string {
	if len(value) == 0 || len(value) > 200 {
		return "unknown"
	}
	for i := 0; i < len(value); i++ {
		c := value[i]
		if !(c >= 'A' && c <= 'Z' || c >= 'a' && c <= 'z' || c >= '0' && c <= '9' || c == '.' || c == '_' ||
			c == ':' || c == '/' || c == '@' || c == '-') {
			return "unknown"
		}
	}
	return value
}

// cost is the characters (UTF-16 code units) a text takes inside a JSON attribute.
func cost(text string) int { return jsjson.Length(string(jsjson.AppendQuote(nil, text))) - 2 }

// cut is the longest beginning of text whose JSON form fits budget, never ending in half a surrogate pair.
func cut(text string, budget int) string {
	if cost(text) <= budget {
		return text
	}
	units := jsjson.ToUTF16(text)
	prefix := func(n int) string { return jsjson.FromUTF16(units[:n]) }
	low, high := 0, min(len(units), budget)
	for low < high {
		middle := (low + high + 1) / 2
		if cost(prefix(middle)) <= budget {
			low = middle
		} else {
			high = middle - 1
		}
	}
	if low > 0 && units[low-1] >= 0xd800 && units[low-1] <= 0xdbff {
		low--
	}
	return prefix(low)
}

func hash(value any) string {
	sum := sha256.Sum256(jsjson.MustStringify(value))
	return hex.EncodeToString(sum[:])
}
