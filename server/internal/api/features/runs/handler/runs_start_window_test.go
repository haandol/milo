package runshandler

import (
	"context"
	"errors"
	"sync"
	"testing"
	"time"

	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// windowRunner records each execution it is asked to start (Started), then waits at gate before it would mark
// it sent and send it, as the AgentCore runner does between creating the Prepared record and marking it Sent.
// Like that runner it asks the caller, in the transaction that would mark the execution sent, whether its run
// still waits for it (Lifecycle.Sending), and sends nothing when it does not. Reading the run's executions
// again (Observe) finds the never-sent one ended, as settling a Prepared record makes it.
type windowRunner struct {
	store    *store.Store
	recorded chan string
	gate     chan struct{}

	mu   sync.Mutex
	sent []string
}

func (r *windowRunner) Readiness(context.Context) (runtimeplatform.ToolReadiness, error) {
	return runtimeplatform.ToolReadiness{}, nil
}

func (r *windowRunner) Perform(ctx context.Context, _ any, lifecycle *runtimeplatform.Lifecycle) (*runtimeplatform.WorkResult, error) {
	if lifecycle.Attach != "" {
		return nil, &runtimeplatform.InfrastructureFailure{Code: domain.NotReady}
	}
	id := "work-1"
	if _, err := lifecycle.Started(ctx, id); err != nil {
		return nil, err
	}
	r.recorded <- id
	<-r.gate
	err := r.store.Atomic(context.WithoutCancel(ctx), func(ctx context.Context) error {
		if lifecycle.Sending != nil {
			return lifecycle.Sending(ctx, id)
		}
		return nil
	})
	if err != nil {
		return nil, runtimeplatform.ErrStartRefused
	}
	r.mu.Lock()
	r.sent = append(r.sent, id)
	r.mu.Unlock()
	<-ctx.Done()
	return nil, domain.NewError(domain.Cancelled)
}

func (r *windowRunner) Assess(context.Context, *jsjson.Object, *runtimeplatform.Lifecycle) (*rt.RuntimeReviewResult, error) {
	return nil, errors.New("unexpected")
}

func (r *windowRunner) Check(context.Context, *jsjson.Object, *runtimeplatform.Lifecycle) (*rt.RuntimeCheckResult, error) {
	return nil, errors.New("unexpected")
}

func (r *windowRunner) Recover(context.Context, map[string]bool, runtimeplatform.CollectedRounds) (runtimeplatform.Recovery, error) {
	return runtimeplatform.Recovery{Terminated: true}, nil
}

func (r *windowRunner) Observe(context.Context, string, runtimeplatform.CollectedRounds) (runtimeplatform.Observation, error) {
	return runtimeplatform.Ended, nil
}

func (r *windowRunner) sends() int {
	r.mu.Lock()
	defer r.mu.Unlock()
	return len(r.sent)
}

// specs/run-machine finding 1, the trace through the dispatcher: a step records its execution; before it is
// sent, the run's cancellation is recorded, the dispatcher records its end as unconfirmed and, reading its
// executions again, confirms that end (cancelled). The step that still holds the run then sends nothing, and its
// late outcome does not turn the cancelled run back to unknown.
func TestAnExecutionIsNeverSentForWorkWhoseEndWasConfirmedMeanwhile(t *testing.T) {
	w := newRaceWorld(t, conducted("conductor"))
	runner := &windowRunner{store: w.w.Store, recorded: make(chan string, 1), gate: make(chan struct{})}
	w.w.Ctx.Runner = runner
	done := make(chan error, 1)
	go func() {
		_, err := w.runs.Advance(context.Background(), w.runID, "conductor", 60_000)
		done <- err
	}()
	select {
	case <-runner.recorded:
	case <-time.After(10 * time.Second):
		t.Fatal("the step recorded no execution")
	}
	// Another process: the cancellation, recorded after its grace already passed (its notice lost), the
	// dispatcher's judgement that nothing follows the work, and its confirmation of the end.
	now := float64(w.w.Now())
	w.edit(func(run *jsjson.Object) {
		run.Set("cancelRequested", true).Set("cancelRequestedAt", now-50_000).Set("stage", "stopping")
	})
	dispatcher := w.service()
	dispatcher.UnconfirmedEnd(context.Background(), w.runID)
	if err := dispatcher.ConfirmEnds(context.Background()); err != nil {
		t.Fatal(err)
	}
	if run := w.run(); run.Status != cstore.RunStatusCancelled {
		t.Fatalf("the confirmed end left status %s stage %s", run.Status, run.Stage)
	}
	confirmed := w.run()
	close(runner.gate)
	select {
	case <-done:
	case <-time.After(30 * time.Second):
		t.Fatal("the step never ended")
	}
	if err := w.runs.Idle(context.Background()); err != nil {
		t.Fatal(err)
	}
	if run := w.run(); runner.sends() != 0 || run.Status != cstore.RunStatusCancelled || run.Stage != confirmed.Stage {
		t.Fatalf("sent %d, status %s stage %s (confirmed %s %s)", runner.sends(), run.Status, run.Stage, confirmed.Status,
			confirmed.Stage)
	}
}

// A step's late outcome never rewrites an end someone else recorded: a cancelled run, whose end the dispatcher
// confirmed, stays cancelled when the step's grace ends with the end unconfirmed (it does not turn unknown).
func TestALateUnconfirmedOutcomeNeverRewritesAnEndedRun(t *testing.T) {
	w := newRaceWorld(t, conducted("conductor"))
	ended := w.edit(func(run *jsjson.Object) {
		run.Set("status", string(cstore.RunStatusCancelled)).Set("stage", "cancelled").Set("cancelRequested", true).
			Set("activeSince", nil)
	})
	if _, err := w.runs.recordFailedEnd(context.Background(), w.runID, domain.NewError(domain.OutcomeUnknown)); err != nil {
		t.Fatal(err)
	}
	if run := w.run(); run.Status != cstore.RunStatusCancelled || run.Revision != ended.Revision {
		t.Fatalf("status %s stage %s, revision %v (ended at %v)", run.Status, run.Stage, run.Revision, ended.Revision)
	}
}
