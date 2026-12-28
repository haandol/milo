package runshandler

import (
	"encoding/json"
	"slices"
	"strings"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// redraftCase is the recorded acceptance of a decision run whose test name holds test, whose candidate the request
// already has a decision for.
func redraftCase(t *testing.T, test string) *jsjson.Object {
	t.Helper()
	for _, value := range items(at(candidateCalls(), "cases")) {
		if item := value.(*jsjson.Object); strings.Contains(text(item, "test"), test) && len(recordedState(at(item, "before"))["decisions"]) == 1 {
			return item
		}
	}
	t.Fatalf("no recorded acceptance of %q", test)
	return nil
}

// returnedScene is the records of the recorded acceptance with its decision returned with an opinion and its run a
// redraft of that return, further changed by edit (nil for none), and the decision's id.
func returnedScene(t *testing.T, item *jsjson.Object, edit func(kind string, record *jsjson.Object)) (*candidateReplay, string) {
	t.Helper()
	value, _ := jsjson.Parse(recordedState(at(item, "before"))["decisions"][0])
	id := text(value, "id")
	return newCandidateReplay(t, item, func(kind string, record *jsjson.Object) {
		revision, _ := value.(*jsjson.Object).Number("revision")
		switch {
		case kind == "decisions":
			record.Set("status", "changes_requested").Set("approvedBy", nil).Set("opinion", jsjson.Obj("action", "request_changes",
				"body", "Name the roles.", "actorId", "admin", "at", 1.0, "revision", revision-1))
		case kind == "requests":
			record.Set("state", "needs_decision")
		case kind == "runs" && text(record, "id") == text(item, "args", "id"):
			record.Set("redraft", jsjson.Obj("decisionId", id, "revision", revision))
		}
		if edit != nil {
			edit(kind, record)
		}
	}), id
}

func recordOf[T any](t *testing.T, r *candidateReplay, kind, id string) T {
	t.Helper()
	var record T
	if err := json.Unmarshal([]byte(r.records(t)[kind][id]), &record); err != nil {
		t.Fatal(err)
	}
	return record
}

// withCandidate is the recorded call with its candidate changed.
func withCandidate(item *jsjson.Object, change func(candidate *jsjson.Object)) *jsjson.Object {
	args := at(item, "args").(*jsjson.Object)
	value, _ := jsjson.ParseBytes(jsjson.MustStringify(at(args, "candidate")))
	candidate := value.(*jsjson.Object)
	change(candidate)
	return item.Clone().Set("args", args.Clone().Set("candidate", candidate))
}

// A redraft is a new revision of the returned candidate that waits for confirmation with the opinion it took up,
// also when its text stayed the same: the opinion approves nothing and the request starts no code.
func TestARedraftIsProposedWithTheOpinionItTookUp(t *testing.T) {
	t.Parallel()
	item := redraftCase(t, "preserves the reviewed revision when candidate scope identifiers are merely reordered")
	r, id := returnedScene(t, item, nil)
	before := recordOf[cstore.Decision](t, r, "decisions", id)
	if err := r.call(t, item); err != nil {
		t.Fatal(err)
	}
	after := recordOf[cstore.Decision](t, r, "decisions", id)
	if after.Status != cstore.DecisionStatusProposed || after.Revision != before.Revision+1 || after.ApprovedBy != nil {
		t.Fatalf("status %s, revision %v (was %v), approved by %v", after.Status, after.Revision, before.Revision, after.ApprovedBy)
	}
	if after.Opinion == nil || *after.Opinion != *before.Opinion {
		t.Fatalf("opinion %+v", after.Opinion)
	}
	request := recordOf[cstore.WorkRequest](t, r, "requests", after.RequestID)
	if request.State != cstore.NeedsDecision || !slices.Equal(request.DecisionIDS, []string{id}) {
		t.Fatalf("request %s with %v", request.State, request.DecisionIDS)
	}
}

// An opinion may move the candidate to another owning document: it stays the same decision of the request.
func TestARedraftMayChangeTheOwnerOfTheReturnedCandidate(t *testing.T) {
	t.Parallel()
	item := redraftCase(t, "preserves the reviewed revision when candidate scope identifiers are merely reordered")
	r, id := returnedScene(t, item, nil)
	const path = "docs/adr/orders/0009-lookup.md"
	err := r.call(t, withCandidate(item, func(candidate *jsjson.Object) {
		owner := at(candidate, "scope", "owner").(*jsjson.Object)
		owner.Set("path", path).Set("mode", "new").Set("rationale", "The reviewer asked for a document of its own.")
	}))
	if err != nil {
		t.Fatal(err)
	}
	if after := recordOf[cstore.Decision](t, r, "decisions", id); after.Scope == nil || after.Scope.Owner.Path != path {
		t.Fatalf("scope %+v", after.Scope)
	}
	if decisions := r.records(t)["decisions"]; len(decisions) != 1 {
		t.Fatalf("%d decisions, want the returned one alone", len(decisions))
	}
}

// The new candidate states every required scenario in full whatever its text left out.
func TestARedraftKeepsTheRequiredScenarios(t *testing.T) {
	t.Parallel()
	item := redraftCase(t, "preserves the reviewed revision when candidate scope identifiers are merely reordered")
	r, id := returnedScene(t, item, nil)
	before := recordOf[cstore.Decision](t, r, "decisions", id)
	err := r.call(t, withCandidate(item, func(candidate *jsjson.Object) {
		candidate.Set("body", "# Decision\n\nThe reviewer asked to drop a scenario; the request has to change for that.")
	}))
	if err != nil {
		t.Fatal(err)
	}
	after := recordOf[cstore.Decision](t, r, "decisions", id)
	if len(after.RequiredScenarios) != len(before.RequiredScenarios) || len(after.RequiredScenarios) == 0 {
		t.Fatalf("%d required scenarios, were %d", len(after.RequiredScenarios), len(before.RequiredScenarios))
	}
	for _, scenario := range before.RequiredScenarios {
		for _, part := range []string{scenario.ID, scenario.Criterion, scenario.Input, scenario.ExpectedOutcome} {
			if !strings.Contains(after.Body, part) {
				t.Errorf("the body lacks %q of the required scenario %s", part, scenario.ID)
			}
		}
	}
}

// A redraft that leaves out what the request fixed, or whose return is no longer the current one, is refused and
// changes nothing: the returned candidate and its opinion stay.
func TestARefusedRedraftKeepsTheReturnedCandidate(t *testing.T) {
	t.Parallel()
	const reordered = "preserves the reviewed revision when candidate scope identifiers are merely reordered"
	for _, test := range []struct {
		name, recorded string
		edit           func(kind string, record *jsjson.Object)
		candidate      func(candidate *jsjson.Object)
		code           domain.Code
	}{
		{"leaves out a rule", "rejects omitted ruleIds", nil, nil, domain.InvalidInput},
		{"leaves out a scenario", reordered, nil, func(candidate *jsjson.Object) {
			at(candidate, "scope").(*jsjson.Object).Set("scenarioIds", []any{})
		}, domain.InvalidInput},
		{"after an earlier return", reordered, func(kind string, record *jsjson.Object) {
			if redraft, _ := record.Object("redraft"); kind == "runs" && redraft != nil {
				revision, _ := redraft.Number("revision")
				redraft.Set("revision", revision-1)
			}
		}, nil, domain.Conflict},
		{"after an approval", reordered, func(kind string, record *jsjson.Object) {
			if kind == "decisions" {
				record.Set("status", "approved").Set("approvedBy", "admin")
			}
		}, nil, domain.Conflict},
	} {
		t.Run(test.name, func(t *testing.T) {
			t.Parallel()
			item := redraftCase(t, test.recorded)
			r, _ := returnedScene(t, item, test.edit)
			if test.candidate != nil {
				item = withCandidate(item, test.candidate)
			}
			before := r.records(t)
			if err := r.call(t, item); err == nil || failureCode(err) != string(test.code) {
				t.Fatalf("got %v, want %s", err, test.code)
			}
			assertRecords(t, r, before)
		})
	}
}
