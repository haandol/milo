package services

import (
	"context"
	"errors"
	"math"
	"strings"
	"sync"
	"testing"

	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain/runcost"
	"github.com/haandol/milo/server/internal/jsjson"
)

// costWorld is the recorded cancel step's world with the installation's prices and a captured operations log.
type costWorld struct {
	*world
	mu    sync.Mutex
	lines []*jsjson.Object
}

func newCostWorld(t *testing.T, prices runcost.Prices) *costWorld {
	t.Helper()
	w := &costWorld{}
	w.world = newWorldWith(t, recorded(t).Steps["cancel"], func(d *platform.Dependencies) {
		d.Prices = prices
		d.OperationsLog = func(entry platform.OperationsLogEntry) {
			w.mu.Lock()
			defer w.mu.Unlock()
			w.lines = append(w.lines, object(t, entry.Line()))
		}
	})
	return w
}

// costLines are the `run.cost` lines logged so far.
func (w *costWorld) costLines() []*jsjson.Object {
	w.mu.Lock()
	defer w.mu.Unlock()
	var lines []*jsjson.Object
	for _, line := range w.lines {
		if event, _ := line.String("event"); event == "run.cost" {
			lines = append(lines, line)
		}
	}
	return lines
}

func usd(value float64) *float64 { return &value }

// pricesOf are four prices: input, cached input and output per million tokens, and the runtime hour.
func pricesOf(input, cached, output, hour float64) runcost.Prices {
	return runcost.Prices{InputPerMillion: usd(input), CachedInputPerMillion: usd(cached), OutputPerMillion: usd(output), RuntimePerHour: usd(hour)}
}

// queuedWithUsage gives the recorded queued run cumulative usage and active time, as earlier rounds of a resumed
// run leave them, and returns it.
func queuedWithUsage(t *testing.T, w *costWorld) *cstore.RunsClass {
	t.Helper()
	id := recorded(t).IDs["queued"]
	w.edit(t, "runs", id, func(run *jsjson.Object) {
		run.Set("usage", jsjson.Obj("inputTokens", 1_000_000, "outputTokens", 100_000, "cachedInputTokens", 400_000)).
			Set("activeMs", 1_800_000)
	})
	return w.run(t, id)
}

// cancel cancels the run through the API's cancellation, as a management screen does.
func cancel(t *testing.T, w *costWorld, run *cstore.RunsClass) {
	t.Helper()
	f := recorded(t)
	if _, err := w.services.Runs.Cancel(t.Context(), w.user(t, f.IDs["actor"]), f.IDs["project"], run.ID, run.Revision); err != nil {
		t.Fatal(err)
	}
}

// write writes record as a feature does, through the context's store.
func write(t *testing.T, w *costWorld, record *jsjson.Object) {
	t.Helper()
	revision, _ := record.Number("revision")
	if err := w.services.Ctx.Store.Atomic(t.Context(), func(ctx context.Context) error {
		_, err := w.services.Ctx.Store.Put(ctx, "runs", jsjson.MustStringify(record), int64(revision))
		return err
	}); err != nil {
		t.Fatal(err)
	}
}

func near(a, b float64) bool { return math.Abs(a-b) < 1e-9 }

func estimateOf(t *testing.T, w *costWorld, id string) *cstore.RunCostEstimate {
	t.Helper()
	return w.run(t, id).CostEstimate
}

func member(t *testing.T, line *jsjson.Object, key string) any {
	t.Helper()
	value, ok := line.Get(key)
	if !ok {
		t.Fatalf("the cost line has no %s: %s", key, jsjson.MustStringify(line))
	}
	return value
}

