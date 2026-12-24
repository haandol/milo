package runshandler

import (
	"context"
	"encoding/json"
	"fmt"
	"slices"
	"sync"
	"testing"
	"time"

	"github.com/haandol/milo/server/internal/api/features/projects/handler/replaytest"
	"github.com/haandol/milo/server/internal/api/platform/ports"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/jackc/pgx/v5/pgxpool"
)

// Other writers of the installation move the fence between a transaction's snapshot and its write, so a write can
// lose every attempt (domain.WriteContention). That says nothing of the work: the round's result, its outcome and
// the publication are recorded by a later step instead (docs/adr/execution/operations/0001-operations.md;
// specs/round-commit).

// contender loses the transactions of a store from the one numbered first on, lose of them in a row, by moving
// the fence after their snapshot in every attempt, as other processes' commits do. The store queues its
// transactions, so it sees one at a time.
type contender struct {
	pool  *pgxpool.Pool
	first int
	lose  int

	mu       sync.Mutex
	attempts int
	seen     int
	open     bool
	lost     int
}

// storeAttempts is how many times the store tries one transaction.
const storeAttempts = 5

func (c *contender) guard(ctx context.Context) error {
	c.mu.Lock()
	defer c.mu.Unlock()
	// An attempt that was let through checks once more before it commits.
	if c.open {
		c.open = false
		return nil
	}
	if c.seen < c.first || c.seen >= c.first+c.lose {
		c.open = true
		c.seen++
		return nil
	}
	if c.attempts++; c.attempts == storeAttempts {
		c.attempts = 0
		c.seen++
		c.lost++
	}
	_, err := c.pool.Exec(context.WithoutCancel(ctx), "UPDATE installation_fence SET epoch=epoch+1 WHERE id=1")
	return err
}

func (c *contender) counts() (seen, lost int) {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.seen, c.lost
}

// newContendedChange starts from a recorded execution whose change run is planned, built and evaluated once and then
// published, under conductor "conductor", its runner ready to answer; published answers how often its change was handed to publication, each once it
// recorded a pull request as the run's result.
func newContendedChange(t *testing.T, edit func(run *jsjson.Object)) (w *raceWorld, published func() int) {
	t.Helper()
	f := replaytest.Load(t, "testdata/typescript-runs.json.gz")
	for _, c := range f.Cases {
		if c.Call != "execute" || c.Failure != nil || len(c.Source) == 0 {
			continue
		}
		var args runsArgs
		if err := json.Unmarshal(c.Args, &args); err != nil {
			t.Fatal(err)
		}
		runner := args.Replay.Runner
		if len(runner) != 3 || args.Step.Resuming ||
			!slices.ContainsFunc(args.Replay.Hooks, func(hook hookEntry) bool { return hook.Hook == "onChange" }) {
			continue
		}
		var ended cstore.RunsClass
		if json.Unmarshal([]byte(replaytest.StateRecords(t, f, c.After)["runs"][args.RunID]), &ended) != nil ||
			ended.Status != cstore.RunStatusCompleted || outsideRunsContract(t, f, c.Before) != "" {
			continue
		}
		w = startRaceWorld(t, f, c, args, func(run *jsjson.Object) {
			conducted("conductor")(run)
			if edit != nil {
				edit(run)
			}
		})
		for _, entry := range runner {
			w.runner.results = append(w.runner.results, entry.Answer)
		}
		w.runner.open()
		var mu sync.Mutex
		count := 0
		w.runs.OnChange = func(ctx context.Context, run *cstore.RunsClass) error {
			err := w.w.Store.Atomic(ctx, func(ctx context.Context) error {
				current, err := w.runs.requireRun(ctx, run.ID)
				if err != nil {
					return err
				}
				_, err = w.runs.putRun(ctx, current.object.Clone().Set("resultId", "pull-1"), current.value.Revision)
				return err
			})
			if err == nil {
				mu.Lock()
				count++
				mu.Unlock()
			}
			return err
		}
		return w, func() int {
			mu.Lock()
			defer mu.Unlock()
			return count
		}
	}
	t.Fatal("no recorded published change")
	return nil, nil
}

// conduct invokes the conductor's steps as its state machine does, a failed step again, until the conductor ends.
func (w *raceWorld) conduct(conductor string) {
	w.t.Helper()
	for range 40 {
		outcome, err := w.runs.Advance(context.Background(), w.runID, conductor, 20_000)
		if err == nil && outcome.Next == ports.End {
			return
		}
		if err != nil && !domain.Contended(err) {
			w.t.Fatalf("a step failed: %v", err)
		}
		if run := w.run(); run.Status == cstore.RunStatusFailed || run.Status == cstore.AwaitingExternal {
			w.t.Fatalf("contention ended the work: status %s, stage %s", run.Status, run.Stage)
		}
	}
	w.t.Fatal("the conductor never ended")
}

