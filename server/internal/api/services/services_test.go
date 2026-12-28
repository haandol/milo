package services

import (
	"context"
	"encoding/json"
	"errors"
	"reflect"
	"slices"
	"testing"

	deliveryhandler "github.com/haandol/milo/server/internal/api/features/delivery/handler"
	observabilitydomain "github.com/haandol/milo/server/internal/api/features/observability/domain"
	"github.com/haandol/milo/server/internal/api/features/review/handler/automation"
	runshandler "github.com/haandol/milo/server/internal/api/features/runs/handler"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	"github.com/haandol/milo/server/internal/connectors/events"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// Every hook a feature leaves to the composition is connected: none is left doing nothing.
func TestEveryHookIsConnected(t *testing.T) {
	w := newWorld(t, recorded(t).Steps["publish"])
	s := w.services
	for _, service := range []any{s.Runs, s.Delivery, s.Intake, s.Benchmarks, s.Automation, s.FactoryDefinitions} {
		value := reflect.ValueOf(service).Elem()
		for i := range value.NumField() {
			field, kind := value.Type().Field(i), value.Field(i).Kind()
			if field.IsExported() && (kind == reflect.Func || kind == reflect.Interface || kind == reflect.Pointer) && value.Field(i).IsNil() {
				t.Errorf("%s.%s is not connected", value.Type().Name(), field.Name)
			}
		}
	}
	// The run scheduler executes pull request tasks through review automation's executor.
	if s.Runs.PullTasks != runshandler.PullTaskExecutor(s.Automation.PullTasks) {
		t.Error("the runs' pull request tasks are not review automation's")
	}
	if s.Loop == nil || s.TrackerReads == nil || s.Dashboard == nil || s.FactoryDrafts == nil || s.Requests == nil {
		t.Error("a service is missing")
	}
}

// runs.onChange → delivery.publishRun: a change run whose work ended with changes is published as its pull
// request, as the TypeScript composition published it, with the provider's one write.
func TestAChangeRunIsPublishedWhenItsWorkEnds(t *testing.T) {
	f := recorded(t)
	step := f.Steps["publish"]
	w := newWorld(t, step)
	if err := w.services.Runs.OnChange(t.Context(), w.run(t, f.IDs["change"])); err != nil {
		t.Fatal(err)
	}
	if got := w.source.operations(); !slices.Equal(got, []string{"publish"}) {
		t.Fatalf("source calls %v, want the one publication", got)
	}
	pulls := w.list(t, "pulls")
	if len(pulls) != 1 || len(step.After["pulls"]) != 1 {
		t.Fatalf("%d pull requests, want 1", len(pulls))
	}
	want := object(t, step.After["pulls"][0])
	sameMembers(t, "pull", pulls[0], want, "projectId", "runId", "requestId", "publishedHeadSha", "mergeState")
	sameRemote(t, pulls[0], want)
	run := w.record(t, "runs", f.IDs["change"])
	sameMembers(t, "run", run, step.after(t, "runs", f.IDs["change"]), "status", "stage")
	if text(run, "resultId") != text(pulls[0], "id") {
		t.Errorf("the run's result %s is not its pull request %s", text(run, "resultId"), text(pulls[0], "id"))
	}
}

// runs.onChange → improvements.presented: an improvement request is presented by the factory loop, never
// published as a change run's pull request.
func TestAnImprovementRunIsPresentedNotPublished(t *testing.T) {
	f := recorded(t)
	w := newWorld(t, f.Steps["publish"])
	run := w.run(t, f.IDs["change"])
	run.Improvement = &cstore.RunImprovement{}
	if err := w.services.Runs.OnChange(t.Context(), run); err != nil {
		t.Fatal(err)
	}
	if got := w.source.operations(); len(got) != 0 || len(w.list(t, "pulls")) != 0 {
		t.Fatalf("source calls %v and %d pull requests, want none", got, len(w.list(t, "pulls")))
	}
}

// runs.onChange reads the performer's current account: a run of a disabled user publishes nothing.
func TestAChangeRunOfADisabledPerformerPublishesNothing(t *testing.T) {
	f := recorded(t)
	w := newWorld(t, f.Steps["publish"])
	run := w.run(t, f.IDs["change"])
	err := w.store.Atomic(t.Context(), func(ctx context.Context) error {
		user := w.record(t, "users", run.ActorID).Set("enabled", false)
		revision, _ := user.Number("revision")
		_, err := w.store.Put(ctx, "users", jsjson.MustStringify(user), int64(revision))
		return err
	})
	if err != nil {
		t.Fatal(err)
	}
	if err := w.services.Runs.OnChange(t.Context(), run); code(err) != domain.Unauthenticated {
		t.Fatalf("failure %v, want unauthenticated", err)
	}
	if got := w.source.operations(); len(got) != 0 {
		t.Fatalf("source calls %v, want none", got)
	}
}

// tests/automation.test.ts (merges a low PR ... becomes one evaluation case) and tests/delivery-contract.test.ts
// (records a person's merge of it that a read from a management screen finds, once, with who made it): delivery's read
// of a merged pull request follows the merge through the composition — the factory telemetry counts it, review
// automation records who merged it, and its executed scenario is kept as an evaluation case.
func TestAMergeReachesTelemetryTheMergeRecordAndEvaluationCases(t *testing.T) {
	f := recorded(t)
	step := f.Steps["merge"]
	w := newWorld(t, step)
	actor := w.user(t, f.IDs["actor"])
	if _, err := w.services.Delivery.Refresh(t.Context(), actor, f.IDs["project"], f.IDs["pull"]); err != nil {
		t.Fatal(err)
	}
	sameMembers(t, "pull", w.record(t, "pulls", f.IDs["pull"]), step.after(t, "pulls", f.IDs["pull"]),
		"mergeState", "mergeReasons", "mergedBy")
	sameRemote(t, w.record(t, "pulls", f.IDs["pull"]), step.after(t, "pulls", f.IDs["pull"]))
	if by := text(w.record(t, "pulls", f.IDs["pull"]), "mergedBy", "by"); by != "person" {
		t.Errorf("merged by %q, want the person's merge recorded", by)
	}
	cases := w.list(t, "evaluationCases")
	if len(cases) != 1 || len(step.After["evaluationCases"]) != 1 {
		t.Fatalf("%d evaluation cases, want 1", len(cases))
	}
	sameMembers(t, "evaluation case", cases[0], object(t, step.After["evaluationCases"][0]),
		"id", "projectId", "status", "requestId", "runId", "pullId", "sourceSha", "scenario", "probe", "receipt")
	merged := w.telemetry.points("milo.pulls.merged")
	var want []map[string]string
	for _, batch := range step.Telemetry {
		for _, point := range batch.Points {
			if point.Name == "milo.pulls.merged" {
				want = append(want, point.Attributes)
			}
		}
	}
	if len(merged) != 1 || len(want) != 1 || !reflect.DeepEqual(merged[0].Attributes, want[0]) || merged[0].Value != 1 {
		t.Fatalf("merged points %v, want one with %v", merged, want)
	}
}

// The merge is counted once, when it is first recorded; reading the merged pull request again keeps no second
// evaluation case and counts nothing.
func TestAMergeReadAgainIsNotCountedAgain(t *testing.T) {
	f := recorded(t)
	step := f.Steps["again"]
	w := newWorld(t, step)
	before := w.record(t, "pulls", f.IDs["pull"])
	actor := w.user(t, f.IDs["actor"])
	if _, err := w.services.Delivery.Refresh(t.Context(), actor, f.IDs["project"], f.IDs["pull"]); err != nil {
		t.Fatal(err)
	}
	if merged := w.telemetry.points("milo.pulls.merged"); len(merged) != 0 {
		t.Fatalf("merged points %v, want none", merged)
	}
	if cases := w.list(t, "evaluationCases"); len(cases) != 1 {
		t.Fatalf("%d evaluation cases, want the one kept", len(cases))
	}
	sameMembers(t, "pull", w.record(t, "pulls", f.IDs["pull"]), before, "mergeState", "mergedBy")
}

// intake.onRemoved → ticketReconciliation.removed: a removal the tracker reports, the newest word on the
// ticket, holds the work of its request at once, as a re-read that no longer returns the ticket would.
func TestATicketRemovalHoldsItsWork(t *testing.T) {
	f := recorded(t)
	step := f.Steps["removal"]
	w := newWorld(t, step)
	var event events.IncomingEvent
	if err := json.Unmarshal(f.Removed, &event.IncomingEvent); err != nil {
		t.Fatal(err)
	}
	if _, err := w.services.Intake.Receive(t.Context(), f.IDs["connection"], event); err != nil {
		t.Fatal(err)
	}
	got, want := w.record(t, "requests", f.IDs["ticket"]), step.after(t, "requests", f.IDs["ticket"])
	if reason := text(want, "hold", "reason"); reason == "" || text(got, "hold", "reason") != reason {
		t.Fatalf("hold %s, want %s", asJSON(at(got, "hold")), asJSON(at(want, "hold")))
	}
	sameMembers(t, "request", got, want, "state")
	if len(w.list(t, "eventReceipts")) != len(step.After["eventReceipts"]) {
		t.Errorf("%d receipts, want %d", len(w.list(t, "eventReceipts")), len(step.After["eventReceipts"]))
	}
	for _, id := range []string{f.IDs["queued"]} {
		sameMembers(t, "run", w.record(t, "runs", id), step.after(t, "runs", id), "status", "cancelRequested")
	}
}

// runs.beforeRetry → ticketReconciliation.beforeStart: a due retry reads its ticket first and is claimed again
// only when the read succeeded.
func TestARetryReadsItsTicketFirst(t *testing.T) {
	f := recorded(t)
	for _, failing := range []bool{true, false} {
		w := newWorld(t, f.Steps["removal"])
		// The ticket as a tracker that reports its metadata shows it.
		w.edit(t, "requests", f.IDs["ticket"], func(request *jsjson.Object) {
			request.Set("ticket", jsjson.Obj("identifier", "#42", "state", "open", "labels", []any{}, "priority", nil,
				"createdAt", nil, "observedAt", float64(f.Steps["removal"].Now)))
		})
		if failing {
			w.tracker.fetch = func() ([]events.IncomingEvent, error) { return nil, domain.NewError(domain.ProviderUnavailable) }
		}
		read, err := w.services.Runs.BeforeRetry(t.Context(), w.run(t, f.IDs["queued"]))
		if err != nil {
			t.Fatal(err)
		}
		if read == failing || !reflect.DeepEqual(w.tracker.reads(), [][]string{{"42"}}) {
			t.Fatalf("failing %v: read %v after tracker reads %v", failing, read, w.tracker.reads())
		}
	}
}

// runs.onEnded → factoryTelemetry.runEnded: cancelling queued work ends it without an execution, counted once
// in the factory telemetry as the TypeScript composition counted it.
func TestACancelledRunIsCounted(t *testing.T) {
	f := recorded(t)
	step := f.Steps["cancel"]
	w := newWorld(t, step)
	run := w.run(t, f.IDs["queued"])
	if _, err := w.services.Runs.Cancel(t.Context(), w.user(t, f.IDs["actor"]), f.IDs["project"], run.ID, run.Revision); err != nil {
		t.Fatal(err)
	}
	finished := w.telemetry.points("milo.runs.finished")
	if len(step.Telemetry) != 1 || len(step.Telemetry[0].Points) != 1 {
		t.Fatalf("recorded telemetry %v", step.Telemetry)
	}
	want := step.Telemetry[0].Points[0]
	if len(finished) != 1 || !reflect.DeepEqual(finished[0].Attributes, want.Attributes) || finished[0].Value != want.Value {
		t.Fatalf("finished points %v, want %v", finished, want)
	}
}

// delivery.onEnded → factoryTelemetry.runEnded: a run that waited for its publication ends with the write
// recording it; it is counted once and no execution span is sent for it. The end sends the run's root span,
// which the recorded TypeScript composition did not have (platform/observability ADR, 2026-12-08: one root span
// per run), so the root is the one span expected here.
func TestARunEndedByItsPublicationIsCounted(t *testing.T) {
	f := recorded(t)
	w := newWorld(t, f.Steps["merge"])
	record := w.record(t, "runs", f.IDs["change"])
	run := decoded[cstore.RunsClass](t, "runs", record)
	w.services.Delivery.OnEnded(&deliveryhandler.Run{Value: run, Object: record})
	finished := w.telemetry.points("milo.runs.finished")
	want := map[string]string{"milo.project.id": run.ProjectID, "milo.run.kind": "change", "milo.outcome": "completed"}
	root := observabilitydomain.RunRootSpanID(run.ID)
	if spans := w.telemetry.spans(); len(finished) != 1 || !reflect.DeepEqual(finished[0].Attributes, want) ||
		len(spans) != 1 || spans[0].Name != "milo.run" || spans[0].SpanID != root || spans[0].ParentSpanID != "" {
		t.Fatalf("finished %v and spans %v, want one count of %v and the run's root only", finished, spans, want)
	}
	// runs.onEnded sends the span of an execution segment that ended, under the run's root.
	started := float64(f.Steps["merge"].Now - 1000)
	w.services.Runs.OnEnded(run, &started, 0, true, false)
	if spans := w.telemetry.spans(); len(spans) != 2 || spans[1].Name != "milo.run.change" ||
		spans[1].TraceID != observabilitydomain.RunTraceID(run.ID) || spans[1].ParentSpanID != root {
		t.Fatalf("spans %v, want the run's segment under its root", spans)
	}
}

// runs.onRound and review automation's onValidationRound → the factory telemetry's agent traces: a round's model
// calls are traced in the run's trace, and a rubric validation's in the validation's.
func TestModelCallRoundsReachTheAgentTraces(t *testing.T) {
	f := recorded(t)
	w := newWorld(t, f.Steps["merge"])
	run := w.run(t, f.IDs["change"])
	round := runtimeplatform.ModelCallRound{WorkID: "work-1", Calls: []rt.ModelCall{{Model: "fixture-only", DurationMS: 5,
		StartedAt: f.Steps["merge"].Now - 10, Input: []rt.ModelMessage{}, Output: []rt.ModelMessage{}}}}
	if err := w.services.Runs.OnRound(t.Context(), run, round); err != nil {
		t.Fatal(err)
	}
	spans := w.telemetry.agentSpans()
	if len(spans) == 0 || spans[0].TraceID != observabilitydomain.RunTraceID(run.ID) {
		t.Fatalf("agent spans %v, want the run's trace", spans)
	}
	policy := automation.PolicyRef{ID: "policy-1", ProjectID: f.IDs["project"], Revision: 2}
	if err := w.services.Automation.OnValidationRound(t.Context(), policy, []string{"example-1"}, round); err != nil {
		t.Fatal(err)
	}
	traced := w.telemetry.agentSpans()[len(spans):]
	if trace := observabilitydomain.ValidationTraceID("policy-1", 2, []string{"example-1"}); len(traced) == 0 || traced[0].TraceID != trace {
		t.Fatalf("agent spans %v, want the validation's trace %s", traced, trace)
	}
}

// runs.onImprovementEvaluation → improvements.evaluate: only an improvement request evaluating its build is
// evaluated; a change run is refused by the factory loop's rule and changes nothing.
func TestImprovementEvaluationIsTheFactoryLoops(t *testing.T) {
	f := recorded(t)
	w := newWorld(t, f.Steps["merge"])
	before := w.record(t, "runs", f.IDs["change"])
	if err := w.services.Runs.OnImprovementEvaluation(t.Context(), f.IDs["change"]); code(err) != domain.InvalidInput {
		t.Fatalf("failure %v, want invalid_input", err)
	}
	if got := w.record(t, "runs", f.IDs["change"]); asJSON(got) != asJSON(before) {
		t.Fatal("the run changed")
	}
	var missing *domain.Error
	if err := w.services.Runs.OnImprovementEvaluation(t.Context(), "missing"); !errors.As(err, &missing) || missing.Code != domain.NotFound {
		t.Fatalf("failure %v, want not_found", err)
	}
}
