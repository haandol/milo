package projectshandler

import (
	"context"
	"errors"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

func frozenJSON(frozen []cstore.FrozenDecision) string { return asJSON(FrozenRecords(frozen)) }

// testdata/typescript-approvals.json `approved`: the frozen revisions and digests of a decision and its
// approved prerequisite are the TypeScript ones byte for byte (the digests bind the stored records in their key
// order, and the dependent's approval and code work hold the TypeScript digests), ordered by id, once each.
func TestApprovedDecisionsAreTheTypeScriptFrozenRevisions(t *testing.T) {
	w := newWorld(t, nil)
	for name, call := range map[string]struct {
		ids      []string
		adoption bool
	}{
		"child":            {[]string{w.id("child")}, true},
		"parent":           {[]string{w.id("parent")}, true},
		"both":             {[]string{w.id("child"), w.id("parent"), w.id("child")}, true},
		"withoutAdoptions": {[]string{w.id("child")}, false},
	} {
		t.Run(name, func(t *testing.T) {
			frozen, err := w.approvals.ApprovedDecisions(t.Context(), w.project, call.ids, call.adoption)
			if err != nil {
				t.Fatal(err)
			}
			if got, want := frozenJSON(frozen), asJSON(at(w.fixture, "approved", name)); got != want {
				t.Fatalf("frozen\n got %s\nwant %s", got, want)
			}
		})
	}
}

// Each decision of the closure is checked against the project's current scope rules.
func TestApprovedDecisionsCheckEveryScope(t *testing.T) {
	w := newWorld(t, nil)
	if _, err := w.approvals.ApprovedDecisions(t.Context(), w.project, []string{w.id("child")}, true); err != nil {
		t.Fatal(err)
	}
	want := []string{w.project + " " + w.id("child"), w.project + " " + w.id("parent")}
	if asJSON(w.scope.asserted) != asJSON(want) {
		t.Fatalf("asserted %v", w.scope.asserted)
	}
}

// tests/decision-bundle.test.ts and tests/authority-races.test.ts: an approval is usable only while each
// decision of its closure is the project's, approved, with the prerequisites it was approved with, no
// prerequisite cycle, its scope standing and, when adoptions are required, no proposed evolution and its
// adoptions in effect.
func TestApprovedDecisionsRefuse(t *testing.T) {
	child, parent := ids(t, "child"), ids(t, "parent")
	for _, c := range []struct {
		name  string
		edit  func(string, *jsjson.Object)
		scope scopeRules
		want  domain.Code
	}{
		{"a prerequisite not approved", editRecord("decisions", parent, func(r *jsjson.Object) { r.Set("status", "proposed") }), scopeRules{}, domain.NotReady},
		{"a decision of another project", editRecord("decisions", parent, func(r *jsjson.Object) { r.Set("projectId", "other-project") }), scopeRules{}, domain.NotFound},
		{"a prerequisite at another revision", editRecord("decisions", child, func(r *jsjson.Object) {
			prerequisite := at(r, "approvedPrerequisites").([]any)[0].(*jsjson.Object)
			revision, _ := prerequisite.Number("revision")
			r.Set("approvedPrerequisites", []any{prerequisite.Clone().Set("revision", revision+1)})
		}), scopeRules{}, domain.NotReady},
		{"a prerequisite with another digest", editRecord("decisions", parent, func(r *jsjson.Object) { r.Set("body", "Changed behavior") }), scopeRules{}, domain.NotReady},
		{"a prerequisite added since", editRecord("decisions", child, func(r *jsjson.Object) { r.Set("approvedPrerequisites", []any{}) }), scopeRules{}, domain.NotReady},
		{"a cycle", editRecord("decisions", parent, func(r *jsjson.Object) { r.Set("prerequisites", []any{child}) }), scopeRules{}, domain.InvalidInput},
		{"a scope that no longer stands", nil, scopeRules{assert: domain.NewError(domain.Conflict)}, domain.Conflict},
		{"adoptions not in effect", nil, scopeRules{unadopted: true}, domain.NotReady},
	} {
		t.Run(c.name, func(t *testing.T) {
			w := newWorld(t, c.edit)
			*w.scope = c.scope
			_, err := w.approvals.ApprovedDecisions(t.Context(), w.project, []string{child}, true)
			if codeOf(err) != c.want {
				t.Fatalf("error %v, want %s", err, c.want)
			}
		})
	}
	w := newWorld(t, nil)
	w.scope.unadopted = true
	if _, err := w.approvals.ApprovedDecisions(t.Context(), w.project, []string{child}, false); err != nil {
		t.Fatalf("adoptions are not required: %v", err)
	}
	if _, err := w.approvals.ApprovedDecisions(t.Context(), w.project, []string{"missing"}, true); codeOf(err) != domain.NotFound {
		t.Fatalf("a missing decision: %v", err)
	}
	if _, err := w.approvals.ApprovedDecisions(t.Context(), "other-project", []string{child}, true); codeOf(err) != domain.NotFound {
		t.Fatalf("another project: %v", err)
	}
}

// A decision a proposed evolution targets is not ready while adoptions are required.
func TestApprovedDecisionsWaitForAProposedEvolution(t *testing.T) {
	for _, status := range []string{"proposed", "adopted"} {
		t.Run(status, func(t *testing.T) {
			w := newWorld(t, nil)
			evolution := jsjson.Obj("id", "evolution-1", "projectId", w.project, "revision", 1.0, "createdAt", 1, "updatedAt", 1,
				"activation", nil, "adoptedAt", nil, "adoptedBy", nil, "analysisPreview", nil, "approvals", []any{},
				"before", jsjson.Obj("baselineId", nil, "digest", "d", "ontologyId", nil, "profileId", "profile", "sourceSha", "s"),
				"evidenceDigest", "e", "humanRework", []any{}, "preparationDigest", "p", "proposalIds", []any{},
				"reflections", []any{}, "requestBasis", nil, "requestId", nil, "reviewId", "review", "reviewRevision", 1,
				"scenarios", []any{}, "status", status,
				"targets", []any{jsjson.Obj("kind", "decision", "id", w.id("parent"), "revision", 2, "digest", "d")})
			seed(t, w.store, jsjson.Obj("evolutions", []any{evolution}), nil)
			_, err := w.approvals.ApprovedDecisions(t.Context(), w.project, []string{w.id("child")}, true)
			if want := map[string]domain.Code{"proposed": domain.NotReady, "adopted": ""}[status]; codeOf(err) != want || (want == "" && err != nil) {
				t.Fatalf("with adoptions: %v", err)
			}
			if _, err := w.approvals.ApprovedDecisions(t.Context(), w.project, []string{w.id("child")}, false); err != nil {
				t.Fatalf("without adoptions: %v", err)
			}
		})
	}
}

// tests/decision-bundle.test.ts: the dependent request's decisions carry its work; a public failure of any
// check, or a work scope the decisions no longer cover, answers false, and any other failure is returned.
func TestRequestDecisionsReady(t *testing.T) {
	w := newWorld(t, nil)
	request := typed[cstore.WorkRequest](t, "requests", w.raw(t, "requests", w.id("childRequest")))
	stored := w.object(t, "requests", w.id("childRequest"))
	ready, err := w.approvals.RequestDecisionsReady(t.Context(), request, stored)
	if want, _ := at(w.fixture, "ready").(bool); err != nil || ready != want {
		t.Fatalf("ready %v %v, want %v", ready, err, want)
	}
	for name, scope := range map[string]scopeRules{
		"uncovered":        {incomplete: true},
		"public failure":   {assert: domain.NewError(domain.Conflict)},
		"not adopted yet":  {unadopted: true},
		"unreadable scope": {coverErr: domain.NewError(domain.NotReady)},
	} {
		*w.scope = scope
		if ready, err := w.approvals.RequestDecisionsReady(t.Context(), request, stored); err != nil || ready {
			t.Fatalf("%s: %v %v", name, ready, err)
		}
	}
	broken := errors.New("store down")
	*w.scope = scopeRules{adoptErr: broken}
	if _, err := w.approvals.RequestDecisionsReady(t.Context(), request, stored); !errors.Is(err, broken) {
		t.Fatalf("another failure: %v", err)
	}
	*w.scope = scopeRules{}
	none := *request
	none.DecisionIDS = nil
	if ready, err := w.approvals.RequestDecisionsReady(t.Context(), &none, stored); err != nil || ready {
		t.Fatalf("no decisions: %v %v", ready, err)
	}
}

// tests/authority-races.test.ts (does not publish an old candidate after its decision is changed and
// reapproved): code work runs only on the revisions it froze.
func TestAssertFrozenDecisions(t *testing.T) {
	w := newWorld(t, nil)
	run := typed[cstore.RunsClass](t, "runs", w.raw(t, "runs", w.id("change")))
	if err := w.approvals.AssertFrozenDecisions(t.Context(), run); err != nil {
		t.Fatal(err)
	}
	moved := *run
	moved.DecisionRevisions = append([]cstore.FrozenDecision(nil), run.DecisionRevisions...)
	moved.DecisionRevisions[0].Revision++
	if err := w.approvals.AssertFrozenDecisions(t.Context(), &moved); codeOf(err) != domain.Conflict {
		t.Fatalf("another revision: %v", err)
	}
	moved.DecisionRevisions = run.DecisionRevisions[:1]
	if err := w.approvals.AssertFrozenDecisions(t.Context(), &moved); codeOf(err) != domain.Conflict {
		t.Fatalf("a missing prerequisite: %v", err)
	}
	w.scope.unadopted = true
	if err := w.approvals.AssertFrozenDecisions(t.Context(), run); codeOf(err) != domain.NotReady {
		t.Fatalf("adoptions not in effect: %v", err)
	}
}

// tests/authority-races.test.ts (rejects circular prerequisites before changing the stored decision).
func TestAssertAcyclicDecision(t *testing.T) {
	w := newWorld(t, nil)
	child, parent := w.id("child"), w.id("parent")
	if err := w.approvals.AssertAcyclicDecision(t.Context(), w.project, child, []string{parent}); err != nil {
		t.Fatal(err)
	}
	if err := w.approvals.AssertAcyclicDecision(t.Context(), w.project, parent, []string{child}); codeOf(err) != domain.InvalidInput {
		t.Fatalf("a cycle: %v", err)
	}
	if err := w.approvals.AssertAcyclicDecision(t.Context(), w.project, parent, []string{parent}); codeOf(err) != domain.InvalidInput {
		t.Fatalf("itself: %v", err)
	}
	if err := w.approvals.AssertAcyclicDecision(t.Context(), w.project, parent, []string{"missing"}); codeOf(err) != domain.NotFound {
		t.Fatalf("missing: %v", err)
	}
	if err := w.approvals.AssertAcyclicDecision(t.Context(), "other-project", "new", []string{child}); codeOf(err) != domain.NotFound {
		t.Fatalf("another project's: %v", err)
	}
}

func listed(t *testing.T, w *world, kind string) map[string]string {
	t.Helper()
	project := w.project
	raws, err := w.store.List(t.Context(), store.Kind(kind), &project)
	if err != nil {
		t.Fatal(err)
	}
	records := map[string]string{}
	for _, raw := range raws {
		object, _ := record(raw)
		records[text(object, "id")] = asJSON(object)
	}
	return records
}

// tests/authority-races.test.ts (invalidates a dependent approval when its approved prerequisite changes):
// the decisions, requests and runs after a prerequisite changed are byte for byte what the TypeScript server
// wrote (testdata/typescript-approvals.json `invalidated`): the dependent decision is proposed again without
// approver or approved prerequisites, both requests wait for a decision and the dependent's code work is asked
// to stop.
func TestInvalidateDependentsIsTheTypeScriptWrite(t *testing.T) {
	w := newWorld(t, nil)
	if err := w.store.Atomic(t.Context(), func(ctx context.Context) error {
		return w.approvals.InvalidateDependents(ctx, w.project, w.id("parent"), "")
	}); err != nil {
		t.Fatal(err)
	}
	for _, kind := range []string{"decisions", "requests", "runs"} {
		got := listed(t, w, kind)
		want := at(w.fixture, "invalidated", kind).([]any)
		if len(got) != len(want) {
			t.Fatalf("%s: %d records, want %d", kind, len(got), len(want))
		}
		for _, item := range want {
			if record := asJSON(item); got[text(item, "id")] != record {
				t.Errorf("%s %s\n got %.400s\nwant %.400s", kind, text(item, "id"), got[text(item, "id")], record)
			}
		}
	}
}

// The run that produced the change keeps going, a cancelled request stays cancelled, and a run already asked
// to stop keeps the first request's time.
func TestInvalidateDependentsSparesTheProducingRunAndCancelledRequests(t *testing.T) {
	w := newWorld(t, editRecord("requests", ids(t, "childRequest"), func(r *jsjson.Object) { r.Set("state", "cancelled") }))
	before := listed(t, w, "runs")[w.id("change")]
	if err := w.store.Atomic(t.Context(), func(ctx context.Context) error {
		return w.approvals.InvalidateDependents(ctx, w.project, w.id("parent"), w.id("change"))
	}); err != nil {
		t.Fatal(err)
	}
	if after := listed(t, w, "runs")[w.id("change")]; after != before {
		t.Fatalf("producing run changed: %s", after)
	}
	if state := text(w.object(t, "requests", w.id("childRequest")), "state"); state != "cancelled" {
		t.Fatalf("cancelled request is %s", state)
	}
	stopped := newWorld(t, editRecord("runs", ids(t, "change"), func(r *jsjson.Object) {
		r.Set("cancelRequested", true).Set("cancelRequestedAt", 5)
	}))
	if err := stopped.store.Atomic(t.Context(), func(ctx context.Context) error {
		return stopped.approvals.InvalidateDependents(ctx, stopped.project, stopped.id("child"), "")
	}); err != nil {
		t.Fatal(err)
	}
	run := typed[cstore.RunsClass](t, "runs", stopped.raw(t, "runs", stopped.id("change")))
	if at, _ := run.CancelRequestedAt.Get(); at != 5 || run.StoppedByHold == nil || *run.StoppedByHold || *run.Reason != stoppedReason {
		t.Fatalf("run %+v", run)
	}
	// Changing the dependent changes only itself: its prerequisite keeps its approval.
	if status := text(stopped.object(t, "decisions", stopped.id("parent")), "status"); status != "approved" {
		t.Fatalf("prerequisite is %s", status)
	}
}
