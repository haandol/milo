package control

import (
	"context"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
)

// specs/run-machine finding 2: a stop deadline the dispatcher judged is watched to its end. Before, a judgement
// that handed the work to a conductor it put in place asked for no later judgement, and a pass a notification
// started stayed no longer than a grace; a conductor ending before its first step, its end's notice lost, then
// left the stop unjudged until the next scheduled pass.

// ending is a pass Sleep that moves the clock as the fixture's does, ending before each wait every conductor the
// run names: each execution a judgement starts ends before its first step, and no notice of its end comes.
func (f *sjFixture) ending(also func(now int64)) Sleep {
	settle := f.settling()
	return func(ctx context.Context, ms float64, wake <-chan struct{}) {
		if conductor, ok := sjConductor(f.current()); ok {
			f.conductors.end(conductor.ID)
		}
		if also != nil {
			also(f.clock.Now())
		}
		settle(ctx, ms, wake)
	}
}

func TestWorkHandedToAConductorThatEndsBeforeItsFirstStepIsJudgedAgainWithinTheGrace(t *testing.T) {
	f := sjLostConductor(t, "work that has to stop while no live conductor follows it > gives a cancelled run whose conductor ended a new conductor at once")
	f.clock.Add(5_000)
	stop := f.cancel()
	// The cancellation's announcement starts a pass a second later: it hands the work to a new conductor, whose
	// execution ends before its first step, and whose end nobody announces.
	f.clock.Set(stop + 1_000)
	answer, err := DispatchPass(context.Background(), f.landingApp(), f.conductors, PassOptions{Now: f.clock.Now, BudgetMS: MS(0),
		TelemetryWait: Wait(0), Sleep: f.ending(nil), Notified: true})
	if err != nil || answer.Status != Dispatched {
		t.Fatalf("the pass answered %v, %v", answer, err)
	}
	if len(f.startedConductors()) < 2 {
		t.Fatalf("started %v: the work was never handed to a new conductor", f.startedConductors())
	}
	run := f.current()
	if run.Status == cstore.RunStatusRunning {
		t.Fatalf("the pass ended at %d ms after the stop with the work still running, unwatched", f.clock.Now()-stop)
	}
	sjExpect(t, run, sjRunWant{status: "unknown", stage: "termination_unknown", rounds: 1, activeSinceNull: true, cancelRequested: true})
	if d := run.UpdatedAt - float64(stop); d < 0 || d > TerminationGraceMS {
		t.Errorf("marked %v ms after the cancellation", d)
	}
}

func TestANotifiedPassWatchesAStopDeadlinePastItsOwnGrace(t *testing.T) {
	f := sjLostConductor(t, "work that has to stop while no live conductor follows it > gives a cancelled run whose conductor ended a new conductor at once")
	// The run's conductor still runs: the running executions list it, and it is left to stop the work.
	f.setRunning(f.lost, true)
	f.clock.Add(5_000)
	stop := f.cancel()
	f.clock.Set(stop + 1_000)
	// It ends only after the grace, before it stopped the work, and nobody announces its end.
	var ended int64
	sleep := func(ctx context.Context, ms float64, wake <-chan struct{}) {
		if ended == 0 && f.clock.Now() > stop+TerminationGraceMS+HandoffMS {
			ended = f.clock.Now()
			f.conductors.end(f.lost)
		}
		f.settling()(ctx, ms, wake)
	}
	answer, err := DispatchPass(context.Background(), f.landingApp(), f.conductors, PassOptions{Now: f.clock.Now, BudgetMS: MS(0),
		TelemetryWait: Wait(0), Sleep: sleep, Notified: true})
	if err != nil || answer.Status != Dispatched {
		t.Fatalf("the pass answered %v, %v", answer, err)
	}
	run := f.current()
	if run.Status == cstore.RunStatusRunning {
		t.Fatalf("the pass ended at %d ms after the stop with the work still running, unwatched", f.clock.Now()-stop)
	}
	sjExpect(t, run, sjRunWant{status: "unknown", stage: "termination_unknown", rounds: 1, activeSinceNull: true, cancelRequested: true})
	// Marked at the first judgement after the conductor ended: within a listed re-judgement of it.
	if ended == 0 || run.UpdatedAt < float64(ended) || run.UpdatedAt > float64(ended)+10_000 {
		t.Errorf("marked at %v, the conductor ended at %d", run.UpdatedAt, ended)
	}
}
