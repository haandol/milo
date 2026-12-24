package control

import (
	"context"
	"encoding/json"
	"math"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/haandol/milo/server/internal/domain/telemetry"

	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/budget"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// The cases of tests/alarm-metrics.test.ts that run a dispatcher pass or a conductor step and judge the alarm
// metrics it records. Its pure cases — the Embedded Metric Format document, a missing or failing sink, the gauges
// from canonical state — are ported in server/internal/api/features/observability/domain (TestAlarmMetricsDocument,
// TestRecordAlarmMetrics, TestAlarmGauges) and replayed in its handler (TestAlarmMetricsAsTypeScript).
//
// This file also holds the helpers that answer the ports as a recorded TypeScript test's ports answered (am…),
// which the other ported files of this package use.

// amSinkMu serializes the tests that configure the process-global alarm metrics sink.
var amSinkMu sync.Mutex

// amLines configures the alarm metrics sink for the test, serialized with every other test that configures it,
// and restores it (none) when the test ends; the answer reads the lines written so far, and clears them when
// asked.
func amLines(t *testing.T) (lines func() []string, clear func()) {
	t.Helper()
	amSinkMu.Lock()
	var mu sync.Mutex
	var written []string
	telemetry.ConfigureAlarmMetrics(&telemetry.AlarmMetricsSink{Namespace: "milo", Write: func(line string) {
		mu.Lock()
		defer mu.Unlock()
		written = append(written, line)
	}})
	t.Cleanup(func() {
		telemetry.ConfigureAlarmMetrics(nil)
		amSinkMu.Unlock()
	})
	return func() []string {
			mu.Lock()
			defer mu.Unlock()
			return slices.Clone(written)
		}, func() {
			mu.Lock()
			defer mu.Unlock()
			written = nil
		}
}

// amDocuments are the lines as JSON objects.
func amDocuments(t *testing.T, lines []string) []*jsjson.Object {
	t.Helper()
	out := make([]*jsjson.Object, len(lines))
	for i, line := range lines {
		out[i] = parsedObject(t, []byte(line))
	}
	return out
}

// amMetricNames are the CloudWatch names of the alarm metrics.
var amMetricNames = []string{"WorkInFlight", "WorkProgressed", "EndsAwaitingConfirmation", "InfrastructureFailureStreak",
	"UnansweredReadStops", "DailyTokens", "DailyTokenLimit"}

// amOnlyMetrics checks that a document holds the EMF metadata, the installation dimension and alarm metrics, and
// nothing else.
func amOnlyMetrics(t *testing.T, document *jsjson.Object) {
	t.Helper()
	for _, key := range document.Keys() {
		if key != "_aws" && key != "Installation" && !slices.Contains(amMetricNames, key) {
			t.Errorf("a document holds %q: %s", key, asJSON(document))
		}
	}
	if installation, _ := document.String("Installation"); installation != "milo" {
		t.Errorf("installation %q", installation)
	}
	for _, name := range amMetricNames {
		if value, ok := document.Get(name); ok {
			if _, number := value.(float64); !number {
				t.Errorf("%s is %v", name, value)
			}
		}
	}
}

// amPorts are the recorded calls of the test's calls on the port's operation, in the order they were made.
func amPorts(c *recordedTestCase, port, operation string) []recordedPortCall {
	var out []recordedPortCall
	for _, call := range c.Calls {
		for _, p := range call.Ports {
			if p.Port == port && p.Operation == operation && p.Failure == nil && !p.Pending {
				out = append(out, p)
			}
		}
	}
	return out
}

// amArgs are a recorded port call's arguments.
func amArgs(t testing.TB, p recordedPortCall) []json.RawMessage {
	t.Helper()
	var args []json.RawMessage
	if err := json.Unmarshal(p.Args, &args); err != nil {
		t.Fatal(err)
	}
	return args
}

// amDecode decodes a recorded answer.
func amDecode[T any](t testing.TB, raw json.RawMessage) *T {
	t.Helper()
	var out T
	if err := json.Unmarshal(raw, &out); err != nil {
		t.Fatalf("a recorded answer is not a %T: %v", out, err)
	}
	return &out
}

// amSourceAnswer decodes a recorded answer of a source operation into what the Go port answers.
func amSourceAnswer(t testing.TB, operation string, raw json.RawMessage) any {
	t.Helper()
	if string(raw) == "null" {
		return nil
	}
	switch operation {
	case "probe":
		return amDecode[sourceport.ProbeResult](t, raw)
	case "snapshot":
		return amDecode[rt.RuntimeSnapshot](t, raw)
	case "pull", "findPull", "publish":
		return amDecode[cstore.RemotePull](t, raw)
	case "readBranch":
		return amDecode[string](t, raw)
	case "containsCommit":
		return amDecode[bool](t, raw)
	case "branchPulls":
		return *amDecode[[]sourceport.BranchPull](t, raw)
	case "reviewState":
		return amDecode[sourceport.PullReviewState](t, raw)
	case "tierComment":
		return amDecode[sourceport.TierComment](t, raw)
	case "ciFailures":
		return *amDecode[[]sourceport.CIFailure](t, raw)
	case "rerunChecks":
		return *amDecode[[]string](t, raw)
	case "upsertTierComment":
		return *amDecode[string](t, raw)
	}
	return nil
}

// amAnswerSource answers the world's source provider as the recorded test's answered: each operation of a
// repository whose arguments after the connection (and credential) are text — a probe, a snapshot of a commit, a pull request by
// its id, a branch read — with the recorded answer of the same arguments (the last one recorded), or the recorded
// failure; every other operation fails as the world's does unless set later.
func amAnswerSource(t testing.TB, w *world, c *recordedTestCase) {
	t.Helper()
	type answer struct {
		value   json.RawMessage
		failure *string
	}
	answers := map[string]map[string]answer{}
	for _, call := range c.Calls {
		for _, p := range call.Ports {
			if p.Port != "source" || p.Pending {
				continue
			}
			args := amArgs(t, p)
			if len(args) < 2 {
				continue
			}
			key, ok := amTextKey(args[2:])
			if !ok {
				continue
			}
			key = amRepository(args[0]) + key
			if answers[p.Operation] == nil {
				answers[p.Operation] = map[string]answer{}
			}
			answers[p.Operation][key] = answer{value: p.Answer, failure: p.Failure}
		}
	}
	for operation, byArgs := range answers {
		w.source.on(operation, func(args ...any) (any, error) {
			rest := make([]json.RawMessage, 0, len(args))
			for _, arg := range args[1:] {
				text, ok := arg.(string)
				if !ok {
					return nil, domain.NewError(domain.ProviderUnavailable)
				}
				encoded, _ := json.Marshal(text)
				rest = append(rest, encoded)
			}
			key, _ := amTextKey(rest)
			encoded, _ := json.Marshal(args[0])
			recorded, ok := byArgs[amRepository(encoded)+key]
			if !ok {
				return nil, domain.NewError(domain.NotFound)
			}
			if recorded.failure != nil {
				return nil, domain.NewError(domain.Code(*recorded.failure))
			}
			return amSourceAnswer(t, operation, recorded.value), nil
		})
	}
}

// amRepository is the repository a source connection names, as the recorded or the Go port's argument holds it.
func amRepository(connection json.RawMessage) string {
	var fields map[string]json.RawMessage
	_ = json.Unmarshal(connection, &fields)
	for _, name := range []string{"repository", "Repository"} {
		var repository string
		if json.Unmarshal(fields[name], &repository) == nil && repository != "" {
			return repository
		}
	}
	return ""
}

// amTextKey is the key of arguments that are all text; false for any other.
func amTextKey(args []json.RawMessage) (string, bool) {
	texts := make([]string, len(args))
	for i, arg := range args {
		if err := json.Unmarshal(arg, &texts[i]); err != nil {
			return "", false
		}
	}
	encoded, _ := json.Marshal(texts)
	return string(encoded), true
}

// amAnswerRunner answers the world's runner as the recorded test's answered each phase of its work, in order: the
// n-th call of a phase takes the n-th recorded answer of that phase (the last one again past them).
func amAnswerRunner(t testing.TB, w *world, c *recordedTestCase) {
	t.Helper()
	answers := map[string][]json.RawMessage{}
	for _, p := range amPorts(c, "runner", "perform") {
		var input struct {
			Phase string `json:"phase"`
		}
		if err := json.Unmarshal(amArgs(t, p)[0], &input); err != nil {
			t.Fatal(err)
		}
		answers[input.Phase] = append(answers[input.Phase], p.Answer)
	}
	var mu sync.Mutex
	taken := map[string]int{}
	w.runner.mu.Lock()
	w.runner.respond = func(_ context.Context, input any, workID string) (*runtimeplatform.WorkResult, error) {
		phase := phaseOf(input)
		mu.Lock()
		recorded := answers[phase]
		n := taken[phase]
		taken[phase]++
		mu.Unlock()
		if len(recorded) == 0 {
			return nil, &runtimeplatform.InfrastructureFailure{Code: "tool_unavailable"}
		}
		result := &runtimeplatform.WorkResult{WorkID: workID}
		if err := json.Unmarshal(recorded[min(n, len(recorded)-1)], &result.RuntimeWorkResult); err != nil {
			return nil, err
		}
		return result, nil
	}
	w.runner.mu.Unlock()
}

// amOne is the one stored record of the kind that matches; the test fails unless exactly one does.
func amOne(t *testing.T, w *world, kind string, matches func(record *jsjson.Object) bool) *jsjson.Object {
	t.Helper()
	var found []*jsjson.Object
	for _, record := range w.list(store.Kind(kind)) {
		if matches(record) {
			found = append(found, record)
		}
	}
	if len(found) != 1 {
		t.Fatalf("%d %s records match, want 1", len(found), kind)
	}
	return found[0]
}

// amWholeSliceMS is a step slice that never elapses: the step follows the run's work until the work settles, so
// what it answers is where the work ends, not how far it got in some seconds of real time on a loaded machine.
const amWholeSliceMS = math.MaxInt64 / int64(time.Millisecond)

// amWorld is a world over the records the recorded call began with, on its clock.
func amWorld(t *testing.T, call *recordedCall, options worldOptions) *world {
	t.Helper()
	options.Now = call.Now
	w := newWorld(t, options)
	seedState(t, w.store, recordedFixture(t), call)
	return w
}

// tests/alarm-metrics.test.ts > where the control service records alarm metrics > records the gauges once a
// scheduled pass, and a run end as progress, with no project or request text
func TestAScheduledPassRecordsTheGaugesOnceAndARunEndCountsAsProgress(t *testing.T) {
	lines, clear := amLines(t)
	c := recordedTest(t, "records the gauges once a scheduled pass, and a run end as progress")
	first := c.call(t, "dispatchPass", 0)
	w := amWorld(t, first, worldOptions{})
	amAnswerSource(t, w, c)
	amAnswerRunner(t, w, c)
	publishes := amPorts(c, "source", "publish")
	if len(publishes) != 1 {
		t.Fatalf("%d recorded publications", len(publishes))
	}
	w.source.on("publish", func(args ...any) (any, error) {
		pull := amDecode[cstore.RemotePull](t, publishes[0].Answer)
		pull.Branch = args[1].(sourceport.PublishInput).Branch
		return pull, nil
	})
	project := amOne(t, w, "projects", func(*jsjson.Object) bool { return true })
	actor := amOne(t, w, "users", func(*jsjson.Object) bool { return true })
	queued := amOne(t, w, "runs", func(run *jsjson.Object) bool {
		return textAt(run, "status") == "queued" && textAt(run, "kind") == "change"
	})
	request := amOne(t, w, "requests", func(*jsjson.Object) bool { return true })
	if !strings.Contains(textAt(request, "body"), "sk-test-secret") || textAt(request, "title") != "Fix guide" {
		t.Fatalf("the seeded request is not the case's: %s", asJSON(request))
	}
	queuedID := textAt(queued, "id")

	clear()
	if answer, err := w.pass(PassOptions{BudgetMS: MS(0), HandoffBy: MS(0)}); err != nil || answer.Status != Dispatched {
		t.Fatalf("the pass answered %v, %v", answer, err)
	}
	var gauges []*jsjson.Object
	for _, document := range amDocuments(t, lines()) {
		if _, ok := document.Get("WorkInFlight"); ok {
			gauges = append(gauges, document)
		}
	}
	if len(gauges) != 1 {
		t.Fatalf("%d gauge documents, want 1: %v", len(gauges), lines())
	}
	// The installation's tokens over the last 24 hours, as the dispatcher counts them before it assigns work, and
	// the default daily cap.
	var runs []*cstore.RunsClass
	for _, record := range w.list("runs") {
		runs = append(runs, decodedAs[cstore.RunsClass](t, "runs", record))
	}
	daily := budget.WindowTokens(runs, float64(w.clock.Now()), 24*60*60*1000)
	for name, want := range map[string]float64{"WorkInFlight": 1, "WorkProgressed": 0, "EndsAwaitingConfirmation": 0,
		"InfrastructureFailureStreak": 0, "DailyTokens": daily, "DailyTokenLimit": 400_000_000} {
		if got, _ := gauges[0].Number(name); got != want {
			t.Errorf("%s = %v, want %v", name, got, want)
		}
		if _, ok := gauges[0].Get(name); !ok {
			t.Errorf("no %s", name)
		}
	}
	written := lines()

	clear()
	conductor := w.run(queuedID).Conductor
	held, ok := conductor.Get()
	if !ok {
		t.Fatal("the pass claimed no conductor for the queued change")
	}
	event, _ := json.Marshal(map[string]any{"runId": queuedID, "conductor": held.ID, "loop": 0})
	step, err := conductorStep(context.Background(), w.services.Runs, w.services.FactoryTelemetry, event, w.conductors, amWholeSliceMS, TelemetryWait)
	if err != nil || step.Next != "end" {
		t.Fatalf("the step answered %+v, %v", step, err)
	}
	if status := w.run(queuedID).Status; status != cstore.RunStatusCompleted {
		t.Fatalf("the run is %s, want completed", status)
	}
	// The step that ended the run counts its end once, and writes no gauge of its own.
	progressed := 0
	for _, document := range amDocuments(t, lines()) {
		if value, ok := document.Number("WorkProgressed"); ok && value == 1 {
			progressed++
		}
		if _, ok := document.Get("WorkInFlight"); ok {
			t.Errorf("the step wrote a gauge: %s", asJSON(document))
		}
	}
	if progressed != 1 {
		t.Fatalf("%d documents count the end, want 1: %v", progressed, lines())
	}
	written = append(written, lines()...)

	// A pass a notification starts runs no project ticks and records no gauge: only the schedule's passes do.
	clear()
	if answer, err := w.pass(PassOptions{BudgetMS: MS(0), HandoffBy: MS(0), Notified: true}); err != nil || answer.Status != Dispatched {
		t.Fatalf("the notified pass answered %v, %v", answer, err)
	}
	for _, document := range amDocuments(t, lines()) {
		if _, ok := document.Get("WorkInFlight"); ok {
			t.Errorf("the notified pass wrote a gauge: %s", asJSON(document))
		}
	}
	written = append(written, lines()...)

	for _, document := range amDocuments(t, written) {
		amOnlyMetrics(t, document)
	}
	all := strings.Join(written, "\n")
	for _, text := range []string{textAt(project, "id"), queuedID, "Fix guide", "sk-test-secret", textAt(actor, "id")} {
		if strings.Contains(all, text) {
			t.Errorf("the metrics hold %q", text)
		}
	}
}
