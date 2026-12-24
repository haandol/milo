package runshandler

import (
	"errors"
	"os"
	"slices"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/api/apitest"
	profiledomain "github.com/haandol/milo/server/internal/api/features/profile/domain"
	"github.com/haandol/milo/server/internal/api/platform"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// supportRecorded is what the TypeScript run support rules answered (the recorded TypeScript behavior,
// testdata/typescript-run-support.json).
func supportRecorded(t *testing.T) *jsjson.Object {
	t.Helper()
	raw, err := os.ReadFile("testdata/typescript-run-support.json")
	if err != nil {
		t.Fatal(err)
	}
	value, err := jsjson.ParseBytes(raw)
	if err != nil {
		t.Fatal(err)
	}
	return value.(*jsjson.Object)
}

// edited is the recorded change run with the case's members set over it, as `{ ...change, ...edit }` makes it.
func edited(fixture *jsjson.Object, edit any) *jsjson.Object {
	run := at(fixture, "change").(*jsjson.Object).Clone()
	if object, ok := edit.(*jsjson.Object); ok {
		for _, key := range object.Keys() {
			value, _ := object.Get(key)
			run.Set(key, value)
		}
	}
	return run
}

func decodeRun(t *testing.T, run *jsjson.Object) *cstore.RunsClass {
	t.Helper()
	var value cstore.RunsClass
	if err := cstore.Decode("runs", jsjson.MustStringify(run), &value); err != nil {
		t.Fatal(err)
	}
	return &value
}

func decodeRequest(t *testing.T, request *jsjson.Object) *cstore.WorkRequest {
	t.Helper()
	var value cstore.WorkRequest
	if err := cstore.Decode("requests", jsjson.MustStringify(request), &value); err != nil {
		t.Fatal(err)
	}
	return &value
}

// The reasons people read and the statuses and timings the run services share are the TypeScript server's.
func TestRunSupportConstants(t *testing.T) {
	constants := at(supportRecorded(t), "constants").(*jsjson.Object)
	statuses := func(values []cstore.RunStatus) string {
		items := make([]any, len(values))
		for i, value := range values {
			items[i] = string(value)
		}
		return asJSON(items)
	}
	for name, got := range map[string]string{
		"ACTIVE_STATUSES":              statuses(ActiveStatuses),
		"ENDED_STATUSES":               statuses(domain.EndedStatuses),
		"MAX_TIMER_MS":                 asJSON(MaxTimerMS),
		"STEP_CHECK_MS":                asJSON(StepCheckMS),
		"INTERRUPTED_ROUND":            asJSON(InterruptedRound),
		"UNACCEPTED_ROUND":             asJSON(UnacceptedRound),
		"SCOPE_REVIEW":                 asJSON(ScopeReview),
		"ISOLATION_ROUND":              asJSON(IsolationRound),
		"MODEL_OUTPUT_REJECTED_REASON": asJSON(ModelOutputRejectedReason),
		"ISOLATION_REASON":             asJSON(IsolationReason),
		"ENDED_REASON":                 asJSON(EndedReason),
		"HELD_REASON":                  asJSON(HeldReason),
		"TEMPLATE_REASON_parse":        asJSON(TemplateReason(profiledomain.TemplateParse)),
		"TEMPLATE_REASON_render":       asJSON(TemplateReason(profiledomain.TemplateRender)),
	} {
		if want := asJSON(at(constants, name)); got != want {
			t.Errorf("%s = %s, want %s", name, got, want)
		}
	}
	if got := asJSON(domain.ProbeTextWithheld); got != asJSON(at(supportRecorded(t), "marker")) {
		t.Errorf("marker = %s", got)
	}
}

// What the runner receives of a run: tests/change-phases.test.ts (no probe or its text reaches a build through
// the run's records), tests/round-checkpoint.test.ts (a change round's changes are its checkpoint's, none
// before one), tests/factory-definition-adoption.test.ts (the rendered instructions replace the template).
func TestRunnerRun(t *testing.T) {
	for _, item := range at(supportRecorded(t), "runnerRuns").([]any) {
		t.Run(text(item, "name"), func(t *testing.T) {
			run := at(item, "run").(*jsjson.Object)
			before := asJSON(run)
			got := asJSON(RunnerRun(run, text(item, "instructions")))
			if want := asJSON(at(item, "result")); got != want {
				t.Fatalf("got\n%s\nwant\n%s", got, want)
			}
			if asJSON(run) != before {
				t.Fatal("the run's record changed")
			}
			for _, key := range []string{`"evaluationProbes"`, `"evaluationUiTests"`, `"uiTestReport"`, `"retry"`, `"rateLimits"`} {
				if strings.Contains(got, key) {
					t.Fatalf("%s reached the runner", key)
				}
			}
		})
	}
}

// No round's run learns the fixed UI tests or a UI test report: a recorded run that holds both reaches the
// runner as it does without them.
func TestRunnerRunLeavesOutTheUITests(t *testing.T) {
	t.Parallel()
	for _, item := range at(supportRecorded(t), "runnerRuns").([]any) {
		t.Run(text(item, "name"), func(t *testing.T) {
			t.Parallel()
			run := at(item, "run").(*jsjson.Object)
			held := run.Clone().Set("evaluationUiTests", []any{jsjson.Obj("scenarioId", "s", "steps", []any{
				jsjson.Obj("action", "goto", "route", "/orders")})}).Set("uiTestReport", jsjson.Obj("reportId", "r", "round", 1.0))
			if got, want := asJSON(RunnerRun(held, text(item, "instructions"))), asJSON(RunnerRun(run, text(item, "instructions"))); got != want {
				t.Fatalf("got\n%s\nwant\n%s", got, want)
			}
		})
	}
}

// Only an evaluation's input carries the run's fixed probes and fixed UI tests, each when the run has any; a plan
// and a build never receive either.
func TestOnlyAnEvaluationReceivesTheFixedProbesAndUITests(t *testing.T) {
	t.Parallel()
	probes := []any{jsjson.Obj("scenarioId", "s", "files", []any{}, "command", []any{"node", "p.mjs"})}
	tests := []any{jsjson.Obj("scenarioId", "s", "steps", []any{jsjson.Obj("action", "goto", "route", "/orders")})}
	for _, c := range []struct {
		name, phase   string
		probes, tests any
		want          []string
	}{
		{"an evaluation", string(cstore.RunPhaseEvaluating), probes, tests, []string{"run", "evaluationProbes", "evaluationUiTests"}},
		{"an evaluation without UI tests", string(cstore.RunPhaseEvaluating), probes, []any{}, []string{"run", "evaluationProbes"}},
		{"an evaluation without fixed probes", string(cstore.RunPhaseEvaluating), []any{}, tests, []string{"run", "evaluationUiTests"}},
		{"a build", string(cstore.Building), probes, tests, []string{"run"}},
		{"a plan", string(cstore.RunPhasePlanning), probes, tests, []string{"run"}},
		{"another run", "", probes, tests, []string{"run"}},
	} {
		run := jsjson.Obj("id", "run-1", "evaluationProbes", c.probes, "evaluationUiTests", c.tests)
		input := evaluationInput(jsjson.Obj("run", jsjson.Obj("id", "run-1")), run, c.phase)
		if got := input.Keys(); !slices.Equal(got, c.want) {
			t.Errorf("%s: %v, want %v", c.name, got, c.want)
		}
		if slices.Contains(c.want, "evaluationUiTests") && asJSON(at(input, "evaluationUiTests")) != asJSON(tests) {
			t.Errorf("%s: %s", c.name, asJSON(at(input, "evaluationUiTests")))
		}
	}
}

// The predicates the run services judge work by, over runs with the members each reads.
func TestRunPredicates(t *testing.T) {
	fixture := supportRecorded(t)
	now, _ := fixture.Number("now")
	request := at(fixture, "request").(*jsjson.Object)
	requestIn := func(state string) *cstore.WorkRequest {
		return decodeRequest(t, request.Clone().Set("state", state))
	}
	for _, item := range at(fixture, "predicates").([]any) {
		t.Run(text(item, "name"), func(t *testing.T) {
			run := decodeRun(t, edited(fixture, at(item, "edit")))
			var attachable any
			if id := Attachable(run); id != "" {
				attachable = id
			}
			check := func(name string, got any) {
				t.Helper()
				if g, w := asJSON(got), asJSON(at(item, name)); g != w {
					t.Errorf("%s = %s, want %s", name, g, w)
				}
			}
			check("attachable", attachable)
			check("occupiesSlot", OccupiesSlot(run))
			check("requeued", Requeued(run))
			check("modifyingPullTask", ModifyingPullTask(run.Kind))
			check("knownUsage", KnownUsage(run))
			check("stopSince", StopSince(run, now))
			check("heldStop", jsjson.Obj(
				"none", HeldStop(run, nil, true),
				"ready", HeldStop(run, requestIn("ready"), true),
				"cancelled", HeldStop(run, requestIn("cancelled"), true),
				"inactive", HeldStop(run, requestIn("ready"), false),
			))
		})
	}
}

// A benchmark replay renders its work template over its case's request as the comparison read it.
func TestReplayedRequest(t *testing.T) {
	fixture := supportRecorded(t)
	database := apitest.NewDatabase(t)
	// The recorded benchmark holds only the members the replay reads, so it is written as recorded.
	seed(t, database.Recorded(), jsjson.Obj("benchmarks", []any{at(fixture, "benchmark")}), nil)
	c, err := platform.NewContext(platform.Dependencies{Store: database.Store(), Now: func() int64 { return now }})
	if err != nil {
		t.Fatal(err)
	}
	for _, item := range at(fixture, "replays").([]any) {
		t.Run(text(item, "name"), func(t *testing.T) {
			got, err := ReplayedRequest(t.Context(), c, edited(fixture, at(item, "edit")))
			var failure any
			if err != nil {
				var public *domain.Error
				if !errors.As(err, &public) {
					t.Fatal(err)
				}
				failure = string(public.Code)
			}
			if g, w := asJSON(failure), asJSON(at(item, "failure")); g != w {
				t.Fatalf("failure %s, want %s", g, w)
			}
			var result any
			if got != nil {
				result = got
			}
			if g, w := asJSON(result), asJSON(withoutTicketURL(at(item, "result"))); g != w {
				t.Fatalf("got %s, want %s", g, w)
			}
		})
	}
}

// withoutTicketURL is a recorded rendering without its ticket's url. The recorded benchmark's case request has
// a ticket url, a member the current record contract has no field for, and a stored record is read without the
// members its contract does not know, so the request the replay renders from it has none.
func withoutTicketURL(result any) any {
	rendered, ok := result.(*jsjson.Object)
	if !ok {
		return result
	}
	ticket, ok := rendered.Object("ticket")
	if !ok {
		return result
	}
	ticket = ticket.Clone()
	ticket.Delete("url")
	return rendered.Clone().Set("ticket", ticket)
}

func TestNewConductor(t *testing.T) {
	first, err := NewConductor(now)
	if err != nil {
		t.Fatal(err)
	}
	second, _ := NewConductor(now)
	if !slices.Equal(first.Keys(), []string{"id", "since", "confirmed", "step"}) {
		t.Fatalf("keys %v", first.Keys())
	}
	id, _ := first.String("id")
	other, _ := second.String("id")
	if len(id) != 36 || id == other {
		t.Fatalf("ids %q %q", id, other)
	}
	if got := asJSON(first.Clone().Set("id", "x")); got != `{"id":"x","since":1900000000000,"confirmed":false,"step":null}` {
		t.Fatal(got)
	}
}

func TestCollectingKeepsEachRoundWithItsRun(t *testing.T) {
	var into []CollectedRound
	collect := Collecting(&into)
	runID := "run-1"
	collect(runtimeplatform.ModelCallRound{WorkID: "w1"}, &runID)
	collect(runtimeplatform.ModelCallRound{WorkID: "w2"}, nil)
	if len(into) != 2 || *into[0].RunID != "run-1" || into[0].Round.WorkID != "w1" || into[1].RunID != nil || into[1].Round.WorkID != "w2" {
		t.Fatalf("%+v", into)
	}
}

// A request split into subtasks does no code work of its own: the refusal fails as a domain error, and work the
// rules admit passes.
func TestRefuseByDecomposition(t *testing.T) {
	w := newWorld(t, nil)
	raw, err := w.store.Require(t.Context(), "requests", w.request)
	if err != nil {
		t.Fatal(err)
	}
	stored, _ := record(raw)
	if err := RefuseByDecomposition(t.Context(), w.ctx, decodeRequest(t, stored), "change", false); err != nil {
		t.Fatalf("admitted work refused: %v", err)
	}
	split := decodeRequest(t, stored.Clone().Set("state", "split"))
	err = RefuseByDecomposition(t.Context(), w.ctx, split, "change", false)
	var public *domain.Error
	if !errors.As(err, &public) || public.Code != domain.NotReady {
		t.Fatalf("got %v, want not_ready", err)
	}
}

func TestInfrastructureRetryAndStopAreErrors(t *testing.T) {
	var retry error = &InfrastructureRetry{Code: "not_ready", ActiveMS: 5, Rounds: 1}
	var stop error = &Stop{Since: now}
	var asRetry *InfrastructureRetry
	var asStop *Stop
	if retry.Error() != "infrastructure_retry" || !errors.As(retry, &asRetry) || asRetry.Rounds != 1 {
		t.Fatal(retry)
	}
	if !errors.As(stop, &asStop) || asStop.Since != now {
		t.Fatal(stop)
	}
}
