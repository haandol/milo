package runtimeplatform

import (
	"context"
	"errors"
	"slices"
	"sync/atomic"
	"testing"

	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
)

// contendedStore is a store losing its transactions to other writers while contended is above zero,
// one each.
type contendedStore struct {
	ExecutionStore
	contended *atomic.Int32
}

func (s contendedStore) Atomic(ctx context.Context, operation func(ctx context.Context) error) error {
	if s.contended.Add(-1) >= 0 {
		return &domain.WriteContention{}
	}
	return s.ExecutionStore.Atomic(ctx, operation)
}

func (f *runnerFixture) contendedRunner() (*AgentCoreRunner, *atomic.Int32) {
	contended := &atomic.Int32{}
	runner := NewAgentCoreRunner(contendedStore{f.store, contended}, f.artifacts, f.protocol, f.authority.authorize,
		RunnerOptions{Capacity: 2})
	runner.poll = testPoll
	f.t.Cleanup(func() { _ = runner.Close() })
	return runner, contended
}

// The work a step follows outlives the contention its own records meet: it is neither cancelled nor given up,
// and its result is collected.
func TestAFollowedExecutionOutlivesTheContentionOfItsRecord(t *testing.T) {
	t.Parallel()
	f := newRunnerFixture(t)
	workID, _ := startedAndLeft(t, f)
	runner, contended := f.contendedRunner()
	// Its first status read fails, so the step writes that the execution is unknown, and loses that write twice.
	var reads atomic.Int32
	f.protocol.setHandler(func(call invocation) (Reply, error) {
		if call.control.Operation == rt.Status && reads.Add(1) <= 4 {
			return Reply{}, domain.NewError(domain.ProviderUnavailable)
		}
		return f.protocol.normal(call)
	})
	contended.Store(2)
	done := async(func() (*WorkResult, error) {
		return runner.Perform(background(), fixtureWork("change", 60_000), newLifecycle(60_000, nil).attach(workID))
	})
	eventually(t, func() bool { return reads.Load() > 4 })
	contended.Store(3)
	if _, err := f.protocol.complete(workID, nil, true); err != nil {
		t.Fatal(err)
	}
	if result := wait(t, done); result.err != nil || result.value.WorkID != workID {
		t.Fatalf("result = %+v", result)
	}
	if slices.Contains(f.protocol.operations(), string(rt.Cancel)) || f.protocol.startCount() != 1 {
		t.Fatalf("operations = %v, starts = %d", f.protocol.operations(), f.protocol.startCount())
	}
	if record := f.record(); record.State != cstore.Finished || record.Collected == nil || !*record.Collected {
		t.Fatalf("record = %s", show(record))
	}
}

// An execution whose sent mark was lost to contention never started: the call answers the contention, not a
// refused start, and following it later is an infrastructure failure, which starts the round again.
func TestAStartWhoseSentMarkIsContendedSendsNothingAndIsStartedAgain(t *testing.T) {
	t.Parallel()
	f := newRunnerFixture(t)
	runner, contended := f.contendedRunner()
	steps := newLifecycle(60_000, nil)
	// Only the transaction after the one that records the execution loses.
	runner.store = contendedStore{recordingStore{f.store, func(string) { contended.Store(1) }}, contended}
	_, err := runner.Perform(background(), fixtureWork("change", 60_000), steps.value)
	if !domain.Contended(err) || errors.Is(err, ErrStartRefused) || f.protocol.startCount() != 0 {
		t.Fatalf("err = %v, starts = %d", err, f.protocol.startCount())
	}
	workID := f.record().ID
	_, err = f.runner.Perform(background(), fixtureWork("change", 60_000), newLifecycle(60_000, nil).attach(workID))
	if !IsInfrastructureFailure(err) || f.protocol.startCount() != 0 {
		t.Fatalf("following it answered %v, starts = %d", err, f.protocol.startCount())
	}
	if slices.Contains(f.protocol.operations(), string(rt.Status)) {
		t.Fatal("an execution that was never sent was read from its session")
	}
}