// An installation without all four prices estimates no amount ('단가 없음'), yet the run's end still writes its
// cost line with its tokens and active time; the API's cancellation is one such end.
func TestARunEndedWithoutPricesHasNoAmountButACostLine(t *testing.T) {
	t.Parallel()
	partial := pricesOf(2, 0.5, 8, 0.36)
	partial.RuntimePerHour = nil
	w := newCostWorld(t, partial)
	run := queuedWithUsage(t, w)
	cancel(t, w, run)
	ended := w.run(t, run.ID)
	if ended.Status != cstore.RunStatusCancelled || ended.CostEstimate != nil {
		t.Fatalf("status %s, estimate %+v; want cancelled without an amount", ended.Status, ended.CostEstimate)
	}
	if record := w.record(t, "runs", run.ID); record.Has("costEstimate") {
		t.Fatal("the record keeps a cost member without prices")
	}
	lines := w.costLines()
	if len(lines) != 1 {
		t.Fatalf("%d cost lines, want 1", len(lines))
	}
	line := lines[0]
	for key, want := range map[string]any{"runId": run.ID, "projectId": run.ProjectID, "requestId": *run.RequestID,
		"kind": "change", "inputTokens": 1_000_000.0, "cachedInputTokens": 400_000.0, "outputTokens": 100_000.0,
		"activeMs": 1_800_000.0, "inputPricePerMillion": 2.0, "runtimePricePerHour": nil, "estimatedUsd": nil,
		"canary": false, "log": "milo_operations"} {
		if got := member(t, line, key); got != want {
			t.Errorf("%s = %v, want %v", key, got, want)
		}
	}
}

// The end freezes the amount at that end's prices; a later write and a price change leave it as it was, and only
// a resumed run's next end prices it again — its whole cumulative use, at the new prices.
func TestTheAmountIsFrozenAtTheEndsPricesAndAgainAtAResumedEnd(t *testing.T) {
	t.Parallel()
	w := newCostWorld(t, pricesOf(2, 0.5, 8, 0.36))
	run := queuedWithUsage(t, w)
	cancel(t, w, run)
	// 0.6M × 2 + 0.4M × 0.5 + 0.1M × 8 = 2.2, and half an hour × 0.36 = 0.18.
	frozen := estimateOf(t, w, run.ID)
	if frozen == nil || !near(frozen.Usd, 2.38) || frozen.Prices.InputPerMillion != 2 || frozen.Prices.RuntimePerHour != 0.36 {
		t.Fatalf("estimate %+v, want 2.38 at the first prices", frozen)
	}
	// The prices change; a later write of the ended run, even one that leaves the estimate out, keeps it.
	w.services.Ctx.Prices = pricesOf(4, 1, 16, 0.72)
	later := w.record(t, "runs", run.ID)
	later.Delete("costEstimate")
	write(t, w, later.Set("updatedAt", 1_900_000_000_500.0))
	if kept := estimateOf(t, w, run.ID); kept == nil || *kept != *frozen {
		t.Fatalf("estimate after the price change %+v, want %+v", kept, frozen)
	}
	if lines := w.costLines(); len(lines) != 1 {
		t.Fatalf("%d cost lines after a write that ended nothing, want 1", len(lines))
	}
	// Resumed, the run has no amount while it is queued again; its next end prices all of it at the new prices.
	resumed := w.record(t, "runs", run.ID).Set("status", "queued").Set("stage", "queued").Set("cancelRequested", false)
	write(t, w, resumed)
	if estimate := estimateOf(t, w, run.ID); estimate != nil {
		t.Fatalf("a resumed run keeps the estimate %+v", estimate)
	}
	cancel(t, w, w.run(t, run.ID))
	again := estimateOf(t, w, run.ID)
	if again == nil || !near(again.Usd, 4.76) || again.Prices.InputPerMillion != 4 {
		t.Fatalf("estimate after the resumed end %+v, want 4.76 at the new prices", again)
	}
	lines := w.costLines()
	if len(lines) != 2 {
		t.Fatalf("%d cost lines, want one per end", len(lines))
	}
	if first, last := member(t, lines[0], "estimatedUsd").(float64), member(t, lines[1], "estimatedUsd").(float64); !near(first, 2.38) || !near(last, 4.76) {
		t.Fatalf("cost lines %v then %v", first, last)
	}
}

