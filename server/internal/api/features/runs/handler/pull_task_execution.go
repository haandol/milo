package runshandler

import (
	"context"
	"errors"

	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/budget"
	"github.com/haandol/milo/server/internal/jsjson"
)

// executePullTask is one pull request task inside the claimed place: the executor runs it under the same
// admission checks, active-time timer and termination grace as workflow work. While the runner waits for a
// free worker the task is parked as queued in worker_waiting without consuming active time, and a modifying
// round (a conflict resolution or CI repair, which counts itself when it begins) hands its round back; it
// starts only after its admission holds again and, for a modifying round, a round of the request is left to
// take back. Work the runner confirms never started gives its round back too and is retried later (an
// *InfrastructureRetry). The result is accepted only while the admission still holds and the allowance is not
// used up, and it is recorded together with the active time that ends the execution; the audit records
// run.completed.
func (r *Runs) executePullTask(ctx context.Context, id string, work *execution, armTimer func(ctx context.Context, run *runRecord) error,
	clearTimer func(), step ExecutionStep, report func(round runtimeplatform.ModelCallRound)) error {
	executor := r.PullTasks
	if err := check(executor != nil, domain.NotReady); err != nil {
		return err
	}
	waited, deferredRound := false, false
	// Every round the task's executor runs under this lifecycle reports its model calls to the task's trace; a
	// later step's executor follows the execution its earlier step started for the task.
	lifecycle := &runtimeplatform.Lifecycle{ModelCalls: report, Detach: step.Detach, Glance: step.Glance, Attach: step.Attach,
		Sending: r.awaitsExecution(id), Tokens: func(ctx context.Context) (*float64, error) { return r.tokensLeft(ctx, id) }}
	lifecycle.Waiting = func(context.Context) error {
		err := r.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
			current, err := r.requireRun(ctx, id)
			if err != nil {
				return err
			}
			if err := r.checkAdmission(ctx, current, false); err != nil {
				return err
			}
			if err := check(current.value.Status == cstore.RunStatusRunning, domain.Conflict); err != nil {
				return err
			}
			deferredRound = ModifyingPullTask(current.value.Kind) && current.value.Rounds > 0
			rounds := current.value.Rounds
			if deferredRound {
				rounds--
			}
			now := r.nowMS()
			_, err = r.putRun(ctx, budget.EndedActiveTime(current.object.Clone(), current.value, now).Set("status", string(cstore.RunStatusQueued)).
				Set("stage", "worker_waiting").Set("rounds", rounds).Set("updatedAt", now), current.value.Revision)
			return err
		})
		if err != nil {
			return err
		}
		waited = true
		clearTimer()
		return nil
	}
	lifecycle.Started = func(_ context.Context, workID string) (float64, error) {
		if err := check(!work.aborted(), domain.Cancelled); err != nil {
			return 0, err
		}
		var current *runRecord
		err := r.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
			latest, err := r.requireRun(ctx, id)
			if err != nil {
				return err
			}
			if err := r.checkAdmission(ctx, latest, false); err != nil {
				return err
			}
			if !waited {
				if err := check(latest.value.Status == cstore.RunStatusRunning, domain.Conflict); err != nil {
					return err
				}
				current = latest
				if workID != "" {
					current, err = r.putRun(ctx, latest.object.Clone().Set("workId", workID).Set("updatedAt", r.nowMS()), latest.value.Revision)
				}
				return err
			}
			if err := check(latest.value.Status == cstore.RunStatusQueued && latest.value.Stage == "worker_waiting", domain.Conflict); err != nil {
				return err
			}
			if deferredRound {
				_, rounds, err := r.usage(ctx, latest)
				if err != nil {
					return err
				}
				if err := check(rounds < budget.RunBudget(latest.value).Limits.Rounds, domain.BudgetExhausted); err != nil {
					return err
				}
			}
			rounds := latest.value.Rounds
			if deferredRound {
				rounds++
			}
			now := r.nowMS()
			object := latest.object.Clone().Set("status", string(cstore.RunStatusRunning)).Set("stage", string(latest.value.Kind)).
				Set("activeSince", now).Set("rounds", rounds)
			if workID != "" {
				object.Set("workId", workID)
			}
			current, err = r.putRun(ctx, object.Set("updatedAt", now), latest.value.Revision)
			return err
		})
		if err != nil {
			return 0, err
		}
		waited, deferredRound = false, false
		if err := check(!work.aborted(), domain.Cancelled); err != nil {
			return 0, err
		}
		if err := armTimer(ctx, current); err != nil {
			return 0, err
		}
		activeMS, _, err := r.usage(ctx, current)
		if err != nil {
			return 0, err
		}
		return budget.RunBudget(current.value).Limits.ActiveMS - activeMS, nil
	}
	var run *runRecord
	err := r.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
		current, err := r.requireRun(ctx, id)
		if err != nil {
			return err
		}
		run, err = r.putRun(ctx, current.object.Clone().Set("stage", string(current.value.Kind)).Set("updatedAt", r.nowMS()), current.value.Revision)
		return err
	})
	if err != nil {
		return err
	}
	// What the task begins with, as a change run's round: an infrastructure failure gives back the active time it
	// used, and a followed execution's active period began when that execution started.
	before := run.value.ActiveMS
	if step.Attach == "" && run.value.ActiveSince != nil {
		before += max(0, r.nowMS()-*run.value.ActiveSince)
	}
	signalled, stop := execSignalled(ctx, work)
	outcome, err := executor.Run(signalled, run.value, lifecycle)
	stop()
	if err != nil {
		var infrastructure *runtimeplatform.InfrastructureFailure
		if !runtimeplatform.IsInfrastructureFailure(err) || work.aborted() || !errors.As(err, &infrastructure) {
			return err
		}
		modifying := ModifyingPullTask(run.value.Kind)
		// The runner confirms the work never started: a modifying round gives back the round it began with, and
		// the task is tried again later, as a change run's round is, unless it was stopped in the meantime.
		if modifying {
			err := r.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
				current, err := r.requireRun(ctx, id)
				if err != nil {
					return err
				}
				if current.value.Rounds <= 0 {
					return nil
				}
				_, err = r.putRun(ctx, current.object.Clone().Set("rounds", 0.0).Set("updatedAt", r.nowMS()), current.value.Revision)
				return err
			})
			if err != nil {
				return err
			}
		}
		rounds := run.value.Rounds
		if modifying {
			rounds = 0
		}
		return &InfrastructureRetry{Code: string(infrastructure.Code), ActiveMS: before, Rounds: rounds}
	}
	if err := check(!work.aborted(), domain.Cancelled); err != nil {
		return err
	}
	return r.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
		current, err := r.requireRun(ctx, id)
		if err != nil {
			return err
		}
		if err := r.checkAdmission(ctx, current, true); err != nil {
			return err
		}
		if err := check(current.value.Status == cstore.RunStatusRunning, domain.Conflict); err != nil {
			return err
		}
		activeMS, _, err := r.usage(ctx, current)
		if err != nil {
			return err
		}
		if err := check(activeMS < budget.RunBudget(current.value).Limits.ActiveMS, domain.BudgetExhausted); err != nil {
			return err
		}
		now := r.nowMS()
		object := budget.EndedActiveTime(current.object.Clone(), current.value, now)
		if r.pullTaskObject != nil {
			object = spread(object, r.pullTaskObject(outcome))
		} else {
			object = pullTaskOutcome(object, outcome)
		}
		object = object.
			// Only consecutive infrastructure failures count towards the next wait.
			Set("retry", nil).Set("status", string(cstore.RunStatusCompleted)).Set("stage", "completed").Set("reason", nil).
			Set("updatedAt", now)
		if _, err := r.putRun(ctx, object, current.value.Revision); err != nil {
			return err
		}
		return r.ctx.Store.Audit(ctx, current.value.ProjectID, current.value.ActorID, "run.completed", id, r.ctx.Now())
	})
}

