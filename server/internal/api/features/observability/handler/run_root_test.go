package observabilityhandler

import (
	"sync"
	"testing"

	"github.com/haandol/milo/server/internal/api/apitest"
	observabilitydomain "github.com/haandol/milo/server/internal/api/features/observability/domain"
	"github.com/haandol/milo/server/internal/api/platform"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	"github.com/haandol/milo/server/internal/api/platform/telemetry"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	metrics "github.com/haandol/milo/server/internal/domain/telemetry"
)

// traced is a port that keeps every span and spans-exported count it is given, from any process.
type traced struct {
	flushing
	mu       sync.Mutex
	spans    []telemetry.Span
	agents   []telemetry.AgentSpan
	exported float64
}

func (p *traced) Emit(batch telemetry.Batch) {
	p.mu.Lock()
	defer p.mu.Unlock()
	p.spans = append(p.spans, batch.Spans...)
	p.agents = append(p.agents, batch.AgentSpans...)
	for _, point := range batch.Points {
		if point.Name == metrics.MetricSpans {
			p.exported += point.Value
		}
	}
}

// node is one span of a trace as the parent chain reads it.
type node struct{ trace, parent, name string }

// trace is every span the port was given by id; the second id of a span overwrites the first, as one span sent
// twice is one span of the trace.
func (p *traced) trace() map[string]node {
	p.mu.Lock()
	defer p.mu.Unlock()
	nodes := map[string]node{}
	for _, span := range p.spans {
		nodes[span.SpanID] = node{span.TraceID, span.ParentSpanID, span.Name}
	}
	for _, span := range p.agents {
		nodes[span.SpanID] = node{span.TraceID, span.ParentSpanID, span.Name}
	}
	return nodes
}

// roots are the ids of the spans without a parent.
func roots(nodes map[string]node) []string {
	var ids []string
	for id, span := range nodes {
		if span.parent == "" {
			ids = append(ids, id)
		}
	}
	return ids
}

// reaches fails unless every span's parent chain, in the trace, ends at root.
func reaches(t *testing.T, nodes map[string]node, traceID, root string) {
	t.Helper()
	for id, span := range nodes {
		if span.trace != traceID {
			t.Errorf("span %s (%s) is in trace %s, want %s", id, span.name, span.trace, traceID)
		}
		at, seen := id, map[string]bool{}
		for at != root {
			if seen[at] {
				t.Fatalf("span %s (%s) has a parent cycle", id, span.name)
			}
			seen[at] = true
			parent, ok := nodes[at]
			if !ok || parent.parent == "" {
				t.Fatalf("span %s (%s) does not reach the root %s: its chain stops at %s", id, span.name, root, at)
			}
			at = parent.parent
		}
	}
}

// process is one process's factory telemetry over the shared store, port and clock.
func process(t *testing.T, store platform.StateStore, port telemetry.Port, now *int64) *FactoryTelemetry {
	t.Helper()
	c, err := platform.NewContext(platform.Dependencies{Store: store, Telemetry: port, Now: func() int64 { return *now }})
	if err != nil {
		t.Fatal(err)
	}
	return NewFactoryTelemetry(c)
}

func round(work string, at int64) runtimeplatform.ModelCallRound {
	tokens := int64(10)
	return runtimeplatform.ModelCallRound{WorkID: work, Calls: []rt.ModelCall{
		{Model: "model-1", StartedAt: at, DurationMS: 100, InputTokens: &tokens, OutputTokens: &tokens},
		{Model: "model-1", StartedAt: at + 200, DurationMS: 100, InputTokens: &tokens, OutputTokens: &tokens},
	}}
}