// A write that would have ended the run but whose transaction did not commit writes no cost line and freezes
// nothing.
func TestAnEndThatDidNotCommitWritesNoCostLine(t *testing.T) {
	t.Parallel()
	w := newCostWorld(t, pricesOf(2, 0.5, 8, 0.36))
	run := queuedWithUsage(t, w)
	refused := errors.New("refused after the write")
	ended := w.record(t, "runs", run.ID).Set("status", "cancelled").Set("stage", "cancelled")
	err := w.services.Ctx.Store.Atomic(t.Context(), func(ctx context.Context) error {
		if _, err := w.services.Ctx.Store.Put(ctx, "runs", jsjson.MustStringify(ended), int64(run.Revision)); err != nil {
			return err
		}
		return refused
	})
	if !errors.Is(err, refused) {
		t.Fatalf("transaction %v", err)
	}
	if stored := w.run(t, run.ID); stored.Status != cstore.RunStatusQueued || stored.CostEstimate != nil {
		t.Fatalf("status %s, estimate %+v after the rollback", stored.Status, stored.CostEstimate)
	}
	if lines := w.costLines(); len(lines) != 0 {
		t.Fatalf("%d cost lines after the rollback", len(lines))
	}
}

// The cost line names the source ticket, the canary mark and the plain owning ADR paths of the request's approved
// decisions, and never the request's title or body.
func TestTheCostLineCarriesTheTicketCanaryAndOwningADRsButNoRequestText(t *testing.T) {
	t.Parallel()
	f := recorded(t)
	w := newCostWorld(t, pricesOf(2, 0.5, 8, 0.36))
	run := queuedWithUsage(t, w)
	w.edit(t, "requests", *run.RequestID, func(request *jsjson.Object) {
		request.Set("ticket", jsjson.Obj("createdAt", nil, "identifier", "ABC-123", "labels", []any{}, "observedAt", 0,
			"priority", nil, "state", nil)).
			Set("canary", jsjson.Obj("cleanedAt", nil, "day", "2026-12-08", "deadline", 1_900_000_100_000, "judgedAt", nil,
				"outcome", "running"))
	})
	decision := func(id, status, path string) *jsjson.Object {
		return jsjson.Obj("id", id, "projectId", f.IDs["project"], "revision", 1, "createdAt", 1, "updatedAt", 1,
			"requestId", *run.RequestID, "title", "Decision title", "body", "Decision body", "verification", []any{},
			"prerequisites", []any{}, "basis", "basis", "status", status, "approvedBy", nil, "approvedPrerequisites", []any{},
			"scope", jsjson.Obj("contextIds", []any{}, "ruleIds", []any{}, "handoffIds", []any{}, "scenarioIds", []any{},
				"owner", jsjson.Obj("path", path, "question", "q", "boundary", "b", "mode", "amend", "rationale", nil, "branchOf", nil)))
	}
	if err := w.store.Atomic(t.Context(), func(ctx context.Context) error {
		for _, record := range []*jsjson.Object{
			decision("decision-1", "approved", "docs/adr/orders/0001-order.md"),
			decision("decision-2", "proposed", "docs/adr/drafts/0001-draft.md"),
			decision("decision-3", "approved", "docs/adr/주문/0001.md"),
		} {
			if _, err := w.store.Put(ctx, "decisions", jsjson.MustStringify(record), 0); err != nil {
				return err
			}
		}
		return nil
	}); err != nil {
		t.Fatal(err)
	}
	cancel(t, w, w.run(t, run.ID))
	lines := w.costLines()
	if len(lines) != 1 {
		t.Fatalf("%d cost lines, want 1", len(lines))
	}
	line := lines[0]
	paths, _ := member(t, line, "adrPaths").([]any)
	if member(t, line, "ticket") != "ABC-123" || member(t, line, "canary") != true || len(paths) != 1 ||
		paths[0] != "docs/adr/orders/0001-order.md" {
		t.Fatalf("cost line %s", jsjson.MustStringify(line))
	}
	text := string(jsjson.MustStringify(line))
	for _, request := range []string{"Repair guide", "Restore existing wording", "Decision title", "Decision body"} {
		if strings.Contains(text, request) {
			t.Fatalf("the cost line carries %q: %s", request, text)
		}
	}
}

