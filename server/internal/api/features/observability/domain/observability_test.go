package observabilitydomain

import (
	"encoding/json"
	"os"
	"strconv"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain/telemetry"
	"github.com/haandol/milo/server/internal/jsjson"
)

// recorded is what the TypeScript observability rules answered (the recorded TypeScript behavior,
// testdata/typescript-observability.json).
func recorded(t *testing.T, name string) any {
	t.Helper()
	raw, err := os.ReadFile("testdata/typescript-observability.json")
	if err != nil {
		t.Fatal(err)
	}
	value, err := jsjson.ParseBytes(raw)
	if err != nil {
		t.Fatal(err)
	}
	item, ok := value.(*jsjson.Object).Get(name)
	if !ok {
		t.Fatalf("no recorded %s", name)
	}
	return item
}

func field(item any, name string) any {
	value, _ := item.(*jsjson.Object).Get(name)
	return value
}

func stringify(value any) string { return string(jsjson.MustStringify(value)) }

const secret = "fixture-source-secret"

func redactSecret(text string) string { return strings.ReplaceAll(text, secret, "[redacted]") }
func keep(text string) string         { return text }

var run = cstore.RunsClass{ID: "run-1", ProjectID: "project-1", Kind: "change"}

// spanJSON is the span as the recorded agent traces hold it.
func spanJSON(s AgentSpan) *jsjson.Object {
	var parent any
	if s.ParentSpanID != nil {
		parent = *s.ParentSpanID
	}
	return jsjson.Obj("traceId", s.TraceID, "spanId", s.SpanID, "parentSpanId", parent, "name", s.Name, "kind", s.Kind,
		"start", s.Start, "end", s.End, "attributes", s.Attributes, "failed", s.Failed)
}

func spansJSON(spans []AgentSpan) string {
	list := make([]any, len(spans))
	for i, span := range spans {
		list[i] = spanJSON(span)
	}
	return stringify(list)
}

func str(value string) *string { return &value }
func count(value int64) *int64 { return &value }

// withoutMessages is a trace's spans without their message attributes and the mark of how many messages they
// show: the parts of a recorded TypeScript trace that held message content, which agent traces no longer carry
// (platform/observability ADR, 2026-12-08: metadata only).
func withoutMessages(t *testing.T, spans string) string {
	t.Helper()
	value, err := jsjson.Parse(spans)
	if err != nil {
		t.Fatal(err)
	}
	for _, span := range value.([]any) {
		attributes, _ := span.(*jsjson.Object).Object("attributes")
		for _, key := range attributes.Keys() {
			if key == "milo.messages" || key == InputMessagesKey || key == OutputMessagesKey ||
				strings.HasPrefix(key, "milo.messages.input.") || strings.HasPrefix(key, "milo.messages.output.") {
				attributes.Delete(key)
			}
		}
	}
	return stringify(value)
}

// The edge rounds of tests/agent-trace.test.ts: every span, its trace, ids, names, kinds, times, failure,
// models, token usage and conversation history is the one TypeScript made, byte for byte. The recorded
// rounds held message content and their spans its bounded copies; the contract now keeps message metadata
// only, so the rounds are read as their metadata and the message attributes are left out of the comparison
// (platform/observability ADR, 2026-12-08). The recorded traces of the content-bounding rounds (`rounds`,
// `messages`, `bounded`) pin rules that no longer exist and are not replayed; agent_trace_test.go tests the
// metadata in their place.
func TestAgentTraceEdges(t *testing.T) {
	t.Parallel()
	for _, item := range recorded(t, "edges").([]any) {
		name := field(item, "name").(string)
		subject := field(item, "subject")
		value, err := jsjson.Parse(field(item, "round").(string))
		if err != nil {
			t.Fatal(err)
		}
		redact := keep
		if field(item, "secret") == true {
			redact = redactSecret
		}
		spans := AgentTrace(TraceSubject{
			TraceID: field(subject, "traceId").(string), Key: field(subject, "key").(string),
			ProjectID: field(subject, "projectId").(string), Kind: field(subject, "kind").(string),
		}, roundOf(value.(*jsjson.Object)), redact)
		got := spansJSON(spans)
		want, ok := field(item, "spans").(string)
		if !ok {
			t.Fatalf("%s: no recorded spans", name)
		}
		if a, b := withoutMessages(t, got), withoutMessages(t, want); a != b {
			t.Errorf("%s: AgentTrace = %.3000s\nTypeScript %.3000s", name, a, b)
		}
		if strings.Contains(got, secret) {
			t.Errorf("%s: the secret is exported", name)
		}
	}
}

func TestTraceIDs(t *testing.T) {
	ids := recorded(t, "ids")
	runs := field(ids, "run").([]any)
	if RunTraceID("run-1") != runs[0] || RunTraceID("런-😀") != runs[1] {
		t.Errorf("RunTraceID = %s, TypeScript %s", RunTraceID("run-1"), runs[0])
	}
	validations := field(ids, "validation").([]any)
	got := []string{
		ValidationTraceID("policy-1", 3, []string{"case-b", "case-a", "case-é", "case-Z"}),
		ValidationTraceID("policy-1", 3, []string{"case-Z", "case-é", "case-a", "case-b"}),
		ValidationTraceID("policy-1", 4, []string{"case-b", "case-a", "case-é", "case-Z"}),
		ValidationTraceID("policy-1", 2.5, nil),
	}
	for i, id := range got {
		if id != validations[i] {
			t.Errorf("ValidationTraceID #%d = %s, TypeScript %s", i, id, validations[i])
		}
	}
	if got[0] != got[1] || got[0] == got[2] || len(got[0]) != 32 {
		t.Error("a validation's trace depends on the order of its cases or not on its revision")
	}
	benchmark := run
	benchmark.Benchmark = &cstore.RunBenchmark{}
	if RunSubject(&benchmark).Kind != "benchmark" || RunSubject(&run).Kind != "change" {
		t.Error("a benchmark replay's spans do not say so")
	}
	subject := ValidationSubject("project-1", "policy-1", 3, []string{"case-a"})
	if subject.Key != subject.TraceID || subject.Kind != "rubric_validation" || subject.ProjectID != "project-1" {
		t.Errorf("ValidationSubject = %+v", subject)
	}
}