// pullTaskOutcome sets a pull request task's answer on its run record, in the order the TypeScript tasks answer
// it: checks, the pull request review when there is one, the changes, model, tool version and usage, then the
// rounds, improvement and attempts a task reports. The values keep the contract types' field order.
func pullTaskOutcome(object *jsjson.Object, outcome *PullTaskOutcome) *jsjson.Object {
	if outcome == nil {
		return object
	}
	checks := jsonValue(outcome.Checks)
	if outcome.Checks == nil {
		checks = []any{}
	}
	object.Set("checks", checks)
	if outcome.PullReview != nil {
		object.Set("pullReview", jsonValue(outcome.PullReview))
	}
	if outcome.Changes != nil {
		object.Set("changes", jsonValue(outcome.Changes))
	}
	nullable := func(value any, present bool) any {
		if !present {
			return nil
		}
		return jsonValue(value)
	}
	object.Set("model", nullable(outcome.Model, outcome.Model != nil)).
		Set("toolVersion", nullable(outcome.ToolVersion, outcome.ToolVersion != nil)).
		Set("usage", nullable(outcome.Usage, outcome.Usage != nil))
	if outcome.Rounds != nil {
		object.Set("rounds", *outcome.Rounds)
	}
	if outcome.Improvement != nil {
		object.Set("improvement", jsonValue(outcome.Improvement))
	}
	if outcome.Attempts != nil {
		object.Set("attempts", jsonValue(outcome.Attempts))
	}
	return object
}
