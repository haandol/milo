package runshandler

import (
	"context"
	"slices"
	"time"

	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/api/platform/ports"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/budget"
	"github.com/haandol/milo/server/internal/store"
)

// stepStages are the stages of work asked to stop, or of a change run's phase, before an execution was sent: a
// step starts the work again from the phase recorded on the run.
var stepStages = []string{"preparing", "repairing", "stopping", "planning", "building", "evaluating", "replanning"}

// stepRestartReason is why work a step lost in the middle of recording an outcome waits for its owner.
const stepRestartReason = "프로세스 재시작 후 실제 실행 결과와 누적 사용을 확인해야 합니다."

// stepPlan is what the first part of a step decided: an execution to drive, or the conductor's next move.
type stepPlan struct {
	execution *ExecutionStep
	outcome   ports.StepOutcome
}

// logContended records that a step left the run to the next one because its writes were lost to contention.
func (r *Runs) logContended(run *runRecord) {
	r.ctx.Log("run.write_contended", platform.LogKeys{ProjectID: run.value.ProjectID, RunID: run.value.ID, Code: string(domain.Conflict)})
}

// Advance is one step of conductor conductor for run id. Only the run's current conductor may advance it: every
// canonical write the step causes checks that inside its transaction, so a superseded conductor's late step
// neither starts work nor records an outcome. The step continues the run where it stands, under the same
// admission, allowance and termination rules as work executed in one process: claimed work starts; a round whose
// execution an earlier step started is followed to its result and accepted once; work that waited for a runtime
// session or a retry starts again from the same point. While it follows the work the step checks the run's
// admission and cancellation as Tick does. It ends without cancelling the work, which keeps running for the next
// step, as soon as the work answered that it runs on with nothing for the step to see through (see
// runtimeplatform.Lifecycle.Glance), and after sliceMS at the latest: only work that ends, stops, stalls or goes
// unanswered keeps the step following it. The state machine's wait between steps, which holds no compute, does the
// waiting; the next step looks at the run first, so a cancellation recorded meanwhile stops the work then. A run
// that is no longer this conductor's concern ends the conductor. A step whose writes were lost to contention leaves
// the run as it stands to the next step (see execute).
//
// The invocation takes the run in its own name first. A second invocation of the same step, started by a
// retried state machine task while this one still runs elsewhere, takes it over, and from then on only the later
// one may write: a round is never accepted twice and neither fails the work.
func (r *Runs) Advance(ctx context.Context, id, conductor string, sliceMS int64) (ports.StepOutcome, error) {
	if r.runningWork(id) != nil {
		return ports.StepOutcome{}, fail(domain.Conflict)
	}
	invocation, err := platform.RandomUUID()
	if err != nil {
		return ports.StepOutcome{}, err
	}
	var run *runRecord
	err = r.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
		run = nil
		current, err := r.getRun(ctx, id)
		if err != nil || current == nil {
			return err
		}
		recorded, ok := current.value.Conductor.Get()
		if !ok || recorded.ID != conductor {
			return nil
		}
		object, _ := current.object.Object("conductor")
		run, err = r.putRun(ctx, current.object.Clone().Set("conductor", object.Clone().Set("step", invocation)), current.value.Revision)
		return err
	})
	if err != nil {
		return ports.StepOutcome{}, err
	}
	if run == nil {
		return ports.StepOutcome{Next: ports.End}, nil
	}
	own := func(current *runRecord) bool {
		if current == nil {
			return false
		}
		recorded, ok := current.value.Conductor.Get()
		return ok && recorded.ID == conductor && recorded.Step != nil && *recorded.Step == invocation
	}
	guard := store.Guard(func(ctx context.Context) error {
		current, err := r.getRun(ctx, id)
		if err != nil {
			return err
		}
		return check(own(current), domain.Conflict)
	})
	stepCtx := store.WithinStep(ctx, guard)
	plan, err := r.stepPlan(stepCtx, id, run)
	if domain.Contended(err) {
		r.logContended(run)
		return ports.StepOutcome{Next: ports.Continue}, nil
	}
	if err != nil {
		return ports.StepOutcome{}, err
	}
	if plan.execution == nil {
		if plan.outcome.Next == ports.End {
			return r.releaseConductor(ctx, id, conductor, invocation)
		}
		return plan.outcome, nil
	}
	work := newExecution(stepCtx)
	detachCtx, detach := context.WithCancel(context.WithoutCancel(ctx))
	defer detach()
	step := *plan.execution
	step.Detach, step.Glance = detachCtx, true
	r.mu.Lock()
	r.running[id] = work
	r.mu.Unlock()
	settled := make(chan error, 1)
	go func() { settled <- r.execute(stepCtx, id, work, step) }()
	slice := time.AfterFunc(time.Duration(max(0, sliceMS))*time.Millisecond, detach)
	var failure error
	followErr := func() error {
		defer func() {
			slice.Stop()
			r.mu.Lock()
			if r.running[id] == work {
				delete(r.running, id)
			}
			r.mu.Unlock()
			close(work.done)
		}()
		// The first check comes at once, so a cancellation recorded between steps stops the work now.
		for {
			current, err := r.getRun(ctx, id)
			if err != nil {
				return err
			}
			if current == nil || !own(current) {
				detach()
				failure = <-settled
				return nil
			}
			r.stopUnadmitted(ctx, current, work)
			pause := time.NewTimer(StepCheckMS * time.Millisecond)
			select {
			case failure = <-settled:
				pause.Stop()
				return nil
			case <-pause.C:
			}
		}
	}()
	if followErr != nil {
		return ports.StepOutcome{}, followErr
	}
	after, err := r.getRun(ctx, id)
	if err != nil {
		return ports.StepOutcome{}, err
	}
	// A later invocation of the same step took over: whatever this one answers, that one continues the run.
	if after != nil {
		if recorded, ok := after.value.Conductor.Get(); ok && recorded.ID == conductor && !own(after) {
			return ports.StepOutcome{Next: ports.Continue}, nil
		}
	}
	if domain.Contended(failure) && after != nil {
		r.logContended(after)
		if unpublished(after.value) {
			return ports.StepOutcome{Next: ports.Continue}, nil
		}
	} else if failure != nil {
		return ports.StepOutcome{}, failure
	}
	if after == nil {
		return ports.StepOutcome{Next: ports.End}, nil
	}
	if recorded, ok := after.value.Conductor.Get(); !ok || recorded.ID != conductor {
		return ports.StepOutcome{Next: ports.End}, nil
	}
	if after.value.Status == cstore.RunStatusRunning || (after.value.Status == cstore.RunStatusQueued && after.value.Stage == "worker_waiting") {
		return ports.StepOutcome{Next: ports.Continue}, nil
	}
	if retry, ok := after.value.Retry.Get(); ok && after.value.Status == cstore.RunStatusQueued && after.value.Stage == "retry_waiting" {
		return ports.StepOutcome{Next: ports.Wait, Until: int64(retry.DueAt)}, nil
	}
	return r.releaseConductor(ctx, id, conductor, invocation)
}

