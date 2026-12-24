package runshandler

import (
	"context"
	"math"

	"github.com/haandol/milo/server/internal/api/platform/ports"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/budget"
	"github.com/haandol/milo/server/internal/jsjson"
)

// stopOf is when running work has to stop: its recorded cancellation or the end of its active-time allowance,
// whichever comes first. Without recorded usage only a recorded cancellation is known; nil without either. Both
// are the same instant at every judgement of the work while it runs (see allowanceEnd).
func (r *Runs) stopOf(ctx context.Context, run *runRecord) (*float64, error) {
	var cancelled *float64
	if at, ok := run.value.CancelRequestedAt.Get(); run.value.CancelRequested && ok {
		cancelled = &at
	}
	if !KnownUsage(run.value) {
		return cancelled, nil
	}
	end, err := r.allowanceEnd(ctx, run)
	if err != nil {
		return cancelled, nil
	}
	if cancelled == nil {
		return &end, nil
	}
	earliest := math.Min(*cancelled, end)
	return &earliest, nil
}

// allowanceEnd is when running work's active-time allowance ends: its usage and the instant it is counted to come
// from one reading of the clock, so the answer — the instant the work became active plus what was left of its
// allowance then — is the same at every judgement while the work runs, however the clock moves meanwhile, and a
// stop recorded for it is found again (see stopJudged).
func (r *Runs) allowanceEnd(ctx context.Context, run *runRecord) (float64, error) {
	now := r.nowMS()
	runs, err := r.listRuns(ctx, &run.value.ProjectID)
	if err != nil {
		return 0, err
	}
	used, _, err := budget.Usage(runValues(runs), run.value, now)
	if err != nil {
		return 0, err
	}
	return now + budget.RunBudget(run.value).Limits.ActiveMS - used, nil
}

// mustStop reports whether conducted running work's cancellation or allowance end has come; see JudgeStops.
func (r *Runs) mustStop(ctx context.Context, run *runRecord) (bool, error) {
	if _, conducted := run.value.Conductor.Get(); run.value.Status != cstore.RunStatusRunning || !conducted {
		return false, nil
	}
	stop, err := r.stopOf(ctx, run)
	if err != nil {
		return false, err
	}
	return stop != nil && *stop <= r.nowMS(), nil
}

// JudgeStops is the dispatcher's part in stopping conducted work that no live conductor may follow: its
// conductor's execution ended, or its start was never confirmed. Running work whose recorded cancellation or
// allowance end has come gets a new conductor at once when its own is known to have ended, without the takeover
// delay, so a step stops the work within the 30-second grace counted from that instant. Work no live conductor
// follows is recorded as having an unconfirmed end (unknown in stage termination_unknown, keeping its place and
// repository write reservation, publishing nothing) once its grace ends before horizon (now when nil), the instant
// by which the dispatcher judges again, or once its grace is over while the running conductors cannot be read;
// work a conductor the running executions list follows is left to it, and judged again within
// ports.ListedRejudgeMS (at its deadline, if sooner), since the list may still name a conductor whose execution
// ended; so is work this judgement handed to a conductor it started again or put in place, whose execution may end
// before its first step. Once less than a new conductor's first-step time (ports.FirstStepMS) is left before the
// work's deadline — its grace end, or 30 seconds after the first judgement of a stop first judged after its grace
// (see stopJudged) —
// work whose conductor ended gets no new conductor, and a conductor whose start was not confirmed is not started
// again, since its first step could stop the work only after the deadline: the work is marked so instead, by the
// deadline. Answers the next instant a judgement is due — a stop still to come, the grace end of work no live
// conductor follows, or that next look at listed or handed work — or nil. Judgements of one process never overlap: a
// dispatcher pass judges beside its other work, and two judgements of the same run at once could record an
// unconfirmed end for work the other just gave a new conductor.
func (r *Runs) JudgeStops(ctx context.Context, conductors ports.ConductorPort, horizon *float64) (*float64, error) {
	r.judging.Lock()
	defer r.judging.Unlock()
	at := r.nowMS()
	if horizon != nil {
		at = *horizon
	}
	return r.judgeStopsNow(ctx, conductors, at)
}