// A run a transaction ended and then wrote as not ended again before committing did not end: no cost line, no
// amount.
func TestARunEndedAndResumedInOneTransactionWritesNoCostLine(t *testing.T) {
	t.Parallel()
	w := newCostWorld(t, pricesOf(2, 0.5, 8, 0.36))
	run := queuedWithUsage(t, w)
	record := w.record(t, "runs", run.ID)
	err := w.services.Ctx.Store.Atomic(t.Context(), func(ctx context.Context) error {
		ended, err := w.services.Ctx.Store.Put(ctx, "runs", jsjson.MustStringify(record.Clone().Set("status", "cancelled")), int64(run.Revision))
		if err != nil {
			return err
		}
		_, err = w.services.Ctx.Store.Put(ctx, "runs", jsjson.MustStringify(object(t, ended).Set("status", "queued")), int64(run.Revision)+1)
		return err
	})
	if err != nil {
		t.Fatal(err)
	}
	if stored := w.run(t, run.ID); stored.Status != cstore.RunStatusQueued || stored.CostEstimate != nil {
		t.Fatalf("status %s, estimate %+v", stored.Status, stored.CostEstimate)
	}
	if lines := w.costLines(); len(lines) != 0 {
		t.Fatalf("%d cost lines", len(lines))
	}
}

// putRequest stores a new request record: a copy of the run's request under another id and logical key, changed
// as change says.
func putRequest(t *testing.T, w *costWorld, from, id string, change func(request *jsjson.Object)) {
	t.Helper()
	request := w.record(t, "requests", from).Set("id", id).Set("logicalKey", "logical-"+id).Set("revision", 1).
		Set("parentId", nil)
	request.Delete("canary")
	change(request)
	if err := w.store.Atomic(t.Context(), func(ctx context.Context) error {
		_, err := w.store.Put(ctx, "requests", jsjson.MustStringify(request), 0)
		return err
	}); err != nil {
		t.Fatal(err)
	}
}

// Canary work is the canary request's and every request split or discovered from it: a run of a canary's child
// logs `canary:true`, so the operating guide's queries that leave canaries out leave it out too.
func TestTheCostLineOfACanarysChildIsCanaryWork(t *testing.T) {
	t.Parallel()
	for _, origin := range []string{"subtask", "discovery"} {
		t.Run(origin, func(t *testing.T) {
			t.Parallel()
			w := newCostWorld(t, pricesOf(2, 0.5, 8, 0.36))
			run := queuedWithUsage(t, w)
			putRequest(t, w, *run.RequestID, "canary-parent", func(request *jsjson.Object) {
				request.Set("canary", jsjson.Obj("cleanedAt", nil, "day", "2026-12-08", "deadline", 1_900_000_100_000,
					"judgedAt", nil, "outcome", "running"))
			})
			w.edit(t, "requests", *run.RequestID, func(request *jsjson.Object) {
				request.Set("parentId", "canary-parent").Set("origin", origin)
			})
			cancel(t, w, w.run(t, run.ID))
			lines := w.costLines()
			if len(lines) != 1 || member(t, lines[0], "canary") != true {
				t.Fatalf("cost lines %v, want one canary line", lines)
			}
		})
	}
}

// A request whose parents are no canary's is not canary work, and a parent chain that comes back to itself ends:
// the run's end still writes its line, not canary.
func TestTheCostLineOfARequestOutsideACanaryIsNotCanaryWorkEvenThroughACycle(t *testing.T) {
	t.Parallel()
	w := newCostWorld(t, pricesOf(2, 0.5, 8, 0.36))
	run := queuedWithUsage(t, w)
	putRequest(t, w, *run.RequestID, "parent-a", func(request *jsjson.Object) {
		request.Set("parentId", *run.RequestID).Set("origin", "subtask")
	})
	w.edit(t, "requests", *run.RequestID, func(request *jsjson.Object) {
		request.Set("parentId", "parent-a").Set("origin", "subtask")
	})
	cancel(t, w, w.run(t, run.ID))
	lines := w.costLines()
	if len(lines) != 1 || member(t, lines[0], "canary") != false {
		t.Fatalf("cost lines %v, want one line that is no canary's", lines)
	}
}