// stepPlan decides, inside the step's check, how the step continues the run as its invocation took it.
func (r *Runs) stepPlan(ctx context.Context, id string, run *runRecord) (stepPlan, error) {
	end := stepPlan{outcome: ports.StepOutcome{Next: ports.End}}
	again := stepPlan{execution: &ExecutionStep{}}
	value := run.value
	if value.Status == cstore.RunStatusQueued && value.Stage == "worker_waiting" {
		// It kept its place while it waited for a session; it takes back running state and starts again.
		err := r.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
			current, err := r.requireRun(ctx, id)
			if err != nil {
				return err
			}
			if err := check(current.value.Status == cstore.RunStatusQueued && current.value.Stage == "worker_waiting", domain.Conflict); err != nil {
				return err
			}
			now := r.nowMS()
			_, err = r.putRun(ctx, current.object.Clone().Set("status", string(cstore.RunStatusRunning)).Set("stage", "preparing").
				Set("activeSince", now).Set("workId", nil).Set("updatedAt", now), current.value.Revision)
			return err
		})
		if err != nil {
			return stepPlan{}, err
		}
		return again, nil
	}
	if retry, ok := value.Retry.Get(); ok && value.Status == cstore.RunStatusQueued && value.Stage == "retry_waiting" {
		if retry.DueAt > r.nowMS() {
			return stepPlan{outcome: ports.StepOutcome{Next: ports.Wait, Until: int64(retry.DueAt)}}, nil
		}
		// Its ticket is read again first, as before every start (see BeforeRetry): one that closed or left the
		// work states meanwhile stops or holds the work, which the claim then honours, and a read that fails
		// starts nothing — the retry waits for its next attempt, as Symphony schedules a retry whose refresh
		// failed again.
		if r.BeforeRetry != nil {
			read, err := r.BeforeRetry(ctx, value)
			if err != nil {
				return stepPlan{}, err
			}
			if !read {
				until, err := r.postponeRetry(ctx, id)
				if err != nil {
					return stepPlan{}, err
				}
				if until == nil {
					return end, nil
				}
				return stepPlan{outcome: ports.StepOutcome{Next: ports.Wait, Until: int64(*until)}}, nil
			}
		}
		claimed := false
		err := r.claimQueued(ctx, func(context.Context, *runRecord) error {
			claimed = true
			return nil
		}, false, run, nil)
		if err != nil {
			return stepPlan{}, err
		}
		if claimed {
			return again, nil
		}
		return end, nil
	}
	if value.Status != cstore.RunStatusRunning {
		// Its earlier step recorded the change as completed and ended before the publication left an outcome.
		if unpublished(value) {
			return end, r.publishChange(ctx, id, run)
		}
		return end, nil
	}
	// Running work whose usage is not on record keeps its place unconfirmed instead of starting a new round.
	if !KnownUsage(value) {
		err := r.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
			current, err := r.requireRun(ctx, id)
			if err != nil {
				return err
			}
			_, err = r.putRun(ctx, current.object.Clone().Set("status", string(cstore.RunStatusUnknown)).Set("stage", "usage_unknown").
				Set("reason", "누적 사용 기록이 없어 실제 실행 결과와 사용량을 확인해야 합니다.").Set("activeSince", nil).
				Set("updatedAt", r.nowMS()), current.value.Revision)
			return err
		})
		if err != nil {
			return stepPlan{}, err
		}
		return end, nil
	}
	if attach := Attachable(value); attach != "" {
		return stepPlan{execution: &ExecutionStep{Resuming: true, Attach: attach}}, nil
	}
	// Asked to stop before an execution was sent: the work ends as its cancellation or hold says. A change run's
	// plan, build and evaluation each start from the phase recorded on the run.
	if slices.Contains(stepStages, value.Stage) {
		return again, nil
	}
	// The round began and counted itself, but its execution was never sent: it starts again as the same round.
	if value.Stage == string(value.Kind) {
		err := r.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
			current, err := r.requireRun(ctx, id)
			if err != nil {
				return err
			}
			rounds := current.value.Rounds
			if current.value.Kind == cstore.RunKindChange && rounds > 0 {
				rounds--
			}
			_, err = r.putRun(ctx, current.object.Clone().Set("rounds", rounds).Set("stage", "preparing").Set("updatedAt", r.nowMS()),
				current.value.Revision)
			return err
		})
		if err != nil {
			return stepPlan{}, err
		}
		return again, nil
	}
	// Anything else is a step lost in the middle of recording an outcome, such as a round that began without being
	// counted as sent; its owner decides how to continue.
	err := r.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
		current, err := r.requireRun(ctx, id)
		if err != nil {
			return err
		}
		_, err = r.putRun(ctx, budget.EndedActiveTime(current.object.Clone(), current.value, r.nowMS()).Set("status", string(cstore.AwaitingUser)).
			Set("stage", "interrupted").Set("reason", stepRestartReason).Set("updatedAt", r.nowMS()), current.value.Revision)
		return err
	})
	if err != nil {
		return stepPlan{}, err
	}
	return end, nil
}