// tests/alarm-metrics.test.ts: one document per record in the installation's namespace under its one
// dimension; names that are not alarm metrics and values that are not finite are left out, and nothing empty
// is written.
func TestAlarmMetricsDocument(t *testing.T) {
	for _, item := range recorded(t, "documents").([]any) {
		var values telemetry.AlarmMetricValues
		for _, pair := range field(item, "values").([]any) {
			pair := pair.([]any)
			value, err := strconv.ParseFloat(pair[1].(string), 64)
			if err != nil {
				t.Fatal(err)
			}
			values = append(values, telemetry.AlarmMetricValue{Metric: telemetry.AlarmMetric(pair[0].(string)), Value: value})
		}
		document := telemetry.AlarmMetricsDocument("milo", values, field(item, "at").(float64))
		got := "null"
		if document != nil {
			got = stringify(document)
		}
		if got != field(item, "document") {
			t.Errorf("telemetry.AlarmMetricsDocument = %s, TypeScript %s", got, field(item, "document"))
		}
	}
}

// tests/alarm-metrics.test.ts: work in flight as the dashboard counts it; run ends that could not be
// confirmed and unclear commit writes; the most consecutive infrastructure failures of a queued run.
func TestAlarmGauges(t *testing.T) {
	gauges := recorded(t, "gauges")
	var runs []cstore.RunsClass
	if err := json.Unmarshal(jsjson.MustStringify(field(gauges, "runs")), &runs); err != nil {
		t.Fatal(err)
	}
	var operations []cstore.Operation
	if err := json.Unmarshal(jsjson.MustStringify(field(gauges, "operations")), &operations); err != nil {
		t.Fatal(err)
	}
	want := field(gauges, "gauges")
	got := AlarmGaugesOf(runs, operations)
	if got.WorkInFlight != field(want, "workInFlight") || got.EndsAwaitingConfirmation != field(want, "endsAwaitingConfirmation") ||
		got.InfrastructureFailureStreak != field(want, "infrastructureFailureStreak") {
		t.Errorf("AlarmGaugesOf = %+v, TypeScript %s", got, stringify(want))
	}
	if empty := AlarmGaugesOf(nil, nil); empty != (AlarmGauges{}) || stringify(field(gauges, "empty")) !=
		`{"workInFlight":0,"endsAwaitingConfirmation":0,"infrastructureFailureStreak":0}` {
		t.Errorf("AlarmGaugesOf(none) = %+v", empty)
	}
}

// roundOf reads a recorded round with jsjson as the metadata the runtime now records of it: each part's
// length in place of its text.
func roundOf(value *jsjson.Object) ModelCallRound {
	round := ModelCallRound{WorkID: field(value, "workId").(string), Interrupted: field(value, "interrupted") == true}
	if model, ok := field(value, "model").(string); ok {
		round.Model = &model
	}
	for _, item := range field(value, "calls").([]any) {
		round.Calls = append(round.Calls, callOf(item.(*jsjson.Object)))
	}
	return round
}

func callOf(value *jsjson.Object) runtime.ModelCall {
	number := func(name string) *int64 {
		if n, ok := field(value, name).(float64); ok {
			return count(int64(n))
		}
		return nil
	}
	call := runtime.ModelCall{
		Model: field(value, "model").(string), StartedAt: *number("startedAt"), DurationMS: *number("durationMs"),
		InputTokens: number("inputTokens"), OutputTokens: number("outputTokens"), Failed: field(value, "failed") == true,
		Dropped: number("dropped"),
	}
	if omitted, ok := field(value, "contentOmitted").(bool); ok {
		call.MessagesOmitted = &omitted
	}
	if earlier, ok := field(value, "earlier").(*jsjson.Object); ok {
		call.Earlier = &runtime.ModelCallEarlier{Call: int64(field(earlier, "call").(float64)), Messages: int64(field(earlier, "messages").(float64))}
	}
	messages := func(name string) []runtime.ModelMessage {
		list := []runtime.ModelMessage{}
		for _, item := range field(value, name).([]any) {
			message := runtime.ModelMessage{Role: runtime.ModelMessageRole(field(item, "role").(string)), Parts: []runtime.ModelMessagePart{}}
			for _, part := range field(item, "parts").([]any) {
				p := runtime.ModelMessagePart{Type: runtime.TypeEnum(field(part, "type").(string))}
				if name, ok := field(part, "name").(string); ok {
					p.Name = str(name)
				}
				for _, key := range []string{"content", "arguments", "response"} {
					if text, ok := field(part, key).(string); ok {
						p.Length = int64(jsjson.Length(text))
					}
				}
				if id, ok := part.(*jsjson.Object).Get("id"); ok {
					if text, isText := id.(string); isText {
						p.ID = runtime.Of(text)
					} else {
						p.ID = runtime.Null[string]()
					}
				}
				message.Parts = append(message.Parts, p)
			}
			list = append(list, message)
		}
		return list
	}
	call.Input, call.Output = messages("input"), messages("output")
	return call
}
