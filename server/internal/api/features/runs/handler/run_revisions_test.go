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

// revisedWorld starts from a recorded execution of a request's code work, which now stands in the given status, and
// gives the request a next input revision with the same content: the earlier work's id and the admission of the
// new revision's code work.
func revisedWorld(t *testing.T, status cstore.RunStatus, stage string) (w *raceWorld, earlier string, admit func() (json.RawMessage, error)) {
	t.Helper()
	f := replaytest.Load(t, "testdata/typescript-runs.json.gz")
	for _, c := range f.Cases {
		var args runsArgs
		if c.Call != "execute" || json.Unmarshal(c.Args, &args) != nil || outsideRunsContract(t, f, c.Before) != "" {
			continue
		}
		before := replaytest.StateRecords(t, f, c.Before)
		run := replaytest.Object(t, []byte(before["runs"][args.RunID]))
		if run == nil || text(run, "kind") != "change" || len(items(at(run, "decisionIds"))) > 0 {
			continue
		}
		request := replaytest.Object(t, []byte(before["requests"][text(run, "requestId")]))
		if text(request, "state") != "ready" {
			continue
		}
		w := startRaceWorld(t, f, c, args, func(run *jsjson.Object) {
			run.Set("status", string(status)).Set("stage", stage)
		})
		if w.source.probe == nil {
			continue
		}
		revised := "22222222-2222-4222-8222-222222222222"
		if err := w.w.Store.Atomic(t.Context(), func(ctx context.Context) error {
			_, err := w.w.Store.Put(ctx, "requests", jsjson.MustStringify(request.Clone().Set("id", revised).
				Set("predecessorId", text(request, "id")).Set("revision", 0.0)), 0)
			return err
		}); err != nil {
			t.Fatal(err)
		}
		return w, args.RunID, func() (json.RawMessage, error) {
			return w.runs.Enqueue(t.Context(), w.actor, text(run, "projectId"), cstore.TaskKindChange, &revised, EnqueueOptions{})
		}
	}
	t.Fatal("no recorded execution of a request's code work")
	return nil, "", nil
}

// Code work that planning returned to the requirement owner ends once the request's next input revision starts its
// own, which continues the request's allowance: the returned work could never go on for a replaced revision.
func TestTheNextInputRevisionReplacesWorkThatWaitsForAPerson(t *testing.T) {
	t.Parallel()
	w, earlier, admit := revisedWorld(t, cstore.AwaitingUser, "scope_review")
	answer, err := admit()
	if err != nil {
		t.Fatal(err)
	}
	started := replaytest.Object(t, answer)
	if text(started, "id") == earlier || text(started, "status") != "queued" || text(started, "predecessorId") != earlier {
		t.Fatalf("admitted %s, status %s, after %s", text(started, "id"), text(started, "status"), text(started, "predecessorId"))
	}
	raw, err := w.w.Store.Require(t.Context(), "runs", earlier)
	if err != nil {
		t.Fatal(err)
	}
	ended := replaytest.Object(t, raw)
	if text(ended, "status") != "cancelled" || text(ended, "reason") == "" {
		t.Fatalf("the returned work is %s, %q", text(ended, "status"), text(ended, "reason"))
	}
	if asJSON(at(ended, "budget")) != asJSON(at(started, "budget")) {
		t.Fatalf("the next revision's allowance %s, want %s", asJSON(at(started, "budget")), asJSON(at(ended, "budget")))
	}
}

// Work of an earlier input revision that still executes keeps the next one waiting, unchanged.
func TestTheNextInputRevisionWaitsForWorkThatStillExecutes(t *testing.T) {
	t.Parallel()
	w, earlier, admit := revisedWorld(t, cstore.RunStatusRunning, "building")
	before, err := w.w.Store.Require(t.Context(), "runs", earlier)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := admit(); err == nil || domain.Safe(err).Code != domain.NotReady {
		t.Fatalf("answered %v, want not_ready", err)
	}
	after, err := w.w.Store.Require(t.Context(), "runs", earlier)
	if err != nil {
		t.Fatal(err)
	}
	if string(before) != string(after) {
		t.Fatalf("the executing work became %s, was %s", after, before)
	}
}