// Handover hands the run from conductor to a new conductor, which continues it where it stands; the old one's
// later steps do nothing. Nothing happens when conductor no longer advances the run. Running work that has to stop
// is not handed over — a new conductor would stop it only at its first step, while the next step of conductor,
// which still follows it, stops it sooner — and the answer is then false.
func (r *Runs) Handover(ctx context.Context, id, conductor string, conductors ports.ConductorPort) (bool, error) {
	run, err := r.getRun(ctx, id)
	if err != nil {
		return false, err
	}
	if run != nil {
		if recorded, ok := run.value.Conductor.Get(); ok && recorded.ID == conductor {
			stop, err := r.mustStop(ctx, run)
			if err != nil {
				return false, err
			}
			if stop {
				return false, nil
			}
		}
	}
	if _, err := r.reassign(ctx, conductors, id, conductor, func(*runRecord) bool { return true }); err != nil {
		return false, err
	}
	return true, nil
}

// reassign replaces, in one transaction, the run's conductor expected: with a new conductor, which is then
// started, when continues holds for the run as it stands, and otherwise with none. Answers the run as it stands
// afterwards; nothing happens, and the answer is nil, when the run no longer names expected.
func (r *Runs) reassign(ctx context.Context, conductors ports.ConductorPort, id, expected string, continues func(current *runRecord) bool) (*runRecord, error) {
	var next *runRecord
	err := r.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
		next = nil
		current, err := r.getRun(ctx, id)
		if err != nil || current == nil {
			return err
		}
		if recorded, ok := current.value.Conductor.Get(); !ok || recorded.ID != expected {
			return nil
		}
		var conductor any
		if continues(current) {
			if conductor, err = NewConductor(r.nowMS()); err != nil {
				return err
			}
		}
		next, err = r.putRun(ctx, current.object.Clone().Set("conductor", conductor).Set("updatedAt", r.nowMS()), current.value.Revision)
		return err
	})
	if err != nil || next == nil {
		return nil, err
	}
	if recorded, ok := next.value.Conductor.Get(); ok {
		if err := r.startConductor(ctx, conductors, next.value.ID, recorded.ID); err != nil {
			return nil, err
		}
	}
	return r.getRun(ctx, id)
}

// releaseConductor ends the conductor: the run no longer names it, so a later claim records a new one. Nothing
// happens when another conductor, or a later invocation of the same step, advances the run by now.
func (r *Runs) releaseConductor(ctx context.Context, id, conductor, invocation string) (ports.StepOutcome, error) {
	err := r.ctx.Store.Atomic(store.OutsideStep(ctx), func(ctx context.Context) error {
		current, err := r.getRun(ctx, id)
		if err != nil || current == nil {
			return err
		}
		recorded, ok := current.value.Conductor.Get()
		if !ok || recorded.ID != conductor || recorded.Step == nil || *recorded.Step != invocation {
			return nil
		}
		_, err = r.putRun(ctx, current.object.Clone().Set("conductor", nil).Set("updatedAt", r.nowMS()), current.value.Revision)
		return err
	})
	if err != nil {
		return ports.StepOutcome{}, err
	}
	return ports.StepOutcome{Next: ports.End}, nil
}