func (r *Runs) judgeStopsNow(ctx context.Context, conductors ports.ConductorPort, horizon float64) (*float64, error) {
	if failure := r.failed(); failure != nil {
		return nil, failure
	}
	if r.isStopping() {
		return nil, nil
	}
	running := dispatchLive(ctx, conductors)
	var next *float64
	later := func(at float64) {
		if next == nil || at < *next {
			next = &at
		}
	}
	runs, err := r.listRuns(ctx, nil)
	if err != nil {
		return nil, err
	}
	for _, run := range runs {
		conductor, conducted := run.value.Conductor.Get()
		if run.value.Status != cstore.RunStatusRunning || !conducted {
			continue
		}
		stopAt, err := r.stopOf(ctx, run)
		if err != nil {
			return nil, err
		}
		if stopAt == nil {
			continue
		}
		stop := *stopAt
		if stop > r.nowMS() {
			later(stop)
			continue
		}
		graceEnd := stop + domain.TerminationGraceMS
		// By when the work stops or is marked: the end of its grace, or, for a stop first judged only after its
		// grace was over — every notice of it was lost — 30 seconds after that first judgement.
		judged := r.judgedStop(ctx, run, stop)
		deadline := judged + domain.TerminationGraceMS
		if judged < graceEnd {
			deadline = graceEnd
		}
		// A conductor stops the work only at its first step, which comes up to the port's first-step time after it
		// is recorded or started: once less than that is left before the deadline, it could stop the work only
		// later still, so work whose conductor ended, or whose conductor's start was never confirmed, is then
		// marked as having an unconfirmed end instead of being handed to a conductor started now. Work a conductor
		// the running executions list follows is left to that conductor, whose step marks it so itself.
		startable := func() bool { return deadline-r.nowMS() >= float64(ports.FirstStepMS(conductors)) }
		replaced := func() (bool, error) {
			if !startable() {
				return false, nil
			}
			current, err := r.reassign(ctx, conductors, run.value.ID, conductor.ID, func(current *runRecord) bool {
				return current.value.Status == cstore.RunStatusRunning
			})
			if err != nil || current == nil {
				return false, err
			}
			next, ok := current.value.Conductor.Get()
			return ok && next.Confirmed, nil
		}
		// The work is judged again soon, and at its deadline, while a conductor is left to stop it: one the running
		// executions list may already have ended (the list lags behind an end whose notice was lost), and one this
		// judgement started or put in place may end before its first step does (its end's notice lost too).
		rejudge := func() {
			at := r.nowMS()
			due := math.Inf(1)
			if deadline > at {
				due = deadline
			}
			later(math.Min(at+ports.ListedRejudgeMS, due))
		}
		followed, handed := false, false
		// Whether no conductor is known to follow the work, rather than the running ones being unreadable now.
		unfollowed := true
		switch {
		case !conductor.Confirmed:
			// A start that was not confirmed is tried again while its first step could still stop the work in
			// time; only a confirmed one follows the work. One left unstarted stays recorded, so a step of it that
			// still comes — its start went through after all — ends the work it follows.
			if startable() {
				if err := r.startConductor(ctx, conductors, run.value.ID, conductor.ID); err != nil {
					return nil, err
				}
				current, err := r.getRun(ctx, run.value.ID)
				if err != nil {
					return nil, err
				}
				if current != nil {
					recorded, ok := current.value.Conductor.Get()
					followed = ok && recorded.Confirmed
				}
			}
			handed = followed
		case conductor.Ended != nil && *conductor.Ended:
			// Its execution is known to have ended, whatever the running executions list: a new conductor stops the
			// work within the grace.
			if followed, err = replaced(); err != nil {
				return nil, err
			}
			handed = followed
		default:
			seen := running()
			_, listed := seen[conductor.ID]
			followed = listed
			unfollowed = seen != nil
			// Its conductor ended: a new one stops the work within the grace instead of after the takeover delay.
			if seen != nil && !listed {
				if followed, err = replaced(); err != nil {
					return nil, err
				}
				handed = followed
			}
			// The running executions may still list a conductor whose execution ended — the list lags behind an
			// end whose notice was lost — so the work is judged again soon, and at its deadline: a new conductor
			// stops it within 30 seconds of the stop, or of a first judgement after the grace, or it is marked then.
			if listed {
				rejudge()
			}
		}
		if followed {
			// A conductor this judgement started or replaced follows the work only once its first step comes: its
			// execution may end before that, and its end's notice be lost, so the work is judged again as for a
			// listed one (specs/run-machine finding 2).
			if handed {
				rejudge()
			}
			continue
		}
		// Work that may still have a live conductor is judged only once its grace is over.
		limit := r.nowMS()
		if unfollowed {
			limit = horizon
		}
		if graceEnd > limit {
			later(graceEnd)
			continue
		}
		r.UnconfirmedEnd(ctx, run.value.ID)
	}
	return next, nil
}

// judgedStop is when a judgement first found the run's stop come, recorded on the run the first time, so every
// later judgement, in this process or another, counts the stop's deadline from the same instant. A record that
// cannot be written leaves this judgement's own instant.
func (r *Runs) judgedStop(ctx context.Context, run *runRecord, stop float64) float64 {
	if judged, ok := run.value.StopJudged.Get(); ok && judged.Stop == stop {
		return judged.At
	}
	at := r.nowMS()
	recorded := at
	err := r.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
		recorded = at
		current, err := r.requireRun(ctx, run.value.ID)
		if err != nil {
			return err
		}
		if judged, ok := current.value.StopJudged.Get(); ok && judged.Stop == stop {
			recorded = judged.At
			return nil
		}
		if current.value.Status != cstore.RunStatusRunning {
			return nil
		}
		_, err = r.putRun(ctx, current.object.Clone().Set("stopJudged", jsjson.Obj("stop", stop, "at", at)), current.value.Revision)
		return err
	})
	if err != nil {
		return at
	}
	return recorded
}