func TestNoContendedWriteOfAStepEndsTheRoundOrStartsItAgain(t *testing.T) {
	t.Parallel()
	quiet, published := newContendedChange(t, nil)
	c := &contender{pool: quiet.w.Pool}
	quiet.w.Store.SetLeaseGuard(c.guard)
	quiet.conduct("conductor")
	quiet.w.Store.SetLeaseGuard(nil)
	want := quiet.run()
	if started, _ := quiet.runner.counts(); want.Status != cstore.RunStatusCompleted || started != 3 || published() != 1 {
		t.Fatalf("without contention: status %s, started %d, published %d", want.Status, started, published())
	}
	writes, _ := c.counts()
	for _, lose := range []int{1, 8} {
		for first := range writes {
			t.Run(fmt.Sprintf("%d writes from write %d", lose, first), func(t *testing.T) {
				t.Parallel()
				w, published := newContendedChange(t, nil)
				c := &contender{pool: w.w.Pool, first: first, lose: lose}
				w.w.Store.SetLeaseGuard(c.guard)
				w.conduct("conductor")
				w.w.Store.SetLeaseGuard(nil)
				if _, lost := c.counts(); lost == 0 {
					t.Fatal("no write was lost")
				}
				run := w.run()
				started, _ := w.runner.counts()
				if run.Status != cstore.RunStatusCompleted || run.Rounds != want.Rounds || len(run.Attempts) != len(want.Attempts) ||
					started != 3 || published() != 1 {
					t.Fatalf("status %s stage %s, rounds %v, attempts %d, started %d, published %d", run.Status, run.Stage,
						run.Rounds, len(run.Attempts), started, published())
				}
			})
		}
	}
}

// A completed change whose conductor ended before its publication could be written gets a new conductor, which
// publishes it: the outcome is on record and nothing of the work runs again.
func TestACompletedChangeWhosePublicationWasContendedIsPublishedByItsNextConductor(t *testing.T) {
	t.Parallel()
	w, published := newContendedChange(t, nil)
	publish := w.runs.OnChange
	contended := true
	w.runs.OnChange = func(ctx context.Context, run *cstore.RunsClass) error {
		if contended {
			return &domain.WriteContention{}
		}
		return publish(ctx, run)
	}
	outcome, err := w.runs.Advance(context.Background(), w.runID, "conductor", 20_000)
	if err != nil || outcome.Next != ports.Continue {
		t.Fatalf("the step answered %+v, %v", outcome, err)
	}
	if run := w.run(); run.Status != cstore.RunStatusCompleted || run.ResultID != nil {
		t.Fatalf("status %s stage %s", run.Status, run.Stage)
	}
	contended = false
	// Its execution ended, and its takeover delay passed.
	w.edit(func(run *jsjson.Object) {
		conductor, _ := run.Object("conductor")
		run.Set("conductor", conductor.Clone().Set("ended", true).Set("since", float64(w.w.Now())-ports.ConductorTakeoverMS-1))
	})
	conductors := &startedConductors{}
	if _, err := w.runs.Dispatch(context.Background(), conductors, DispatchOptions{}); err != nil {
		t.Fatal(err)
	}
	next, ok := w.run().Conductor.Get()
	if !ok || next.ID == "conductor" || !slices.Contains(conductors.started, next.ID) {
		t.Fatalf("the change has no new conductor: %+v, started %q", next, conductors.started)
	}
	w.conduct(next.ID)
	started, _ := w.runner.counts()
	if run := w.run(); published() != 1 || started != 3 || run.Status != cstore.RunStatusCompleted {
		t.Fatalf("published %d, started %d, status %s", published(), started, run.Status)
	}
}

// startedConductors starts every conductor and lists none as running.
type startedConductors struct{ started []string }

func (c *startedConductors) Start(_ context.Context, _, conductor string) error {
	c.started = append(c.started, conductor)
	return nil
}

func (c *startedConductors) Live(context.Context) (map[string]struct{}, bool, error) {
	return map[string]struct{}{}, true, nil
}

func (c *startedConductors) FirstStepMS() int64 { return 0 }

// A failed change whose draft publication stays contended waits visibly for its publication: the next step cannot
// tell whether the failed work's changes may be published.
func TestAFailedChangeWhoseDraftStaysContendedWaitsForItsPublication(t *testing.T) {
	t.Parallel()
	w, _ := newContendedChange(t, nil)
	final, err := w.runs.requireRun(context.Background(), w.runID)
	if err != nil {
		t.Fatal(err)
	}
	final.value.Status = cstore.RunStatusFailed
	w.runs.OnChange = func(context.Context, *cstore.RunsClass) error { return &domain.WriteContention{} }
	if err := w.runs.publishChange(context.Background(), w.runID, final); err != nil {
		t.Fatal(err)
	}
	run := w.run()
	if run.Status != cstore.AwaitingExternal || run.Stage != "publication_waiting" || run.Reason == nil || *run.Reason != "not_ready" {
		t.Fatalf("status %s, stage %s, reason %v", run.Status, run.Stage, run.Reason)
	}
}

// A resident controller has no later step: it goes on with the work itself, and keeps admitting other work.
func TestAResidentControllerGoesOnWithContendedWork(t *testing.T) {
	t.Parallel()
	w, published := newContendedChange(t, func(run *jsjson.Object) { run.Set("conductor", nil) })
	c := &contender{pool: w.w.Pool, first: 3, lose: 4}
	w.w.Store.SetLeaseGuard(c.guard)
	w.runs.Spawn(w.runID, ExecutionStep{})
	deadline := time.Now().Add(30 * time.Second)
	for w.runs.runningWork(w.runID) != nil && time.Now().Before(deadline) {
		time.Sleep(20 * time.Millisecond)
	}
	w.w.Store.SetLeaseGuard(nil)
	started, _ := w.runner.counts()
	if run := w.run(); run.Status != cstore.RunStatusCompleted || started != 3 || published() != 1 || w.runs.failed() != nil {
		t.Fatalf("status %s stage %s, started %d, published %d, controller failure %v", run.Status, run.Stage, started,
			published(), w.runs.failed())
	}
}
