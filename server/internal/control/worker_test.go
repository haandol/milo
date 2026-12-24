package control

import (
	"context"
	"errors"
	"sync/atomic"
	"testing"
	"time"

	"github.com/haandol/milo/server/internal/domain"
)

// countingRuns counts the runs calls the worker makes.
type countingRuns struct{ recovered, ticked, closed atomic.Int32 }

func (r *countingRuns) Recover(context.Context) error { r.recovered.Add(1); return nil }
func (r *countingRuns) Tick(context.Context) error    { r.ticked.Add(1); return nil }
func (r *countingRuns) Close(context.Context) error   { r.closed.Add(1); return nil }

// countingJobs counts the jobs calls the worker makes.
type countingJobs struct{ recovered, ticked, closed atomic.Int32 }

func (j *countingJobs) Recover(context.Context) error           { j.recovered.Add(1); return nil }
func (j *countingJobs) Tick(context.Context, TickOptions) error { j.ticked.Add(1); return nil }
func (j *countingJobs) Close(context.Context, ...time.Duration) error {
	j.closed.Add(1)
	return nil
}

type closingRunner struct{ closed atomic.Int32 }

func (r *closingRunner) Close() error { r.closed.Add(1); return nil }

// tests/worker-controller.test.ts > durable Worker controller ownership > continues scheduling and checking
// cancellation while remote reconciliation waits.
func TestTheWorkerKeepsSchedulingWhileRemoteReconciliationWaits(t *testing.T) {
	t.Parallel()
	remote := make(chan struct{})
	var passes atomic.Int32
	runs, jobs, runner := &countingRuns{}, &countingJobs{}, &closingRunner{}
	work := &WorkerWork{runs: runs, jobs: jobs, runner: runner, reconcile: func(context.Context) error {
		passes.Add(1)
		<-remote
		return nil
	}}
	for range 2 {
		if err := work.Tick(t.Context()); err != nil {
			t.Fatal(err)
		}
	}
	if runs.ticked.Load() != 2 || jobs.ticked.Load() != 2 {
		t.Fatalf("runs ticked %d, jobs %d; want 2 each", runs.ticked.Load(), jobs.ticked.Load())
	}
	eventually(t, "the pass", func() bool { return passes.Load() == 1 })
	closed := make(chan struct{})
	go func() {
		_ = work.Close(context.Background())
		close(closed)
	}()
	// Closing waits for the pass under way.
	select {
	case <-closed:
		t.Fatal("the close did not wait for the pass")
	case <-time.After(20 * time.Millisecond):
	}
	close(remote)
	<-closed
	if passes.Load() != 1 || runs.closed.Load() != 1 || jobs.closed.Load() != 1 {
		t.Fatalf("passes %d, runs closed %d, jobs closed %d", passes.Load(), runs.closed.Load(), jobs.closed.Load())
	}
	// A closed worker ticks nothing.
	if err := work.Tick(t.Context()); err != nil || runs.ticked.Load() != 2 {
		t.Fatalf("a tick after close answered %v after %d run ticks", err, runs.ticked.Load())
	}
}

// A failed pass of the control loop fails the worker's next tick, which stops its controller; recovery recovers the
// runs before the jobs, and stopping stops the runner.
func TestAFailedPassFailsTheWorkersNextTick(t *testing.T) {
	t.Parallel()
	runs, jobs, runner := &countingRuns{}, &countingJobs{}, &closingRunner{}
	failure := domain.NewError(domain.ProviderUnavailable)
	work := &WorkerWork{runs: runs, jobs: jobs, runner: runner, reconcile: func(context.Context) error { return failure }}
	if err := work.Recover(t.Context()); err != nil || runs.recovered.Load() != 1 || jobs.recovered.Load() != 1 {
		t.Fatalf("recovery %v", err)
	}
	if err := work.Tick(t.Context()); err != nil {
		t.Fatal(err)
	}
	eventually(t, "the failed pass", func() bool {
		work.mu.Lock()
		defer work.mu.Unlock()
		return work.failure != nil
	})
	if err := work.Tick(t.Context()); !errors.Is(err, failure) || runs.ticked.Load() != 1 {
		t.Fatalf("the next tick answered %v after %d run ticks", err, runs.ticked.Load())
	}
	if err := work.Stop(t.Context()); err != nil || runner.closed.Load() != 1 {
		t.Fatalf("stop %v", err)
	}
}

// tests/worker-controller.test.ts > local Worker startup > refuses to start in production, where nothing resident
// runs.
func TestTheWorkerRefusesToStartInProduction(t *testing.T) {
	t.Parallel()
	looked := map[string]bool{}
	_, err := RunWorker(t.Context(), func(name string) (string, bool) {
		looked[name] = true
		if name == "MILO_ENVIRONMENT" {
			return "production", true
		}
		return "", false
	})
	if errorCode(err) != domain.NotReady {
		t.Fatalf("failure %v, want not_ready", err)
	}
	// Nothing was assembled: only the environment was read.
	if len(looked) != 1 {
		t.Fatalf("read %v", looked)
	}
}

// tests/worker-controller.test.ts > local Worker startup > rejects a local Worker startup when its assembly cannot
// initialize, without its private error.
func TestAWorkerThatCannotAssembleFailsWithoutItsCause(t *testing.T) {
	t.Parallel()
	_, err := RunWorker(t.Context(), func(name string) (string, bool) {
		switch name {
		case "MILO_ENVIRONMENT":
			return "development", true
		case "MILO_DATABASE_URL":
			return "postgres://private-user:private-secret@127.0.0.1:1/milo", true
		case "MILO_ENCRYPTION_KEY":
			return "11111111111111111111111111111111111111111111111111111111111111111", true
		}
		return "", false
	})
	if !errors.Is(err, ErrWorkerStart) || err.Error() != "worker initialization failed" {
		t.Fatalf("failure %v, want the worker's start failure alone", err)
	}
}