// A run whose two execution segments ran in two processes, each recording one round, has one root span in its
// trace: named by the run's id alone, from the run's creation to its end, and every segment, round and model
// call span reaches it through its parents. The root is counted among the spans exported. Resumed and ended
// again, the run sends the same root again to its new end; its trace still has that one root, and the resumed
// segment and round hang under it.
func TestARunsTraceHasOneRootEverySpanReaches(t *testing.T) {
	t.Parallel()
	store := apitest.NewDatabase(t).Store()
	port := &traced{flushing: flushing{enabled: true, flush: func() {}}}
	now := int64(1_000)
	first, second := process(t, store, port, &now), process(t, store, port, &now)
	run := &cstore.RunsClass{ID: "run-1", ProjectID: "project-1", Kind: cstore.RunKindChange, CreatedAt: 500,
		Status: cstore.AwaitingExternal, Revision: 4}
	traceID, root := observabilitydomain.RunTraceID(run.ID), observabilitydomain.RunRootSpanID(run.ID)
	if root != "e1413d30639fdc6b" {
		t.Fatalf("root span %s: the id of a run's root must not depend on the process or the release", root)
	}

	// The first segment's step records a round and stops while the run waits for an external result.
	if err := first.RoundRecorded(t.Context(), run, round("work-1", 1_100)); err != nil {
		t.Fatal(err)
	}
	segment := 900.0
	now = 1_500
	first.RunEnded(run, &segment, 0, true, false)
	if found := roots(port.trace()); len(found) != 0 {
		t.Fatalf("roots %v before the run ended, want none yet", found)
	}

	// Another process's step follows the second segment to the run's end.
	run.Status, run.Revision = cstore.RunStatusCompleted, 5
	if err := second.RoundRecorded(t.Context(), run, round("work-2", 2_100)); err != nil {
		t.Fatal(err)
	}
	segment, now = 2_000.0, 3_000
	second.RunEnded(run, &segment, 1, true, true)
	nodes := port.trace()
	if found := roots(nodes); len(found) != 1 || found[0] != root {
		t.Fatalf("roots %v, want the run's root %s only", found, root)
	}
	reaches(t, nodes, traceID, root)
	// Two segments, the root; two rounds of two calls each.
	if len(port.spans) != 3 || len(port.agents) != 6 || port.exported != 3 {
		t.Fatalf("%d run spans, %d agent spans, %v counted; want 3, 6 and 3", len(port.spans), len(port.agents), port.exported)
	}
	ended := port.spans[len(port.spans)-1]
	want := map[string]string{"milo.project.id": "project-1", "milo.run.kind": "change", "milo.outcome": "completed"}
	if ended.SpanID != root || ended.Name != "milo.run" || ended.Start != 500 || ended.End != 3_000 || ended.Failed ||
		len(ended.Attributes) != len(want) {
		t.Fatalf("root %+v, want milo.run from the run's creation to its end", ended)
	}
	for key, value := range want {
		if ended.Attributes[key] != value {
			t.Errorf("root attribute %s = %q, want %q", key, ended.Attributes[key], value)
		}
	}

	// Resumed, the run executes once more and fails: the same root, to the new end, and nothing else is a root.
	run.Status, run.Revision = cstore.RunStatusFailed, 8
	if err := first.RoundRecorded(t.Context(), run, round("work-3", 4_100)); err != nil {
		t.Fatal(err)
	}
	segment, now = 4_000.0, 5_000
	first.RunEnded(run, &segment, 2, true, true)
	nodes = port.trace()
	if found := roots(nodes); len(found) != 1 || found[0] != root {
		t.Fatalf("roots %v after the resumed end, want the run's root %s only", found, root)
	}
	reaches(t, nodes, traceID, root)
	again := port.spans[len(port.spans)-1]
	if again.SpanID != root || again.Start != 500 || again.End != 5_000 || !again.Failed || again.Attributes["milo.outcome"] != "failed" {
		t.Fatalf("root sent again %+v, want the same root to the resumed end, failed", again)
	}
}

// A write that records a run's end without an execution stopping there (a cancellation, a confirmed or settled
// end) sends the root alone and counts it; a later write that records the same end again sends nothing.
func TestAnEndWithoutASegmentSendsTheRootOnce(t *testing.T) {
	t.Parallel()
	port := &traced{flushing: flushing{enabled: true, flush: func() {}}}
	now := int64(2_000)
	factory := process(t, nil, port, &now)
	run := &cstore.RunsClass{ID: "run-2", ProjectID: "project-1", Kind: cstore.RunKindAnalysis, CreatedAt: 700,
		Status: cstore.RunStatusCancelled}
	factory.RunEnded(run, nil, 0, true, true)
	factory.RunEnded(run, nil, 0, true, false)
	if len(port.spans) != 1 || port.exported != 1 {
		t.Fatalf("%d spans, %v counted; want the root once", len(port.spans), port.exported)
	}
	span := port.spans[0]
	if span.SpanID != observabilitydomain.RunRootSpanID(run.ID) || span.ParentSpanID != "" || span.Start != 700 ||
		span.End != 2_000 || !span.Failed || span.Attributes["milo.outcome"] != "cancelled" {
		t.Fatalf("root %+v", span)
	}
}

// A rubric validation belongs to no run: its rounds keep being roots of the validation's own trace.
func TestAValidationsRoundsHaveNoRunRoot(t *testing.T) {
	t.Parallel()
	store := apitest.NewDatabase(t).Store()
	port := &traced{flushing: flushing{enabled: true, flush: func() {}}}
	now := int64(1_000)
	factory := process(t, store, port, &now)
	if err := factory.ValidationRound(t.Context(), "project-1", "policy-1", 3, []string{"case-a"}, round("work-1", 100)); err != nil {
		t.Fatal(err)
	}
	nodes := port.trace()
	found := roots(nodes)
	if len(found) != 1 || nodes[found[0]].name != "invoke_agent milo-rubric_validation" {
		t.Fatalf("roots %v of %v, want the validation round only", found, nodes)
	}
	reaches(t, nodes, observabilitydomain.ValidationTraceID("policy-1", 3, []string{"case-a"}), found[0])
}
