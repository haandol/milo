package runtimeplatform

import (
	"context"
	"encoding/json"
	"errors"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// The start window (specs/run-machine finding 1): a step records its execution as Prepared, then marks it Sent
// and sends it. Another process may settle that Prepared record as never started in between — a later step that
// follows the recorded execution (a Step Functions task retried while this invocation still runs), or the read
// of a run's executions that confirms an unclear end. The late step must then send nothing.

// recordingStore is the fixture's store calling created with the id of each execution record a transaction
// creates, once that transaction committed: right after a call recorded its execution and before it marks it
// sent, where another process may settle the record.
type recordingStore struct {
	*store.Store
	created func(id string)
}

type createdKey struct{}

func (s recordingStore) Atomic(ctx context.Context, operation func(ctx context.Context) error) error {
	var id string
	if err := s.Store.Atomic(ctx, func(ctx context.Context) error {
		id = ""
		return operation(context.WithValue(ctx, createdKey{}, &id))
	}); err != nil {
		return err
	}
	if id != "" {
		s.created(id)
	}
	return nil
}

func (s recordingStore) Put(ctx context.Context, kind store.Kind, value json.RawMessage, expected int64) (json.RawMessage, error) {
	stored, err := s.Store.Put(ctx, kind, value, expected)
	if into, ok := ctx.Value(createdKey{}).(*string); ok && err == nil && kind == executions && expected == 0 {
		var record struct {
			ID string `json:"id"`
		}
		_ = json.Unmarshal(stored, &record)
		*into = record.ID
	}
	return stored, err
}

// recordingRunner is the fixture's runner on its store with created called once each of its calls recorded its
// execution.
func (f *runnerFixture) recordingRunner(created func(id string)) *AgentCoreRunner {
	runner := NewAgentCoreRunner(recordingStore{f.store, created}, f.artifacts, f.protocol, f.authority.authorize,
		RunnerOptions{Capacity: 2})
	runner.poll = testPoll
	f.t.Cleanup(func() { _ = runner.Close() })
	return runner
}

func TestAStepSendsNothingOnceALaterStepSettledItsRecordAsNeverStarted(t *testing.T) {
	f := newRunnerFixture(t)
	later := newLifecycle(60_000, nil)
	var attached error
	runner := f.recordingRunner(func(id string) {
		// The retried task's invocation takes the run and follows the recorded execution: it is still Prepared,
		// so it settles it and answers an infrastructure failure, and its run waits for a retry.
		_, attached = f.newRunner(nil).Perform(background(), fixtureWork("change", 60_000), later.attach(id))
	})
	_, err := runner.Perform(background(), fixtureWork("change", 60_000), newLifecycle(60_000, nil).value)
	if !IsInfrastructureFailure(attached) {
		t.Fatalf("the later step answered %v", attached)
	}
	if !errors.Is(err, ErrStartRefused) {
		t.Fatalf("the late step answered %v", err)
	}
	wantCode(t, err, domain.Conflict)
	record := f.record()
	if f.protocol.startCount() != 0 || record.State != cstore.Finished || !record.Terminated {
		t.Fatalf("starts %d, record %s", f.protocol.startCount(), show(record))
	}
}

func TestAStepSendsNothingOnceReadingItsRunsExecutionsSettledItsRecord(t *testing.T) {
	f := newRunnerFixture(t)
	var seen Observation
	var observed error
	runner := f.recordingRunner(func(string) {
		// ConfirmEnds reads the executions of the run it marked as having an unconfirmed end: the never-sent one
		// is settled, and the run's end counts as established.
		seen, observed = f.newRunner(nil).Observe(background(), "run", nil)
	})
	_, err := runner.Perform(background(), fixtureWork("change", 60_000), newLifecycle(60_000, nil).value)
	if observed != nil || seen != Ended {
		t.Fatalf("observed %s, %v", seen, observed)
	}
	if !errors.Is(err, ErrStartRefused) {
		t.Fatalf("the late step answered %v", err)
	}
	record := f.record()
	if f.protocol.startCount() != 0 || record.State != cstore.Finished || !record.Terminated {
		t.Fatalf("starts %d, record %s", f.protocol.startCount(), show(record))
	}
}

func TestARecordMarkedSentIsNeverSettledAsNeverStarted(t *testing.T) {
	f := newRunnerFixture(t)
	var prepared *cstore.RuntimeExecution
	runner := f.recordingRunner(func(string) {
		records := f.records()
		prepared = &records[0]
	})
	if _, err := runner.Perform(background(), fixtureWork("change", 60_000), newLifecycle(60_000, nil).value); err != nil {
		t.Fatal(err)
	}
	// A settlement that read the record while it was Prepared lands after the step marked it sent: it changes
	// nothing.
	before := f.record()
	closed, err := f.runner.closeUnsent(background(), prepared)
	if err != nil || closed {
		t.Fatalf("closed %v, %v", closed, err)
	}
	if after := f.record(); after.Revision != before.Revision || f.protocol.startCount() != 1 {
		t.Fatalf("before %s, after %s", show(before), show(after))
	}
}

func TestARunThatNoLongerAwaitsTheExecutionSendsNothing(t *testing.T) {
	f := newRunnerFixture(t)
	lifecycle := newLifecycle(60_000, nil).value
	lifecycle.Sending = func(context.Context, string) error { return domain.NewError(domain.Conflict) }
	_, err := f.runner.Perform(background(), fixtureWork("change", 60_000), lifecycle)
	if !errors.Is(err, ErrStartRefused) {
		t.Fatalf("answered %v", err)
	}
	if record := f.record(); f.protocol.startCount() != 0 || record.State == cstore.RuntimeExecutionStateSent {
		t.Fatalf("starts %d, record %s", f.protocol.startCount(), show(record))
	}
}

// The late step shares its session with the execution the later step then started, so it leaves the session alone:
// a step retry never stops a session in progress (specs/session-share, session-finding-overtaken-stop).
func TestAnOvertakenStepLeavesTheSessionItsRequestShares(t *testing.T) {
	round := func() *jsjson.Object { return withRequest(fixtureWork("change", 60_000), "request-1") }
	for _, overtaken := range []string{"before its execution is recorded", "after its execution is recorded"} {
		t.Run(overtaken, func(t *testing.T) {
			t.Parallel()
			f := newRunnerFixture(t)
			f.protocol.setAutoComplete(false)
			start := func() {
				later := newLifecycle(60_000, background())
				later.value.Glance = true
				if _, err := f.newRunner(nil).Perform(background(), round(), later.value); !errors.Is(err, ErrWorkDetached) {
					t.Errorf("the later step answered %v", err)
				}
			}
			late, runner := newLifecycle(60_000, nil), f.runner
			if overtaken == "before its execution is recorded" {
				late.value.Started = func(context.Context, string) (float64, error) {
					start()
					return 0, domain.NewError(domain.Conflict)
				}
			} else {
				runner = f.recordingRunner(func(id string) {
					_, err := f.newRunner(nil).Perform(background(), round(), newLifecycle(60_000, nil).attach(id))
					if !IsInfrastructureFailure(err) {
						t.Errorf("following the unsent execution answered %v", err)
					}
					start()
				})
			}
			_, err := runner.Perform(background(), round(), late.value)
			wantCode(t, err, domain.Conflict)
			if f.protocol.startCount() != 1 || len(f.protocol.stopped()) != 0 {
				t.Fatalf("starts %v, stops %v", f.protocol.startIDs(), f.protocol.stopped())
			}
		})
	}
}
