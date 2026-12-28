package runtimeplatform

import (
	"context"
	"errors"
	"reflect"
	"slices"
	"sync"
	"testing"
	"time"

	"github.com/haandol/milo/server/internal/domain/telemetry"

	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

func liveWork() *jsjson.Object {
	return savedExecution("live-work", "state", "running", "startedAt", 5)
}

// Following a run after a controller restart.

func TestAFollowedExecutionKeepsRunningAndIsNamedWithoutBeingCancelledOrStopped(t *testing.T) {
	f := newRunnerFixture(t)
	f.put(liveWork())
	recovered, err := f.runner.Recover(background(), map[string]bool{"live-work": true}, nil)
	if err != nil || !reflect.DeepEqual(recovered, Recovery{Terminated: true, Followed: []string{"live-work"}}) {
		t.Fatalf("recovery = %+v, %v", recovered, err)
	}
	if len(f.protocol.operations()) != 0 || len(f.protocol.stopped()) != 0 {
		t.Fatal("the followed execution was touched")
	}
	// An execution no run follows is recovered as before: it stays uncertain until it ends.
	recovered, err = f.runner.Recover(background(), map[string]bool{"another-work": true}, nil)
	if err != nil || !reflect.DeepEqual(recovered, Recovery{Followed: []string{}}) {
		t.Fatalf("recovery = %+v, %v", recovered, err)
	}
}

func TestAFollowedExecutionIsCollectedAsTheSameRoundsResultWithoutNewGrantsOrStart(t *testing.T) {
	f := newRunnerFixture(t)
	record := liveWork()
	f.put(record)
	if _, err := f.runner.Recover(background(), map[string]bool{"live-work": true}, nil); err != nil {
		t.Fatal(err)
	}
	f.setOutputOf(record)
	steps := newLifecycle(60_000, nil)
	result, err := f.runner.Perform(background(), fixtureWork("change", 60_000), steps.attach("live-work"))
	if err != nil || result.Candidate.Kind != "change" || result.WorkID != "live-work" {
		t.Fatalf("result = %+v, %v", result, err)
	}
	if len(steps.startedIDs()) != 0 || f.protocol.startCount() != 0 || f.artifacts.prepared() != 0 {
		t.Fatal("following started work again")
	}
	if stored := f.record(); stored.ID != "live-work" || stored.State != cstore.Finished || !stored.Terminated {
		t.Fatalf("record = %s", show(stored))
	}
	// An output without model calls reports none.
	if len(steps.reported()) != 0 {
		t.Fatalf("reported = %+v", steps.reported())
	}
}

func TestTheRoundsModelCallsGoToTheCallsLifecycleForTheAgentTrace(t *testing.T) {
	f := newRunnerFixture(t)
	record := liveWork()
	f.put(record)
	if _, err := f.runner.Recover(background(), map[string]bool{"live-work": true}, nil); err != nil {
		t.Fatal(err)
	}
	written, calls := modelCalls(t)
	f.setOutputOf(record, "modelCalls", written)
	steps := newLifecycle(60_000, nil)
	result, err := f.runner.Perform(background(), fixtureWork("change", 60_000), steps.attach("live-work"))
	if err != nil || result.WorkID != "live-work" {
		t.Fatalf("result = %+v, %v", result, err)
	}
	want := []ModelCallRound{{WorkID: "live-work", Model: ref("fixture-model"), Calls: calls}}
	if !reflect.DeepEqual(steps.reported(), want) {
		t.Fatalf("reported = %+v", steps.reported())
	}
}

// A call that ends with its step.

// startedAndLeft starts an execution of run "run" and leaves it running, as a step whose slice ended does.
func startedAndLeft(t *testing.T, f *runnerFixture) (string, *lifecycle) {
	t.Helper()
	f.protocol.setAutoComplete(false)
	detach, end := context.WithCancel(context.Background())
	steps := newLifecycle(60_000, detach)
	done := async(func() (*WorkResult, error) {
		return f.runner.Perform(background(), fixtureWork("change", 60_000), steps.value)
	})
	eventually(t, func() bool { return f.protocol.startCount() == 1 })
	end()
	if result := wait(t, done); !errors.Is(result.err, ErrWorkDetached) {
		t.Fatalf("result = %+v", result)
	}
	f.protocol.resetCalls()
	return f.protocol.startIDs()[0], steps
}

func TestAStartedExecutionIsLeftRunningUntouchedAndALaterStepCollectsTheSameResult(t *testing.T) {
	f := newRunnerFixture(t)
	workID, first := startedAndLeft(t, f)
	// The caller recorded the execution before it was sent, and the step's end neither cancelled nor stopped it.
	if !reflect.DeepEqual(first.startedIDs(), []string{workID}) || len(f.protocol.stopped()) != 0 {
		t.Fatalf("started = %v, stops = %v", first.startedIDs(), f.protocol.stopped())
	}
	if record := f.record(); record.ID != workID || record.Terminated {
		t.Fatalf("record = %s", show(record))
	}
	if _, err := f.protocol.complete(workID, nil, true); err != nil {
		t.Fatal(err)
	}
	later := newLifecycle(60_000, nil)
	result, err := f.runner.Perform(background(), fixtureWork("change", 60_000), later.attach(workID))
	if err != nil || result.WorkID != workID || result.Candidate.Kind != "change" {
		t.Fatalf("result = %+v, %v", result, err)
	}
	// Following it again prepared no grants, sent no start and reported no new start.
	if f.protocol.startCount() != 1 || f.artifacts.prepared() != 1 || later.waits() != 0 || len(later.startedIDs()) != 0 {
		t.Fatal("following started the work again")
	}
	if slices.Contains(f.protocol.operations(), string(rt.Cancel)) {
		t.Fatal("the execution was cancelled")
	}
	if record := f.record(); record.State != cstore.Finished || !record.Terminated {
		t.Fatalf("record = %s", show(record))
	}
}

func TestFollowingGoesOnWhenAuthorityCannotBeReadOnceAndNeitherCancelsNorStops(t *testing.T) {
	f := newRunnerFixture(t)
	f.protocol.setAutoComplete(false)
	detach, end := context.WithCancel(context.Background())
	defer end()
	done := async(func() (*WorkResult, error) {
		return f.runner.Perform(background(), fixtureWork("change", 60_000), newLifecycle(60_000, detach).value)
	})
	eventually(t, func() bool { return f.protocol.startCount() == 1 })
	workID := f.protocol.startIDs()[0]
	// The canonical store is briefly unreachable while the step re-checks authority.
	checks := f.authority.count()
	var once sync.Once
	f.authority.set(func(context.Context, Scope) error {
		var err error
		once.Do(func() { err = errors.New("connection terminated unexpectedly") })
		return err
	})
	eventually(t, func() bool { return f.authority.count() > checks+1 })
	_, _ = f.protocol.complete(workID, nil, true)
	result := wait(t, done)
	if result.err != nil || result.value.WorkID != workID {
		t.Fatalf("result = %+v", result)
	}
	if f.protocol.count(rt.Cancel) != 0 || f.record().State != cstore.Finished {
		t.Fatal("the work was cancelled or not collected")
	}
}

func TestAReCheckThatRefusesAuthorityStopsTheWork(t *testing.T) {
	f := newRunnerFixture(t)
	f.protocol.setAutoComplete(false)
	done := async(func() (*WorkResult, error) {
		return f.runner.Perform(background(), fixtureWork("change", 60_000), newLifecycle(60_000, nil).value)
	})
	eventually(t, func() bool { return f.protocol.startCount() == 1 })
	f.authority.set(func(context.Context, Scope) error { return domain.NewError(domain.Forbidden) })
	if wait(t, done).err == nil || f.protocol.count(rt.Cancel) == 0 {
		t.Fatal("the refused work was not stopped")
	}
}

func TestAnExecutionWhoseSessionAReleaseReplacedIsAnInfrastructureFailureThatEndsItsRecord(t *testing.T) {
	f := newRunnerFixture(t)
	f.put(savedExecution("replaced-session", "state", "running", "startedAt", 5))
	// The session now runs another revision, which refuses the exact status of this one outright.
	f.protocol.setHandler(func(invocation) (Reply, error) {
		return Reply{}, &TransportFailure{Code: domain.NotReady, RejectionConfirmed: true}
	})
	_, err := f.runner.Perform(timeout(t, 10*time.Second), fixtureWork("change", 60_000), newLifecycle(60_000, nil).attach("replaced-session"))
	if !IsInfrastructureFailure(err) {
		t.Fatalf("failure = %v", err)
	}
	if record := f.record(); record.State != cstore.Finished || !record.Terminated {
		t.Fatalf("record = %s", show(record))
	}
}

func TestNothingStartsOnceTheStepAlreadyEndedBeforeTheStart(t *testing.T) {
	f := newRunnerFixture(t)
	detach, end := context.WithCancel(context.Background())
	end()
	steps := newLifecycle(60_000, detach)
	if _, err := f.runner.Perform(background(), fixtureWork("change", 60_000), steps.value); !errors.Is(err, ErrWorkDetached) {
		t.Fatalf("failure = %v", err)
	}
	if f.protocol.startCount() != 0 || len(steps.startedIDs()) != 0 || len(f.records()) != 0 {
		t.Fatal("work started after its step ended")
	}
}

func TestAnExecutionRecordedButNeverSentIsAnInfrastructureFailure(t *testing.T) {
	f := newRunnerFixture(t)
	f.put(savedExecution("unsent", "state", "prepared"))
	_, err := f.runner.Perform(background(), fixtureWork("change", 60_000), newLifecycle(60_000, nil).attach("unsent"))
	if !IsInfrastructureFailure(err) {
		t.Fatalf("failure = %v", err)
	}
	if record := f.record(); len(f.protocol.operations()) != 0 || record.State != cstore.Finished || !record.Terminated {
		t.Fatalf("calls = %v, record = %s", f.protocol.operations(), show(record))
	}
}

func TestAFollowedExecutionWhoseCallerAlreadyStoppedIsCancelledNotLeftUnwatched(t *testing.T) {
	f := newRunnerFixture(t)
	record := liveWork()
	f.put(record)
	f.protocol.setState("live-work", func(state *rt.RuntimeObservation) { *state = observing(record) })
	f.protocol.setHandler(func(call invocation) (Reply, error) {
		if call.control.Operation == rt.Cancel {
			cancelled, _ := f.protocol.state("live-work")
			cancelled.State, cancelled.Terminated = rt.RuntimeObservationStateCancelled, true
			f.setOutputOf(record, "error", "cancelled")
			f.protocol.setState("live-work", func(state *rt.RuntimeObservation) { *state = cancelled; state.Upload = nil })
			return Reply{Observation: &cancelled}, nil
		}
		state, _ := f.protocol.state("live-work")
		return Reply{Observation: &state}, nil
	})
	stopped, stop := context.WithCancel(context.Background())
	stop()
	// The cancelled execution's own result comes back as an interrupted round, like any cancelled call.
	result, err := f.runner.Perform(stopped, fixtureWork("change", 60_000), newLifecycle(60_000, nil).attach("live-work"))
	if err != nil || result.WorkID != "live-work" || result.Interrupted == nil || !*result.Interrupted {
		t.Fatalf("result = %+v, %v", result, err)
	}
	if f.protocol.count(rt.Cancel) == 0 {
		t.Fatal("the execution was not cancelled")
	}
}

func TestAnExecutionIsFollowedAgainWithoutWaitingForAFreeSessionSinceItHoldsOne(t *testing.T) {
	f := newRunnerFixture(t)
	for _, id := range []string{"held-a", "held-b"} {
		f.put(savedExecution(id, "state", "running", "startedAt", 5))
	}
	f.setOutputOf(savedExecution("held-a"))
	// Both installation sessions are taken, one of them by the execution being followed.
	result, err := f.runner.Perform(timeout(t, 5*time.Second), fixtureWork("change", 60_000), newLifecycle(60_000, nil).attach("held-a"))
	if err != nil || result.WorkID != "held-a" {
		t.Fatalf("result = %+v, %v", result, err)
	}
}

// A step whose slice ended before it reached the work.

func TestALateStepStillCollectsAResultThatIsAlreadyThereInsteadOfDetaching(t *testing.T) {
	f := newRunnerFixture(t)
	workID, _ := startedAndLeft(t, f)
	_, _ = f.protocol.complete(workID, nil, true)
	late, end := context.WithCancel(context.Background())
	end()
	result, err := f.runner.Perform(background(), fixtureWork("change", 60_000), newLifecycle(60_000, late).attach(workID))
	if err != nil || result.WorkID != workID || result.Candidate.Kind != "change" {
		t.Fatalf("result = %+v, %v", result, err)
	}
	if operations := f.protocol.operations(); slices.Contains(operations, "start") || slices.Contains(operations, "cancel") {
		t.Fatalf("calls = %v", operations)
	}
}

func TestALateStepDetachesAfterOneReadWhileTheWorkStillRuns(t *testing.T) {
	f := newRunnerFixture(t)
	workID, _ := startedAndLeft(t, f)
	late, end := context.WithCancel(context.Background())
	end()
	if _, err := f.runner.Perform(background(), fixtureWork("change", 60_000), newLifecycle(60_000, late).attach(workID)); !errors.Is(err, ErrWorkDetached) {
		t.Fatalf("failure = %v", err)
	}
	if operations := f.protocol.operations(); !reflect.DeepEqual(operations, []string{"status"}) {
		t.Fatalf("calls = %v", operations)
	}
	if record := f.record(); record.Terminated || len(f.protocol.stopped()) != 0 {
		t.Fatalf("record = %s, stops = %v", show(record), f.protocol.stopped())
	}
}

// A glancing step: a conductor step, whose slice never ends within these tests, ends once the work answers that it
// runs on.

func glancing(t *testing.T) *lifecycle {
	t.Helper()
	detach, end := context.WithCancel(context.Background())
	t.Cleanup(end)
	steps := newLifecycle(60_000, detach)
	steps.value.Glance = true
	return steps
}

func TestAGlancingStepEndsOnceTheWorkItStartedAnswersThatItRuns(t *testing.T) {
	f := newRunnerFixture(t)
	f.protocol.setAutoComplete(false)
	steps := glancing(t)
	if _, err := f.runner.Perform(background(), fixtureWork("change", 60_000), steps.value); !errors.Is(err, ErrWorkDetached) {
		t.Fatalf("failure = %v", err)
	}
	// One start and one status read, and the work keeps running for the next step.
	if f.protocol.startCount() != 1 || f.protocol.count(rt.Status) != 1 || slices.Contains(f.protocol.operations(), string(rt.Cancel)) {
		t.Fatalf("calls = %v", f.protocol.operations())
	}
	if record := f.record(); record.Terminated || len(f.protocol.stopped()) != 0 || len(steps.startedIDs()) != 1 {
		t.Fatalf("record = %s, stops = %v", show(record), f.protocol.stopped())
	}
}

func TestAGlancingStepReadsTheRunningWorkItFollowsOnce(t *testing.T) {
	f := newRunnerFixture(t)
	workID, _ := startedAndLeft(t, f)
	if _, err := f.runner.Perform(background(), fixtureWork("change", 60_000), glancing(t).attach(workID)); !errors.Is(err, ErrWorkDetached) {
		t.Fatalf("failure = %v", err)
	}
	if operations := f.protocol.operations(); !reflect.DeepEqual(operations, []string{"status"}) {
		t.Fatalf("calls = %v", operations)
	}
	if record := f.record(); record.Terminated || len(f.protocol.stopped()) != 0 {
		t.Fatalf("record = %s, stops = %v", show(record), f.protocol.stopped())
	}
}

func TestAGlancingStepCollectsWorkThatEndedInsteadOfDetaching(t *testing.T) {
	f := newRunnerFixture(t)
	workID, _ := startedAndLeft(t, f)
	if _, err := f.protocol.complete(workID, nil, true); err != nil {
		t.Fatal(err)
	}
	result, err := f.runner.Perform(background(), fixtureWork("change", 60_000), glancing(t).attach(workID))
	if err != nil || result.WorkID != workID || result.Candidate.Kind != "change" {
		t.Fatalf("result = %+v, %v", result, err)
	}
}

func TestAGlancingStepGoesOnReadingWhileTheSessionLeavesItsReadsUnanswered(t *testing.T) {
	f := newRunnerFixture(t)
	workID, _ := startedAndLeft(t, f)
	var mu sync.Mutex
	unanswered := 2
	f.protocol.setHandler(func(call invocation) (Reply, error) {
		mu.Lock()
		silent := call.control.Operation == rt.Status && unanswered > 0
		if silent {
			unanswered--
		}
		mu.Unlock()
		if silent {
			return Reply{}, domain.NewError(domain.ProviderUnavailable)
		}
		return f.protocol.normal(call)
	})
	if _, err := f.runner.Perform(background(), fixtureWork("change", 60_000), glancing(t).attach(workID)); !errors.Is(err, ErrWorkDetached) {
		t.Fatalf("failure = %v", err)
	}
	// The step reads on while the session leaves its reads unanswered, which the stall judgement counts, and the
	// first answer ends both that count and the step.
	if f.protocol.count(rt.Status) != 3 || len(f.protocol.stopped()) != 0 {
		t.Fatalf("calls = %v", f.protocol.operations())
	}
	if span, ok := f.record().Unanswered.Get(); ok && span.MS != 0 {
		t.Fatalf("record = %s", show(f.rawRecords()[0]))
	}
}

// Reading a run whose end could not be confirmed again.

func TestAnExecutionEndedByItsOutputIsConfirmedWithoutStartCancelOrStop(t *testing.T) {
	f := newRunnerFixture(t)
	workID, _ := startedAndLeft(t, f)
	_, _ = f.protocol.complete(workID, nil, true)
	if seen, err := f.runner.Observe(background(), "run", nil); err != nil || seen != Ended {
		t.Fatalf("observation = %v, %v", seen, err)
	}
	if len(f.protocol.operations()) != 0 || len(f.protocol.stopped()) != 0 {
		t.Fatal("the read sent a control")
	}
	if record := f.record(); record.ID != workID || record.State != cstore.Finished || !record.Terminated {
		t.Fatalf("record = %s", show(record))
	}
}

func TestAnExecutionWhoseTerminationTheRuntimeReportsIsConfirmedByItsStatusAlone(t *testing.T) {
	f := newRunnerFixture(t)
	workID, _ := startedAndLeft(t, f)
	// The runtime reports the work ended while its output is not uploaded yet.
	_, _ = f.protocol.complete(workID, nil, false)
	f.artifacts.setOutput(objectKey(workID, "output"), nil)
	if seen, err := f.runner.Observe(background(), "run", nil); err != nil || seen != Ended {
		t.Fatalf("observation = %v, %v", seen, err)
	}
	if operations := f.protocol.operations(); !reflect.DeepEqual(operations, []string{"status"}) || len(f.protocol.stopped()) != 0 {
		t.Fatalf("calls = %v", operations)
	}
	if record := f.record(); !record.Terminated {
		t.Fatalf("record = %s", show(record))
	}
}

func TestReadingAgainAnswersRunningWhileTheWorkRunsAndUnknownWhenItCannotBeRead(t *testing.T) {
	f := newRunnerFixture(t)
	workID, _ := startedAndLeft(t, f)
	if seen, _ := f.runner.Observe(background(), "run", nil); seen != Running {
		t.Fatalf("observation = %v", seen)
	}
	f.protocol.setHandler(func(invocation) (Reply, error) {
		return Reply{}, &TransportFailure{Code: domain.ProviderUnavailable}
	})
	if seen, _ := f.runner.Observe(background(), "run", nil); seen != Unknown {
		t.Fatalf("observation = %v", seen)
	}
	if operations := f.protocol.operations(); !reflect.DeepEqual(operations, []string{"status", "status"}) || len(f.protocol.stopped()) != 0 {
		t.Fatalf("calls = %v", operations)
	}
	if record := f.record(); record.ID != workID || record.Terminated {
		t.Fatalf("record = %s", show(record))
	}
	// Another run's executions are not read.
	f.protocol.resetCalls()
	if seen, _ := f.runner.Observe(background(), "another-run", nil); seen != Ended || len(f.protocol.operations()) != 0 {
		t.Fatalf("observation = %v, calls = %v", seen, f.protocol.operations())
	}
}

func TestAnUnresolvedExecutionsPlaceIsFreedOnceAnotherProcessClosedItsRecord(t *testing.T) {
	f := newRunnerFixture(t)
	workID, _ := startedAndLeft(t, f)
	// A sweep cannot confirm its end: the cancellation is acknowledged, the work keeps running.
	f.protocol.setHandler(func(call invocation) (Reply, error) {
		if call.control.Operation == rt.Cancel {
			state, _ := f.protocol.state(workID)
			return Reply{Observation: &state}, nil
		}
		return f.protocol.normal(call)
	})
	if err := f.runner.Sweep(background(), map[string]bool{}, 0, nil); err != nil {
		t.Fatal(err)
	}
	if record := f.record(); record.Terminated {
		t.Fatalf("record = %s", show(record))
	}
	// An administrator settled its end, which closed the record: the place is free for new work.
	closed := f.rawRecords()[0].Clone().Set("state", "finished").Set("terminated", true)
	revision, _ := closed.Number("revision")
	if err := f.store.Atomic(background(), func(ctx context.Context) error {
		_, err := f.store.Put(ctx, executions, jsjson.MustStringify(closed), int64(revision))
		return err
	}); err != nil {
		t.Fatal(err)
	}
	f.protocol.setHandler(nil)
	// Of the two places, a new execution that keeps running takes one ...
	holding := async(func() (*WorkResult, error) {
		return f.runner.Perform(timeout(t, 10*time.Second), fixtureWork("change", 60_000), nil)
	})
	eventually(t, func() bool { return f.protocol.startCount() == 2 })
	// ... and the other, which the closed execution no longer takes, is free for one more at the same time.
	f.protocol.setAutoComplete(true)
	if result, err := f.runner.Perform(timeout(t, 3*time.Second), fixtureWork("change", 60_000), nil); err != nil || result.Candidate.Kind != "change" {
		t.Fatalf("result = %+v, %v", result, err)
	}
	if f.protocol.startCount() != 3 {
		t.Fatalf("starts = %d", f.protocol.startCount())
	}
	_, _ = f.protocol.complete(f.protocol.startIDs()[1], nil, true)
	if result := wait(t, holding); result.err != nil || result.value.Candidate.Kind != "change" {
		t.Fatalf("result = %+v", result)
	}
}

// Ending executions no step follows any more.

func TestAnOldExecutionInARequestsSharedSessionIsCancelledWithoutStoppingTheRoundRunningThere(t *testing.T) {
	f := newRunnerFixture(t)
	session := ChangeSession("project", "request-1")
	// An earlier execution of the same request, never confirmed ended, that no run follows any more.
	f.put(savedExecution("earlier", "sessionId", session, "state", "running", "startedAt", 5))
	f.protocol.setAutoComplete(false)
	round := async(func() (*WorkResult, error) {
		return f.runner.Perform(background(), withRequest(fixtureWork("change", 60_000), "request-1"), nil)
	})
	eventually(t, func() bool { return f.protocol.startCount() == 1 })
	current := f.protocol.startIDs()[0]
	if f.protocol.startOf(current).sessionID != session {
		t.Fatal("the round runs in another session")
	}
	// The dispatcher's pass runs in another process: its runner shares the store and runtime, not memory.
	dispatcher := f.newRunner(nil)
	if err := dispatcher.Sweep(background(), map[string]bool{current: true}, 5*60_000, nil); err != nil {
		t.Fatal(err)
	}
	if slices.Contains(f.protocol.stopped(), session) {
		t.Fatal("the shared session was stopped")
	}
	if state, _ := f.protocol.state(current); state.Terminated {
		t.Fatal("the current round was ended")
	}
	_, _ = f.protocol.complete(current, nil, true)
	if result := wait(t, round); result.err != nil || result.value.WorkID != current {
		t.Fatalf("result = %+v", result)
	}
}

func TestAnOldExecutionWhoseResultIsThereIsClosedAndItsOwnSessionStopped(t *testing.T) {
	f := newRunnerFixture(t)
	record := savedExecution("ended-long-ago", "state", "running", "startedAt", 5)
	f.put(record)
	f.setOutputOf(record)
	if err := f.runner.Sweep(background(), map[string]bool{}, 5*60_000, nil); err != nil {
		t.Fatal(err)
	}
	if stored := f.record(); stored.State != cstore.Finished || !stored.Terminated {
		t.Fatalf("record = %s", show(stored))
	}
	if !slices.Contains(f.protocol.stopped(), "milo-work-ended-long-ago") {
		t.Fatalf("stops = %v", f.protocol.stopped())
	}
}

// Agent traces of rounds no step follows.

func TestAnOutputCollectedWithoutFollowingIsReportedOnceAsAnInterruptedRoundOfItsRun(t *testing.T) {
	f := newRunnerFixture(t)
	record := savedExecution("work-unclear", "state", "running", "startedAt", 10)
	f.put(record)
	written, calls := modelCalls(t)
	f.setOutputOf(record, "modelCalls", written)
	type reported struct {
		round ModelCallRound
		runID *string
	}
	var seen []reported
	collect := func(round ModelCallRound, runID *string) { seen = append(seen, reported{round, runID}) }
	if observed, err := f.runner.Observe(background(), "run", collect); err != nil || observed != Ended {
		t.Fatalf("observation = %v, %v", observed, err)
	}
	want := []reported{{ModelCallRound{WorkID: "work-unclear", Model: ref("fixture-model"), Calls: calls, Interrupted: true}, ref("run")}}
	if !reflect.DeepEqual(seen, want) {
		t.Fatalf("reported = %+v", seen)
	}
	if stored := f.record(); stored.State != cstore.Finished || !stored.Terminated {
		t.Fatalf("record = %s", show(stored))
	}
	// Reading the same work again, by any path, reports nothing more.
	seen = nil
	if _, err := f.runner.Observe(background(), "run", collect); err != nil {
		t.Fatal(err)
	}
	if err := f.runner.Sweep(background(), map[string]bool{}, 0, collect); err != nil {
		t.Fatal(err)
	}
	if _, err := f.runner.Recover(background(), nil, collect); err != nil {
		t.Fatal(err)
	}
	// An already collected output read again by a settlement is not reported again either.
	reread := f.record()
	attempt := f.runner.attemptOf(&reread)
	if _, err := f.runner.collect(background(), attempt); err != nil {
		t.Fatal(err)
	}
	reportCollected(&reread, attempt, collect)
	if len(seen) != 0 {
		t.Fatalf("reported again: %+v", seen)
	}
}

// Stalls the conductor step judges.

func stallWork(stallMS float64) *jsjson.Object {
	return pinnedStall(fixtureWork("change", 600_000), stallMS)
}

func stalledResult() *jsjson.Object {
	return candidateFor(jsjson.Obj("kind", "perform", "work", fixtureWork("change", 60_000))).
		Set("stalled", true).Set("stalledProcess", "modifying")
}

func TestAStallIsOrderedOnlyOnceTheSessionReportsTheProcessQuietForThePinnedStallTime(t *testing.T) {
	f := newRunnerFixture(t)
	f.protocol.setAutoComplete(false)
	var quiet int64
	f.protocol.setHandler(func(call invocation) (Reply, error) {
		switch call.control.Operation {
		case rt.Status:
			// Each read finds the model process quiet 40 seconds longer.
			quiet += 40_000
			value := quiet
			f.protocol.setState(call.workID(), func(state *rt.RuntimeObservation) { state.QuietMS = &value })
		case rt.Stall:
			if _, err := f.protocol.complete(call.workID(), jsjson.Obj("result", stalledResult()), true); err != nil {
				return Reply{}, err
			}
		}
		return f.protocol.normal(call)
	})
	result, err := f.runner.Perform(background(), stallWork(120_000), newLifecycle(600_000, nil).value)
	if err != nil {
		t.Fatal(err)
	}
	operations := f.protocol.operations()
	// No order at 40 or 80 seconds of quiet; one at 120, with the pinned stall time as its bound.
	if f.protocol.count(rt.Status) != 3 || f.protocol.count(rt.Stall) != 1 {
		t.Fatalf("calls = %v", operations)
	}
	f.protocol.mu.Lock()
	var orders []rt.RuntimeControl
	for _, call := range f.protocol.calls {
		if call.control.Operation == rt.Stall {
			orders = append(orders, call.control)
		}
	}
	f.protocol.mu.Unlock()
	if *orders[0].QuietMS != 120_000 || slices.Index(operations, "stall") < lastIndex(operations, "status") {
		t.Fatalf("stall order = %+v, calls = %v", orders, operations)
	}
	if result.Stalled == nil || !*result.Stalled || result.StalledProcess == nil || *result.StalledProcess != rt.RuntimeWorkResultStalledProcessModifying {
		t.Fatalf("result = %+v", result)
	}
	record := f.record()
	if record.StallMS != 120_000 || record.State != cstore.Finished || !record.Unanswered.Present || !record.Unanswered.Null {
		t.Fatalf("record = %s", show(f.rawRecords()[0]))
	}
}

// While no conductor's step reads an execution nobody stops it, however quiet it is; the first step of the run's
// next conductor judges the quiet time the session reports by the stall time pinned at the start.
func TestTheNextConductorsFirstStepJudgesAStallThatNobodyJudgedMeanwhile(t *testing.T) {
	for _, c := range []struct {
		name  string
		quiet int64
		stops int
	}{{"quiet for longer than the stall time", 600_000, 1}, {"quiet for less than the stall time", 119_999, 0}} {
		t.Run(c.name, func(t *testing.T) {
			f := newRunnerFixture(t)
			f.put(savedExecution("live-work", "state", "running", "startedAt", 5, "stallMs", 120_000))
			if _, err := f.runner.Recover(background(), map[string]bool{"live-work": true}, nil); err != nil {
				t.Fatal(err)
			}
			if operations := f.protocol.operations(); len(operations) != 0 {
				t.Fatalf("stopped or read without a conductor: %v", operations)
			}
			state := observing(f.rawRecords()[0])
			state.QuietMS = &c.quiet
			ended := func(result *jsjson.Object) rt.RuntimeObservation {
				record := f.rawRecords()[0]
				f.setOutputOf(record, "result", result)
				body := outputOf(record, "result", result)
				done := state
				done.State, done.Terminated, done.QuietMS = rt.Succeeded, true, nil
				done.Upload = &rt.RuntimeObservationUpload{Sha256: digestOf(body), Bytes: int64(len(body))}
				return done
			}
			reads := 0
			f.protocol.setHandler(func(call invocation) (Reply, error) {
				answer := state
				switch call.control.Operation {
				case rt.Status:
					// Work that is not stopped ends on its own at the second read.
					if reads++; reads == 2 && c.stops == 0 {
						answer = ended(candidateFor(jsjson.Obj("kind", "perform", "work", fixtureWork("change", 60_000))))
					}
				case rt.Stall:
					answer = ended(stalledResult())
				}
				return Reply{Observation: &answer}, nil
			})
			result, err := f.runner.Perform(background(), stallWork(120_000), newLifecycle(600_000, nil).attach("live-work"))
			if err != nil {
				t.Fatal(err)
			}
			if stalled := result.Stalled != nil && *result.Stalled; stalled != (c.stops == 1) || f.protocol.count(rt.Stall) != c.stops ||
				f.protocol.startCount() != 0 {
				t.Fatalf("stalled %v, calls = %v", stalled, f.protocol.operations())
			}
		})
	}
}

func lastIndex(values []string, value string) int {
	for i := len(values) - 1; i >= 0; i-- {
		if values[i] == value {
			return i
		}
	}
	return -1
}

// silentRuntime fails every status read (and cancel, unless answered) 30 seconds of the clock apart.
func silentRuntime(f *runnerFixture, now *clock, cancel func(call invocation) (Reply, error)) {
	f.protocol.setAutoComplete(false)
	f.protocol.setHandler(func(call invocation) (Reply, error) {
		if call.control.Operation == rt.Cancel && cancel != nil {
			return cancel(call)
		}
		if call.control.Operation == rt.Status || call.control.Operation == rt.Cancel {
			now.advance(30_000)
			return Reply{}, domain.NewError(domain.ProviderUnavailable)
		}
		return f.protocol.normal(call)
	})
}

func TestASessionLeavingItsStatusReadsUnansweredForTheStallTimeIsStoppedWithItsEndUnknown(t *testing.T) {
	f := newRunnerFixture(t)
	now := &clock{}
	now.now.Store(1_000_000)
	runner := f.newRunner(now.read)
	// The session stopped answering once its work started: every read fails, 30 seconds apart.
	silentRuntime(f, now, nil)
	_, err := runner.Perform(background(), stallWork(120_000), newLifecycle(600_000, nil).value)
	wantCode(t, err, domain.OutcomeUnknown)
	// Four reads of 30 seconds each leave the two-minute stall time unanswered; then the step stops the work.
	if f.protocol.count(rt.Status) != 4 || f.protocol.count(rt.Cancel) != 1 || len(f.protocol.stopped()) != 1 {
		t.Fatalf("calls = %v, stops = %v", f.protocol.operations(), f.protocol.stopped())
	}
	record := f.record()
	span, _ := record.Unanswered.Get()
	if record.State != cstore.RuntimeExecutionStateUnknown || record.Terminated || span != (cstore.RuntimeExecutionUnanswered{MS: 120_000, At: 1_120_000}) {
		t.Fatalf("record = %s", show(f.rawRecords()[0]))
	}
}

func TestAStallIsNeverOrderedWhenThePinnedStallTimeTurnedTheJudgementOff(t *testing.T) {
	f := newRunnerFixture(t)
	f.protocol.setAutoComplete(false)
	var quiet int64
	reads := 0
	f.protocol.setHandler(func(call invocation) (Reply, error) {
		if call.control.Operation == rt.Status {
			// The model process stays quiet far past any stall time, and the work ends on its own.
			quiet += 900_000
			value := quiet
			f.protocol.setState(call.workID(), func(state *rt.RuntimeObservation) { state.QuietMS = &value })
			if reads++; reads == 3 {
				_, _ = f.protocol.complete(call.workID(), nil, true)
			}
		}
		return f.protocol.normal(call)
	})
	result, err := f.runner.Perform(background(), stallWork(0), newLifecycle(600_000, nil).value)
	if err != nil || (result.Stalled != nil && *result.Stalled) || f.protocol.count(rt.Stall) != 0 {
		t.Fatalf("result = %+v, %v, calls = %v", result, err, f.protocol.operations())
	}
	if record := f.record(); record.StallMS != 0 || record.State != cstore.Finished {
		t.Fatalf("record = %s", show(record))
	}
}

func TestUnansweredReadsStillStopTheWorkAtTheDefaultStallTimeWhenTheJudgementIsOff(t *testing.T) {
	f := newRunnerFixture(t)
	now := &clock{}
	now.now.Store(1_000_000)
	runner := f.newRunner(now.read)
	silentRuntime(f, now, nil)
	_, err := runner.Perform(background(), stallWork(0), newLifecycle(600_000, nil).value)
	wantCode(t, err, domain.OutcomeUnknown)
	// Ten reads of 30 seconds each reach the default five minutes; a stall time of 0 never stops it at once.
	if f.protocol.count(rt.Status) != 10 {
		t.Fatalf("calls = %v", f.protocol.operations())
	}
	record := f.record()
	if span, _ := record.Unanswered.Get(); record.StallMS != 0 || span.MS != 300_000 {
		t.Fatalf("record = %s", show(f.rawRecords()[0]))
	}
}

func TestOneStepsPausesBetweenUnansweredReadsCount(t *testing.T) {
	f := newRunnerFixture(t)
	now := &clock{}
	now.now.Store(1_000_000)
	runner := f.newRunner(now.read)
	var failing sync.Mutex
	failingNow := false
	// Each read waits 30 seconds for nothing; the authority read before the next one takes a second.
	f.authority.set(func(context.Context, Scope) error {
		failing.Lock()
		defer failing.Unlock()
		if failingNow {
			now.advance(1_000)
		}
		return nil
	})
	f.protocol.setAutoComplete(false)
	f.protocol.setHandler(func(call invocation) (Reply, error) {
		switch call.control.Operation {
		case rt.PurpleStart:
			failing.Lock()
			failingNow = true
			failing.Unlock()
		case rt.Status, rt.Cancel:
			now.advance(30_000)
			return Reply{}, domain.NewError(domain.ProviderUnavailable)
		}
		return f.protocol.normal(call)
	})
	_, err := runner.Perform(background(), stallWork(120_000), newLifecycle(600_000, nil).value)
	wantCode(t, err, domain.OutcomeUnknown)
	if f.protocol.count(rt.Status) != 4 {
		t.Fatalf("calls = %v", f.protocol.operations())
	}
	if span, _ := f.record().Unanswered.Get(); span.MS != 123_000 {
		t.Fatalf("record = %s", show(f.rawRecords()[0]))
	}
}

func TestARoundEndsStalledWhenTheSessionItStoppedForUnansweredReadsConfirmsTheStop(t *testing.T) {
	f := newRunnerFixture(t)
	now := &clock{}
	now.now.Store(1_000_000)
	runner := f.newRunner(now.read)
	silentRuntime(f, now, func(call invocation) (Reply, error) {
		// The session answers again in time to stop the work: what it built so far comes back interrupted.
		interrupted := candidateFor(jsjson.Obj("kind", "perform", "work", fixtureWork("change", 60_000))).Set("interrupted", true)
		if _, err := f.protocol.complete(call.workID(), jsjson.Obj("result", interrupted, "error", "cancelled"), true); err != nil {
			return Reply{}, err
		}
		state, _ := f.protocol.state(call.workID())
		return Reply{Observation: &state}, nil
	})
	result, err := runner.Perform(background(), stallWork(120_000), newLifecycle(600_000, nil).value)
	if err != nil || result.Stalled == nil || !*result.Stalled || *result.StalledProcess != rt.RuntimeWorkResultStalledProcessModifying ||
		result.Usage != nil || result.Interrupted != nil {
		t.Fatalf("result = %+v, %v", result, err)
	}
}

// Work other than a change's that is stopped for unanswered reads ends as it does when its model process stalled: as
// a failure of its own, not as an interrupted result and not as a failure of the infrastructure.
func TestAnAnalysisStoppedForUnansweredReadsFailsAsAStalledOneDoes(t *testing.T) {
	f := newRunnerFixture(t)
	now := &clock{}
	now.now.Store(1_000_000)
	runner := f.newRunner(now.read)
	work := fixtureWork("analysis", 600_000)
	silentRuntime(f, now, func(call invocation) (Reply, error) {
		interrupted := candidateFor(jsjson.Obj("kind", "perform", "work", work)).Set("interrupted", true)
		if _, err := f.protocol.complete(call.workID(), jsjson.Obj("result", interrupted, "error", "cancelled"), true); err != nil {
			return Reply{}, err
		}
		state, _ := f.protocol.state(call.workID())
		return Reply{Observation: &state}, nil
	})
	result, err := runner.Perform(background(), pinnedStall(work, 120_000), newLifecycle(600_000, nil).value)
	if result != nil || IsInfrastructureFailure(err) {
		t.Fatalf("result = %+v, %v", result, err)
	}
	wantCode(t, err, domain.ToolUnavailable)
}

func TestAStoppedSessionConfirmingAnEndWithoutResultRetriesFromTheSameStartPoint(t *testing.T) {
	f := newRunnerFixture(t)
	now := &clock{}
	now.now.Store(1_000_000)
	runner := f.newRunner(now.read)
	silentRuntime(f, now, func(call invocation) (Reply, error) {
		if _, err := f.protocol.complete(call.workID(), jsjson.Obj("result", nil, "error", "cancelled"), true); err != nil {
			return Reply{}, err
		}
		state, _ := f.protocol.state(call.workID())
		return Reply{Observation: &state}, nil
	})
	if _, err := runner.Perform(background(), stallWork(120_000), newLifecycle(600_000, nil).value); !IsInfrastructureFailure(err) {
		t.Fatalf("failure = %v", err)
	}
}

func TestATimeNoStepReadNeverCountsAsUnansweredAndAnAnswerEndsTheCount(t *testing.T) {
	f := newRunnerFixture(t)
	now := &clock{}
	now.now.Store(1_000_000)
	runner := f.newRunner(now.read)
	// An earlier conductor's reads went unanswered for 90 seconds, then no step read for five minutes.
	record := savedExecution("quiet-gap", "state", "running", "startedAt", 5, "stallMs", 120_000,
		"unanswered", jsjson.Obj("ms", 90_000, "at", now.read()-300_000))
	f.put(record)
	f.protocol.setState("quiet-gap", func(state *rt.RuntimeObservation) {
		*state = observing(record)
		quiet := int64(1_000)
		state.QuietMS = &quiet
	})
	digest, _ := record.String("inputDigest")
	f.protocol.mu.Lock()
	f.protocol.starts["quiet-gap"] = started{sessionID: "milo-work-quiet-gap", control: rt.RuntimeControl{Version: 1,
		Operation: rt.PurpleStart, WorkID: ref("quiet-gap"), ExpectedRevision: imageRevision,
		Input: &rt.RuntimeStartInput{URL: "https://example.test/input", Sha256: digest, Bytes: 1, ExpiresAt: 1}}}
	f.protocol.mu.Unlock()
	f.artifacts.mu.Lock()
	f.artifacts.inputs["quiet-gap"] = jsjson.Obj("kind", "perform", "work", fixtureWork("change", 60_000))
	f.artifacts.mu.Unlock()
	reads := 0
	var restarted cstore.Nullable[cstore.RuntimeExecutionUnanswered]
	f.protocol.setHandler(func(call invocation) (Reply, error) {
		if call.control.Operation == rt.Status {
			if reads++; reads == 1 {
				now.advance(1_000)
				return Reply{}, domain.NewError(domain.ProviderUnavailable)
			}
			raw, _ := f.store.Get(context.Background(), executions, "quiet-gap")
			stored, _ := decodeExecution(raw)
			restarted = stored.Unanswered
			_, _ = f.protocol.complete("quiet-gap", nil, true)
		}
		return f.protocol.normal(call)
	})
	result, err := runner.Perform(background(), fixtureWork("change", 60_000), newLifecycle(600_000, nil).attach("quiet-gap"))
	if err != nil || result.WorkID != "quiet-gap" || result.Candidate.Kind != "change" {
		t.Fatalf("result = %+v, %v", result, err)
	}
	// The failed read added only itself: the five minutes no step read never count.
	if span, _ := restarted.Get(); span != (cstore.RuntimeExecutionUnanswered{MS: 91_000, At: 1_001_000}) {
		t.Fatalf("unanswered = %+v", restarted)
	}
	stored := f.record()
	if f.protocol.count(rt.Cancel) != 0 || stored.State != cstore.Finished || !stored.Unanswered.Null {
		t.Fatalf("calls = %v, record = %s", f.protocol.operations(), show(f.rawRecords()[0]))
	}
}

// The tension metric of stalls judged on unanswered reads.

func TestOneStopIsCountedWhenAStepStopsWorkWhoseStatusReadsWentUnansweredForTheStallTime(t *testing.T) {
	var mu sync.Mutex
	var lines []string
	telemetry.ConfigureAlarmMetrics(&telemetry.AlarmMetricsSink{Namespace: "milo", Write: func(line string) {
		mu.Lock()
		defer mu.Unlock()
		lines = append(lines, line)
	}})
	t.Cleanup(func() { telemetry.ConfigureAlarmMetrics(nil) })
	f := newRunnerFixture(t)
	now := &clock{}
	now.now.Store(1_000_000)
	runner := f.newRunner(now.read)
	silentRuntime(f, now, nil)
	_, err := runner.Perform(background(), stallWork(120_000), newLifecycle(600_000, nil).value)
	wantCode(t, err, domain.OutcomeUnknown)
	// The fourth unanswered read reached the two-minute stall time; the stop is counted when it is judged.
	mu.Lock()
	defer mu.Unlock()
	if len(lines) != 1 {
		t.Fatalf("lines = %v", lines)
	}
	value, err := jsjson.Parse(lines[0])
	if err != nil {
		t.Fatal(err)
	}
	document := value.(*jsjson.Object)
	stops, _ := document.Number("UnansweredReadStops")
	aws, _ := document.Object("_aws")
	at, _ := aws.Number("Timestamp")
	if stops != 1 || at != 1_120_000 {
		t.Fatalf("document = %s", lines[0])
	}
}
