package runshandler

import (
	"context"
	"encoding/json"
	"testing"

	"github.com/haandol/milo/server/internal/api/features/projects/handler/replaytest"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// redraftWorld is a running redraft: the recorded execution of a decision run whose request already has a
// decision, with that decision returned with an opinion, further changed by edit, and the run its redraft.
func redraftWorld(t *testing.T, edit func(decision *jsjson.Object)) *raceWorld {
	t.Helper()
	f := replaytest.Load(t, "testdata/typescript-runs.json.gz")
	for _, c := range f.Cases {
		var args runsArgs
		if c.Call != "execute" || c.Failure != nil || json.Unmarshal(c.Args, &args) != nil || outsideRunsContract(t, f, c.Before) != "" {
			continue
		}
		before := replaytest.StateRecords(t, f, c.Before)
		var run cstore.RunsClass
		if json.Unmarshal([]byte(before["runs"][args.RunID]), &run) != nil || run.Kind != cstore.RunKindDecision ||
			run.Status != cstore.RunStatusRunning || len(before["decisions"]) != 1 || len(run.DecisionIDS) != 1 {
			continue
		}
		w := startRaceWorld(t, f, c, args, nil)
		var redraft *jsjson.Object
		err := w.w.Store.Atomic(t.Context(), func(ctx context.Context) error {
			raw, err := w.w.Store.Require(ctx, "decisions", run.DecisionIDS[0])
			if err != nil {
				return err
			}
			decision := replaytest.Object(t, raw)
			revision, _ := decision.Number("revision")
			decision.Set("status", "rejected").Set("approvedBy", nil).Set("opinion", jsjson.Obj("action", "reject", "body", "Name the roles.",
				"actorId", "admin", "at", 1.0, "revision", revision))
			if edit != nil {
				edit(decision)
			}
			_, err = w.w.Store.Put(ctx, "decisions", jsjson.MustStringify(decision), int64(revision))
			redraft = jsjson.Obj("decisionId", text(decision, "id"), "revision", revision+1)
			return err
		})
		if err != nil {
			t.Fatal(err)
		}
		w.edit(func(run *jsjson.Object) { run.Set("redraft", redraft) })
		return w
	}
	t.Fatal("no recorded execution of a decision run whose request has a decision")
	return nil
}

// The model work of a redraft receives the returned candidate among the decisions and the person's opinion of it,
// as data; the runtime's run contract stays as it was.
func TestARedraftsWorkReceivesTheReturnedCandidateAndTheOpinion(t *testing.T) {
	t.Parallel()
	w := redraftWorld(t, nil)
	w.runner.open()
	w.runs.Spawn(w.runID, ExecutionStep{})
	if err := w.runs.Idle(context.Background()); err != nil {
		t.Fatal(err)
	}
	if len(w.runner.inputs) != 1 {
		run := w.run()
		t.Fatalf("%d executions; run %s, %s", len(w.runner.inputs), run.Status, run.Stage)
	}
	input := w.runner.inputs[0]
	returned := at(input, "returnedDecision")
	if text(returned, "action") != "reject" || text(returned, "opinion") != "Name the roles." {
		t.Fatalf("returned decision %s", asJSON(returned))
	}
	found := false
	for _, decision := range items(at(input, "decisions")) {
		found = found || text(decision, "scope", "owner", "path") == text(returned, "ownerPath")
	}
	if !found {
		t.Fatalf("no supplied decision has the owner %q", text(returned, "ownerPath"))
	}
	if run := at(input, "run").(*jsjson.Object); run.Has("redraft") {
		t.Fatal("the runtime's run carries the redraft record")
	}
}

// A redraft whose candidate a person decided meanwhile starts no model work and ends without touching it.
func TestARedraftOfADecidedCandidateStartsNoWork(t *testing.T) {
	t.Parallel()
	w := redraftWorld(t, func(decision *jsjson.Object) { decision.Set("status", "approved").Set("approvedBy", "admin") })
	w.runner.open()
	w.runs.Spawn(w.runID, ExecutionStep{})
	if err := w.runs.Idle(context.Background()); err != nil {
		t.Fatal(err)
	}
	run := w.run()
	if started, _ := w.runner.counts(); started != 0 || domain.RunEnded(run.Status) != true || run.Status == cstore.RunStatusCompleted {
		t.Fatalf("started %d executions; run %s, %s", started, run.Status, run.Stage)
	}
}
