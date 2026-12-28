package controlhandler

import (
	"context"
	"encoding/json"
	"testing"

	projectshandler "github.com/haandol/milo/server/internal/api/features/projects/handler"
	requestshandler "github.com/haandol/milo/server/internal/api/features/requests/handler"
	reviewhandler "github.com/haandol/milo/server/internal/api/features/review/handler"
	runshandler "github.com/haandol/milo/server/internal/api/features/runs/handler"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// returnedLoop is a loop whose one request waits with a returned candidate, over real run admission: the recorded
// request whose decisions wait for review, its branch where the baseline read it. The records are changed by
// edits first.
func returnedLoop(t *testing.T, edits ...func(set map[string]map[string]string)) *loopWorld {
	t.Helper()
	item := lpCase(t, "shows a moved branch to a request whose decisions wait for review", "pass")
	unmoved := lpCase(t, "surface a request still waiting for its decision draft on an earlier model", "pass")
	returned := lpEach("decisions", func(decision *jsjson.Object) {
		revision, _ := decision.Number("revision")
		decision.Set("status", "changes_requested").Set("opinion", jsjson.Obj("action", "request_changes", "body", "Name the roles.",
			"actorId", "admin", "at", 1.0, "revision", revision)).Set("revision", revision+1)
	})
	w := newLoopWorld(t, item, append([]func(set map[string]map[string]string){returned}, edits...)...)
	w.loop.s.Runs = runshandler.NewRuns(w.ctx, projectshandler.NewApprovals(w.ctx, requestshandler.DecisionScope{Ctx: w.ctx}),
		reviewhandler.AcceptReview)
	w.controls = nil
	w.ports = nil
	for range 12 {
		w.ports = append(w.ports, &lpEntry{entry: lpList(unmoved, "ports")[0].(*jsjson.Object)})
	}
	return w
}

// passes makes the loop's pass, then again as a later pass finds the records, each beside no other work.
func (w *loopWorld) passes(t *testing.T, count int) {
	t.Helper()
	for range count {
		err := w.loop.Pass(t.Context(), nil, PassOptions{SkipTickets: true, SkipPolls: true, SkipRemote: true, SkipBeside: true})
		if err != nil {
			t.Fatal(err)
		}
		w.loop.Settled()
	}
}

func lpStored[T any](t *testing.T, w *loopWorld, kind store.Kind) []T {
	t.Helper()
	raws, err := w.store.List(t.Context(), kind, nil)
	if err != nil {
		t.Fatal(err)
	}
	out := make([]T, len(raws))
	for i, raw := range raws {
		if err := json.Unmarshal(raw, &out[i]); err != nil {
			t.Fatal(err)
		}
	}
	return out
}

func redraftRuns(t *testing.T, w *loopWorld) []cstore.RunsClass {
	var out []cstore.RunsClass
	for _, run := range lpStored[cstore.RunsClass](t, w, "runs") {
		if run.Redraft != nil {
			out = append(out, run)
		}
	}
	return out
}

// A returned candidate is redrafted by the loop itself, once: one decision run for the same request, which
// continues the request's allowance, and no other after it ended, however it ended.
func TestAReturnedCandidateIsRedraftedOnce(t *testing.T) {
	for _, status := range []string{"queued", "failed", "cancelled"} {
		t.Run(status, func(t *testing.T) {
			t.Parallel()
			w := returnedLoop(t)
			decision := lpStored[cstore.Decision](t, w, "decisions")[0]
			w.passes(t, 1)
			runs := redraftRuns(t, w)
			if len(runs) != 1 {
				t.Fatalf("%d redrafts after one pass: %v", len(runs), w.missed)
			}
			run := runs[0]
			if run.Kind != cstore.RunKindDecision || run.RequestID == nil || *run.RequestID != decision.RequestID ||
				run.Redraft.DecisionID != decision.ID || run.Redraft.Revision != decision.Revision {
				t.Fatalf("run %s of %v, redraft %+v", run.Kind, run.RequestID, run.Redraft)
			}
			budgets := map[string]bool{}
			for _, other := range lpStored[cstore.RunsClass](t, w, "runs") {
				if other.RequestID != nil && other.Budget != nil {
					budgets[other.Budget.ID] = true
				}
			}
			if len(budgets) != 1 {
				t.Fatalf("the request's runs hold %d allowances", len(budgets))
			}
			if status != "queued" {
				lpStore(t, w, "runs", run.ID, func(record *jsjson.Object) { record.Set("status", status).Set("stage", status) })
			}
			w.passes(t, 2)
			if runs := redraftRuns(t, w); len(runs) != 1 {
				t.Fatalf("%d redrafts of one return", len(runs))
			}
			after := lpStored[cstore.Decision](t, w, "decisions")[0]
			if after.Revision != decision.Revision || after.Status != decision.Status || *after.Opinion != *decision.Opinion {
				t.Fatalf("the returned candidate changed: %+v", after)
			}
		})
	}
}

// A candidate returned without an opinion, and one no one returned, start nothing by themselves.
func TestACandidateWithoutAnOpinionStartsNoRedraft(t *testing.T) {
	for name, edit := range map[string]func(decision *jsjson.Object){
		"returned without an opinion": func(decision *jsjson.Object) { decision.Delete("opinion") },
		"proposed again":              func(decision *jsjson.Object) { decision.Set("status", "proposed") },
	} {
		t.Run(name, func(t *testing.T) {
			t.Parallel()
			w := returnedLoop(t, lpEach("decisions", edit))
			before := len(lpStored[cstore.RunsClass](t, w, "runs"))
			w.passes(t, 2)
			if after := len(lpStored[cstore.RunsClass](t, w, "runs")); after != before {
				t.Fatalf("%d runs, were %d", after, before)
			}
		})
	}
}

// When the request's limit allows no redraft, the request says so and keeps waiting with the returned candidate
// and its opinion. It is not tried again, and an administrator's new profile gives a redraft no new allowance.
func TestARedraftTheLimitRefusesIsShownOnTheRequest(t *testing.T) {
	for name, profile := range map[string]string{"the same profile": "", "a new profile": "an-earlier-profile"} {
		t.Run(name, func(t *testing.T) {
			t.Parallel()
			w := returnedLoop(t, lpEach("runs", func(run *jsjson.Object) {
				if id, _ := run.String("requestId"); id == "" {
					return
				}
				run.Set("activeMs", 1e12)
				if recorded, _ := run.Object("profile"); recorded != nil && profile != "" {
					run.Set("profile", recorded.Clone().Set("id", profile))
				}
			}))
			decision := lpStored[cstore.Decision](t, w, "decisions")[0]
			w.passes(t, 1)
			request := lpStored[cstore.WorkRequest](t, w, "requests")[0]
			if refused := request.RedraftRefused; refused == nil || refused.DecisionID != decision.ID || refused.Revision != decision.Revision {
				t.Fatalf("refused %+v: %v", refused, w.missed)
			}
			w.passes(t, 2)
			after := lpStored[cstore.WorkRequest](t, w, "requests")[0]
			if after.Revision != request.Revision || after.State != cstore.NeedsDecision || len(redraftRuns(t, w)) != 0 {
				t.Fatalf("revision %v (was %v), state %s, %d redrafts", after.Revision, request.Revision, after.State, len(redraftRuns(t, w)))
			}
			kept := lpStored[cstore.Decision](t, w, "decisions")[0]
			if kept.Revision != decision.Revision || kept.Status != decision.Status || *kept.Opinion != *decision.Opinion {
				t.Fatalf("the returned candidate changed: %+v", kept)
			}
		})
	}
}

// lpStore changes a stored record, as another process would.
func lpStore(t *testing.T, w *loopWorld, kind store.Kind, id string, change func(record *jsjson.Object)) {
	t.Helper()
	err := w.store.Atomic(t.Context(), func(ctx context.Context) error {
		raw, err := w.store.Require(ctx, kind, id)
		if err != nil {
			return err
		}
		value, err := jsjson.ParseBytes(raw)
		if err != nil {
			return err
		}
		record := value.(*jsjson.Object)
		revision, _ := record.Number("revision")
		change(record)
		_, err = w.store.Put(ctx, kind, jsjson.MustStringify(record), int64(revision))
		return err
	})
	if err != nil {
		t.Fatal(err)
	}
}

// Each candidate of a returned group is redrafted once, one after the other, for the same request.
func TestEachCandidateOfAReturnedGroupIsRedraftedOnce(t *testing.T) {
	t.Parallel()
	const other = "another-decision"
	w := returnedLoop(t, func(set map[string]map[string]string) {
		for id := range set["decisions"] {
			value, _ := jsjson.Parse(set["decisions"][id])
			set["decisions"][other] = lpJSON(value.(*jsjson.Object).Clone().Set("id", other))
			lpEach("requests", func(request *jsjson.Object) { request.Set("decisionIds", []any{id, other}) })(set)
			return
		}
	})
	redrafted := map[string]int{}
	for range 4 {
		w.passes(t, 1)
		for _, run := range redraftRuns(t, w) {
			if run.Status == cstore.RunStatusQueued {
				redrafted[run.Redraft.DecisionID]++
				lpStore(t, w, "runs", run.ID, func(record *jsjson.Object) { record.Set("status", "failed").Set("stage", "failed") })
			}
		}
	}
	if len(redrafted) != 2 || redrafted[other] != 1 || len(redraftRuns(t, w)) != 2 {
		t.Fatalf("redrafts by candidate %v, %d in all: %v", redrafted, len(redraftRuns(t, w)), w.missed)
	}
}
