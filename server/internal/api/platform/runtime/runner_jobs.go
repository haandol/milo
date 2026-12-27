package runtimeplatform

import (
	"context"
	"encoding/json"
	"errors"
	"math"
	"slices"
	"sync/atomic"
	"time"

	"github.com/haandol/milo/server/internal/domain/telemetry"

	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/runtime/gateway/objects"
)

// remainingOf is the allowance a runtime input states, NaN when it states none.
func remainingOf(input *jsjson.Object) float64 {
	holder := input
	if kind, _ := input.String("kind"); kind == string(rt.Perform) {
		holder, _ = input.Object("work")
	}
	if value, ok := holder.Number("remainingMs"); ok {
		return value
	}
	return math.NaN()
}

// withRemaining is the runtime input with its allowance set to ms, the input itself unchanged.
func withRemaining(input *jsjson.Object, ms float64, tokens *float64) *jsjson.Object {
	frozen := input.Clone()
	if kind, _ := input.String("kind"); kind == string(rt.Perform) {
		work, _ := input.Object("work")
		if work == nil {
			return frozen
		}
		work = work.Clone().Set("remainingMs", ms)
		if tokens != nil {
			work.Set("remainingTokens", math.Max(0, *tokens))
		}
		return frozen.Set("work", work)
	}
	return frozen.Set("remainingMs", ms)
}

// runKindOf is the kind of run a work input is for, empty for other work.
func runKindOf(input *jsjson.Object) string {
	work, _ := input.Object("work")
	run, _ := work.Object("run")
	kind, _ := run.String("kind")
	return kind
}

// parseInput is the runtime input as the contract reads it, with its JSON text; invalid_input when the contract
// refuses it.
func parseInput(input *jsjson.Object) (rt.RuntimeInput, []byte, error) {
	var parsed rt.RuntimeInput
	body, err := jsjson.Stringify(input)
	if err != nil || rt.Decode("runtimeInput", body, &parsed) != nil {
		return rt.RuntimeInput{}, nil, fail(domain.InvalidInput)
	}
	return parsed, body, nil
}

// deadline is ctx ended once ms pass, with whether it expired.
type deadline struct {
	ctx     context.Context
	cancel  context.CancelFunc
	alarm   *time.Timer
	expired atomic.Bool
}

func newDeadline(ctx context.Context) *deadline {
	d := &deadline{}
	d.ctx, d.cancel = context.WithCancel(ctx)
	return d
}

func (d *deadline) arm(ms float64) {
	d.alarm = time.AfterFunc(time.Duration(ms*float64(time.Millisecond)), func() {
		d.expired.Store(true)
		d.cancel()
	})
}

func (d *deadline) stop() {
	if d.alarm != nil {
		d.alarm.Stop()
	}
	d.cancel()
}

// primaryOf is how a call ended: its own allowance ran out, its caller stopped, or err.
func primaryOf(err error, d *deadline, outer context.Context) error {
	switch {
	case d.expired.Load():
		return fail(domain.BudgetExhausted)
	case outer.Err() != nil:
		return fail(domain.Cancelled)
	}
	return Domain(err)
}

func (r *AgentCoreRunner) run(ctx context.Context, input *jsjson.Object, scope Scope, lifecycle *Lifecycle) (*answered, error) {
	var detach context.Context
	var report func(ModelCallRound)
	glance := false
	if lifecycle != nil {
		detach, report, glance = lifecycle.Detach, lifecycle.ModelCalls, lifecycle.Glance && lifecycle.Detach != nil
		if lifecycle.Attach != "" {
			return track(r, ctx, true, func(outer context.Context) (*answered, error) {
				return r.reattach(lifecycle.Attach, input, scope, outer, detach, glance, report)
			})
		}
	}
	return track(r, ctx, false, func(outer context.Context) (*answered, error) {
		if lifecycle != nil && lifecycle.Waiting != nil {
			if _, err := Abortable(outer, func(ctx context.Context) (struct{}, error) { return struct{}{}, lifecycle.Waiting(ctx) }); err != nil {
				return nil, err
			}
		}
		remaining := remainingOf(input)
		if _, err := budget(remaining); err != nil {
			return nil, err
		}
		parsed, _, err := parseInput(input)
		if err != nil {
			return nil, err
		}
		release, err := r.permit(outer, detach, true)
		if err != nil {
			return nil, err
		}
		id, err := r.newID()
		if err != nil {
			release()
			return nil, err
		}
		attempt := &Attempt{ID: id, SessionID: SessionFor(parsed, id)}
		r.setLive(id, true)
		limit := newDeadline(outer)
		combined := limit.ctx
		var primary error
		var ready *rt.RuntimeProbe
		isDetached := false
		// Set while the runtime's own readiness, grants or start is in progress: a failure there, before the work
		// may have started, is an infrastructure failure the scheduler retries.
		infrastructureStep := false
		// Set from the caller's admission until the start is sent: a step that ends here may have been overtaken by a
		// later one, whose execution may already run in the session their request shares.
		unsent := false
		err = func() error {
			if detached(detach) {
				return ErrWorkDetached
			}
			if err := r.authorizeIn(combined, scope); err != nil {
				return err
			}
			attempt.Touched = true
			infrastructureStep = true
			reply, err := r.invoke(combined, attempt.SessionID, r.probeControl())
			if err != nil {
				return err
			}
			r.observeProbe(combined, reply)
			if ready, err = r.ready(reply, nil); err != nil {
				return err
			}
			infrastructureStep = false
			if err := pinned(ready, parsed); err != nil {
				return err
			}
			if err := live(combined); err != nil {
				return err
			}
			// Once the caller recorded the execution it is sent, whenever the caller's step ends.
			if detached(detach) {
				return ErrWorkDetached
			}
			// This callback revalidates canonical admission and refreshes the caller's finite allowance.
			unsent = true
			allowance := remaining
			if lifecycle != nil && lifecycle.Started != nil {
				if allowance, err = Abortable(combined, func(ctx context.Context) (float64, error) { return lifecycle.Started(ctx, id) }); err != nil {
					return err
				}
			}
			if allowance, err = budget(allowance); err != nil {
				return err
			}
			var tokens *float64
			if lifecycle != nil && lifecycle.Tokens != nil {
				if tokens, err = Abortable(combined, lifecycle.Tokens); err != nil {
					return err
				}
			}
			limit.arm(allowance)
			frozenInput, body, err := parseInput(withRemaining(input, allowance, tokens))
			if err != nil {
				return err
			}
			if err := pinned(ready, frozenInput); err != nil {
				return err
			}
			if err := r.authorizeIn(combined, scope); err != nil {
				return err
			}
			infrastructureStep = true
			grants, err := Abortable(combined, func(ctx context.Context) (*preparedGrants, error) {
				prepared, err := r.artifacts.Prepare(ctx, id, body)
				if err != nil {
					return nil, err
				}
				if prepared == nil {
					return nil, fail(domain.ProviderUnavailable)
				}
				return &preparedGrants{prepared.Input, prepared.Output, prepared.InputKey, prepared.OutputKey}, nil
			})
			if err != nil {
				return err
			}
			infrastructureStep = false
			if grants.inputKey != objectKey(id, objects.InputObject) || grants.outputKey != objectKey(id, objects.OutputObject) ||
				grants.input.Bytes != int64(len(body)) || grants.input.Sha256 != digestOf(body) {
				return fail(domain.Conflict)
			}
			start := rt.RuntimeControl{Version: 1, Operation: rt.PurpleStart, WorkID: &id, ExpectedRevision: r.transport.Target().Revision,
				Input: &grants.input, Output: &grants.output}
			if rt.Validate("runtimeStart", jsjson.MustStringify(controlValue(start))) != nil {
				return fail(domain.ProviderUnavailable)
			}
			if err := live(combined); err != nil {
				return err
			}
			if err := r.authorizeIn(combined, scope); err != nil {
				return err
			}
			if attempt.Record, err = r.create(combined, attempt, parsed, scope, grants); err != nil {
				return err
			}
			if err := live(combined); err != nil {
				return err
			}
			// Only the Prepared record create made, still awaited by the current step and its run, becomes sent;
			// one settled meanwhile as never started is never sent (ErrStartRefused).
			var sending func(context.Context, string) error
			if lifecycle != nil {
				sending = lifecycle.Sending
			}
			sent, err := r.markSent(combined, attempt.Record, sending)
			if err != nil {
				return err
			}
			attempt.Record = sent
			if err := live(combined); err != nil {
				return err
			}
			if err := r.authorizeIn(combined, scope); err != nil {
				return err
			}
			if err := live(combined); err != nil {
				return err
			}
			attempt.MayHaveStarted, unsent = true, false
			if err := r.sendStart(combined, attempt, start); err != nil {
				var refused *TransportFailure
				if errors.As(err, &refused) && refused.RejectionConfirmed {
					attempt.MayHaveStarted = false
					infrastructureStep = true
					// The session still holds an earlier task: it is not ready for this one until it is stopped.
					if refused.Code == domain.Conflict {
						return fail(domain.NotReady)
					}
					return err
				}
				// The execution may run whether or not its record could be written: it is followed all the same.
				saved, err := r.save(combined, attempt.Record, jsjson.Obj("state", string(cstore.RuntimeExecutionStateUnknown)))
				if err == nil {
					attempt.Record = saved
				} else if !domain.Contended(err) {
					return err
				}
			}
			return r.follow(attempt, scope, combined, detach, glance)
		}()
		if err != nil {
			isDetached = errors.Is(err, ErrWorkDetached) && !limit.expired.Load() && outer.Err() == nil
			primary = primaryOf(err, limit, outer)
		}
		limit.stop()
		// A detached execution keeps running for the next step; only work never sent is cleaned up.
		if !isDetached || !attempt.MayHaveStarted {
			cleanup, cancel := r.fresh(outer)
			r.cleanup(cleanup, attempt, !unsent || !sharedSession(attempt.SessionID))
			cancel()
		}
		r.setLive(id, false)
		release()
		if isDetached {
			return nil, ErrWorkDetached
		}
		expired := limit.expired.Load()
		if attempt.Lost && !expired && outer.Err() == nil {
			return nil, infrastructure(domain.NotReady)
		}
		if attempt.Output == nil {
			if attempt.MayHaveStarted {
				return nil, &ClientFailure{PrimaryCode: codeOf(primary)}
			}
			if infrastructureStep && !expired && outer.Err() == nil && primary != nil && slices.Contains(Infrastructure, codeOf(primary)) {
				return nil, infrastructure(codeOf(primary))
			}
			if primary == nil {
				return nil, fail(domain.ProviderUnavailable)
			}
			return nil, primary
		}
		kind, _ := input.String("kind")
		return r.answer(attempt, primary, rt.Kind(kind), runKindOf(input), report, ready)
	})
}

// preparedGrants are the grants and object keys prepared for one execution.
type preparedGrants struct {
	input     rt.RuntimeStartInput
	output    rt.RuntimeStartOutput
	inputKey  string
	outputKey string
}

// authorizeIn checks the scope's authority, ending when ctx does.
func (r *AgentCoreRunner) authorizeIn(ctx context.Context, scope Scope) error {
	_, err := Abortable(ctx, func(ctx context.Context) (struct{}, error) { return struct{}{}, r.authorize(ctx, scope) })
	return err
}

// create records the execution's exact job and target identity before anything is sent; it never records the
// grants themselves.
func (r *AgentCoreRunner) create(ctx context.Context, attempt *Attempt, input rt.RuntimeInput, scope Scope, grants *preparedGrants) (*cstore.RuntimeExecution, error) {
	target := r.transport.Target()
	stallMS := float64(domain.FactoryStallMS.Default)
	if input.Kind == rt.Perform && input.Work != nil && input.Work.Run.Execution != nil {
		stallMS = float64(input.Work.Run.Execution.StallMS)
	}
	var runID, process any
	if scope.RunID != nil {
		runID = *scope.RunID
	}
	if named := ProcessOf(input); named != nil {
		process = string(*named)
	}
	record := jsjson.Obj(
		"id", attempt.ID, "projectId", scope.ProjectID, "actorId", scope.ActorID, "runId", runID, "revision", 0,
		"createdAt", r.now(), "updatedAt", r.now(), "kind", string(input.Kind),
		"runtimeArn", target.ARN, "qualifier", target.Qualifier, "imageRevision", target.Revision,
		"sessionId", attempt.SessionID, "inputKey", grants.inputKey, "inputDigest", grants.input.Sha256,
		"outputKey", grants.outputKey, "stallMs", stallMS, "process", process, "state", string(cstore.Prepared),
		"terminated", false, "activeMs", nil, "startedAt", nil, "completedAt", nil,
	)
	var stored json.RawMessage
	err := r.store.Atomic(lasting(ctx), func(ctx context.Context) error {
		var err error
		stored, err = r.store.Put(ctx, executions, jsjson.MustStringify(record), 0)
		return err
	})
	if err != nil {
		return nil, err
	}
	return decodeExecution(stored)
}

// sendStart sends the start once and records what the runtime answered of it.
func (r *AgentCoreRunner) sendStart(ctx context.Context, attempt *Attempt, start rt.RuntimeControl) error {
	reply, err := r.invoke(ctx, attempt.SessionID, start)
	if err != nil {
		return err
	}
	observed, err := observationOf(reply, attempt.Record)
	if err != nil {
		return err
	}
	return r.observed(ctx, attempt, observed)
}

// itself is the stop of a wait as what stopped it.
func itself(err error) error { return err }

// follow follows a started execution until its canonical output is collected; it never resends start. Glancing,
// it ends as a detached step does once a status read answered that the work runs on (see Lifecycle.Glance).
func (r *AgentCoreRunner) follow(attempt *Attempt, scope Scope, ctx, detach context.Context, glance bool) error {
	// A step whose slice ended before it reached the work still reads the work once, so a result already there
	// is collected instead of being left for a step that may come just as late.
	for first := true; ; first = false {
		if err := live(ctx); err != nil {
			return err
		}
		if detached(detach) && !first {
			return ErrWorkDetached
		}
		// Authority that could not be read is no refusal: the work keeps running and is checked again next poll.
		allowed, err := r.authorized(scope, ctx)
		if err != nil {
			return err
		}
		if !allowed {
			if err := r.pause(ctx, detach, itself); err != nil {
				return err
			}
			continue
		}
		next, err := r.followCollected(attempt, scope, ctx, detach)
		// A record lost to contention is written again by the next read, or the next step: the work goes on.
		if domain.Contended(err) {
			attempt.Output = nil
			if err := r.pause(ctx, detach, itself); err != nil {
				return err
			}
			continue
		}
		if err != nil && isFollowFatal(err) {
			return err
		}
		if err == nil && next == collectedEnd {
			return nil
		}
		if err == nil && next == collectedAgain {
			continue
		}
		runsOn, err := r.read(attempt, ctx)
		if domain.Contended(err) {
			if err := r.pause(ctx, detach, itself); err != nil {
				return err
			}
			continue
		}
		if err != nil {
			return err
		}
		if observed := attempt.Observed; observed != nil && observed.State == rt.RuntimeObservationStateUnknown && !observed.Terminated {
			return fail(domain.OutcomeUnknown)
		}
		if glance && runsOn {
			return ErrWorkDetached
		}
		if err := r.pause(ctx, detach, itself); err != nil {
			return err
		}
	}
}

// What a follow step does after reading the work's output.
const (
	// collectedNone: no output yet; the step reads the work's status.
	collectedNone = iota
	// collectedEnd: the output is collected and its authority holds.
	collectedEnd
	// collectedAgain: the output is collected but its authority could not be read; the step reads it again.
	collectedAgain
)

// followCollected collects the attempt's output, when there is one, and re-checks its authority. A failure here
// that following again could overcome leaves the step to read the work's status.
func (r *AgentCoreRunner) followCollected(attempt *Attempt, scope Scope, ctx, detach context.Context) (int, error) {
	if attempt.Output == nil {
		done, err := r.collect(ctx, attempt)
		if err != nil || !done {
			return collectedNone, err
		}
	}
	allowed, err := r.authorized(scope, ctx)
	if err != nil {
		return collectedNone, err
	}
	if allowed {
		return collectedEnd, nil
	}
	if err := r.pause(ctx, detach, itself); err != nil {
		return collectedNone, err
	}
	return collectedAgain, nil
}

// read reads the execution's exact status once and, when the session reports its model process quiet for the
// pinned stall time, orders the stall. The conductor step, not the session, judges a stall; the session stops
// the process only if it is still that quiet, and a stall time of 0 turns the judgement off. It answers whether
// the work runs on with nothing for its follower to see through: the session answered that the work is running
// and has not terminated, and no stall was ordered.
func (r *AgentCoreRunner) read(attempt *Attempt, ctx context.Context) (bool, error) {
	answered := false
	readAt := r.now()
	err := func() error {
		reply, err := r.invoke(ctx, attempt.SessionID, command(attempt.Record, rt.Status))
		if err != nil {
			return err
		}
		answered = true
		observed, err := observationOf(reply, attempt.Record)
		if err != nil {
			return err
		}
		return r.observed(ctx, attempt, observed)
	}()
	if err != nil {
		// Only a session on another revision refuses an exact status outright: a release replaced the one that
		// ran the execution, which ended with it. The round is retried from the same start point.
		if refusedOnRevision(err) {
			saved, err := r.save(ctx, attempt.Record, jsjson.Obj("state", string(cstore.Finished), "terminated", true))
			if err != nil {
				return false, err
			}
			attempt.Record, attempt.Terminated, attempt.Lost = saved, true, true
			r.confirm(attempt.ID)
			return false, infrastructure(domain.NotReady)
		}
		if domain.Contended(err) || isFollowFatal(err) {
			return false, err
		}
		// A read that brought no status of the execution adds to the time the session left unanswered, unless
		// this step's own stop cut it short.
		changes := jsjson.Obj("state", string(cstore.RuntimeExecutionStateUnknown))
		silent := !answered && ctx.Err() == nil
		var span cstore.RuntimeExecutionUnanswered
		if silent {
			span = r.unanswered(attempt.Record, readAt)
			changes.Set("unanswered", jsjson.Obj("ms", span.MS, "at", span.At))
		}
		saved, err := r.save(ctx, attempt.Record, changes)
		if err != nil {
			return false, err
		}
		attempt.Record = saved
		// Reads left unanswered for the whole stall time stall the work: the step stops it, and an end it cannot
		// confirm within the grace leaves its outcome unknown.
		stallMS := attempt.Record.StallMS
		if silent && span.MS >= stallLimit(stallMS) {
			attempt.Silent = true
			telemetry.RecordAlarmMetrics(telemetry.AlarmMetricValues{{
				Metric: telemetry.UnansweredReadStops, Value: 1,
			}}, float64(r.now()))
			return false, fail(domain.OutcomeUnknown)
		}
	}
	var quietMS *int64
	if answered && attempt.Observed != nil {
		quietMS = attempt.Observed.QuietMS
	}
	stallMS := attempt.Record.StallMS
	if !attempt.Terminated && stallMS > 0 && quietMS != nil && float64(*quietMS) >= stallMS {
		// The next status read judges again and handles whatever the session answers.
		if reply, err := r.invoke(ctx, attempt.SessionID, stallOrder(attempt.Record)); err == nil {
			if observed, err := observationOf(reply, attempt.Record); err == nil {
				_ = r.observed(ctx, attempt, observed)
			}
		}
		return false, nil
	}
	return err == nil && !attempt.Terminated && attempt.Observed != nil && attempt.Observed.State == rt.RuntimeObservationStateRunning, nil
}

// stallLimit is the quiet time a pinned stall time judges by where one is needed even with quiet-time stall
// judgement off (0): the factory rules' stall limit, which no Go domain package this one imports holds yet.
func stallLimit(stallMS float64) float64 {
	if stallMS > 0 {
		return stallMS
	}
	return float64(domain.FactoryStallMS.Default)
}

// authorized re-checks a followed execution's authority. A refusal — the actor, project, run or request no
// longer allows the work, or it was cancelled — fails and stops the work. A failure to read it, such as the
// canonical store being briefly unreachable, answers false and leaves the work running.
func (r *AgentCoreRunner) authorized(scope Scope, ctx context.Context) (bool, error) {
	err := r.authorizeIn(ctx, scope)
	if err == nil {
		return true, nil
	}
	if code := codeOf(err); ctx.Err() != nil || (code != "" && code != domain.ProviderUnavailable) {
		return false, err
	}
	return false, nil
}

// report hands the output's model calls to report; a failing reporter never changes the answer.
func report(report func(ModelCallRound), round ModelCallRound) {
	defer func() { _ = recover() }()
	report(round)
}

// decodeResult is the output's result as the contract document name defines it.
func decodeResult[T any](name string, result *rt.RuntimeResult) (*T, error) {
	raw, err := json.Marshal(result)
	if err != nil {
		return nil, fail(domain.Conflict)
	}
	var value T
	if rt.Decode(name, raw, &value) != nil {
		return nil, fail(domain.Conflict)
	}
	return &value, nil
}

// answer is the caller's answer from a collected output, given the attempt's primary failure if it had one.
// The output's model calls go to report first, whether the output answers a result or fails the call.
func (r *AgentCoreRunner) answer(attempt *Attempt, initial error, kind rt.Kind, runKind string, modelCalls func(ModelCallRound),
	ready *rt.RuntimeProbe) (*answered, error) {
	primary := initial
	output := attempt.Output
	if len(output.ModelCalls) > 0 && modelCalls != nil {
		report(modelCalls, RoundOf(attempt.ID, *output, output.Result == nil || output.Error != nil || primary != nil))
	}
	if output.Error != nil && *output.Error == rt.RuntimeErrorOutcomeUnknown {
		code := codeOf(primary)
		if code == "" {
			code = domain.OutcomeUnknown
		}
		return nil, &ClientFailure{PrimaryCode: code}
	}
	if attempt.Silent && codeOf(primary) == domain.OutcomeUnknown {
		work, err := r.silentStall(attempt, output)
		if err != nil {
			return nil, err
		}
		return &answered{work: work}, nil
	}
	// An output whose end is known settles an unknown outcome.
	if codeOf(primary) == domain.OutcomeUnknown {
		primary = nil
	}
	if code := codeOf(primary); primary != nil && code != domain.Cancelled && code != domain.BudgetExhausted && code != domain.OutcomeUnknown {
		return nil, primary
	}
	if output.Result == nil {
		code := domain.ProviderUnavailable
		if output.Error != nil {
			code = domain.Code(*output.Error)
		} else if primary != nil {
			code = codeOf(primary)
		}
		return nil, fail(code)
	}
	if kind == rt.Assess || kind == rt.KindCheck {
		if primary != nil {
			return nil, primary
		}
		if output.Error != nil {
			return nil, fail(domain.Code(*output.Error))
		}
		if kind == rt.Assess {
			if output.Result.Review == nil {
				return nil, fail(domain.Conflict)
			}
			review, err := decodeResult[rt.RuntimeReviewResult]("runtimeReviewResult", output.Result)
			if err != nil {
				return nil, err
			}
			return &answered{review: review}, nil
		}
		if output.Result.Checks == nil {
			return nil, fail(domain.Conflict)
		}
		checked, err := decodeResult[rt.RuntimeCheckResult]("runtimeCheckResult", output.Result)
		if err != nil {
			return nil, err
		}
		return &answered{check: checked}, nil
	}
	result := output.Result
	if result.Candidate == nil || string(result.Candidate.Kind) != runKind ||
		(ready != nil && (result.Model == nil || *result.Model != ready.Model || result.ToolVersion == nil ||
			ready.Readiness.Codex == nil || *result.ToolVersion != *ready.Readiness.Codex)) {
		return nil, fail(domain.Conflict)
	}
	work, err := decodeResult[rt.RuntimeWorkResult]("runtimeWorkResult", result)
	if err != nil {
		return nil, err
	}
	if primary != nil || output.Error != nil {
		interrupted := true
		work.Interrupted = &interrupted
	}
	return &answered{work: &WorkResult{RuntimeWorkResult: *work, WorkID: attempt.ID}}, nil
}

// silentStall is the answer of work the step stopped because its status reads went unanswered for the stall
// time, once its end is confirmed: a change round ends as stalled by the process its phase ran, with what it
// left, as a stall the step ordered does; other work fails as a stalled model process of its kind does; work
// that left no result is an infrastructure failure, retried from the same start point.
func (r *AgentCoreRunner) silentStall(attempt *Attempt, output *rt.RuntimeOutput) (*WorkResult, error) {
	result := output.Result
	if result == nil {
		return nil, infrastructure(domain.ProviderUnavailable)
	}
	var process *cstore.RuntimeExecutionProcess
	if attempt.Record != nil {
		process = attempt.Record.Process
	}
	if result.Candidate == nil || result.Candidate.Kind != rt.RuntimeReviewEvidenceSessionProfileStageChange || process == nil {
		return nil, fail(domain.ToolUnavailable)
	}
	work, err := decodeResult[rt.RuntimeWorkResult]("runtimeWorkResult", result)
	if err != nil {
		return nil, err
	}
	stalled := true
	stalledProcess := rt.RuntimeWorkResultStalledProcess(*process)
	work.Interrupted, work.Usage, work.Stalled, work.StalledProcess = nil, nil, &stalled, &stalledProcess
	return &WorkResult{RuntimeWorkResult: *work, WorkID: attempt.ID}, nil
}

// reattach follows execution workID, which an earlier step started for this call, to the answer the original
// call would give; it never prepares grants or resends start. An execution that was never sent did not start,
// and one on a replaced runtime target lost its session without a result: both fail as infrastructure
// failures, so the work starts again from the same point.
func (r *AgentCoreRunner) reattach(workID string, input *jsjson.Object, scope Scope, outer, detach context.Context, glance bool,
	modelCalls func(ModelCallRound)) (*answered, error) {
	raw, err := r.store.Get(lasting(outer), executions, workID)
	if err != nil {
		return nil, err
	}
	kind, _ := input.String("kind")
	var record *cstore.RuntimeExecution
	if raw != nil {
		if record, err = decodeExecution(raw); err != nil {
			return nil, err
		}
		if !sameText(record.RunID, scope.RunID) || record.ProjectID != scope.ProjectID || string(record.Kind) != kind {
			return nil, fail(domain.Conflict)
		}
		if r.isLive(record.ID) {
			return nil, fail(domain.Conflict)
		}
	}
	if record != nil && record.State == cstore.Prepared {
		closed, err := r.closeUnsent(outer, record)
		if err != nil {
			return nil, err
		}
		if closed {
			r.confirm(record.ID)
			return nil, infrastructure(domain.NotReady)
		}
		// Its own call marked it sent meanwhile: it is followed like any sent execution.
		if raw, err = r.store.Get(lasting(outer), executions, workID); err != nil {
			return nil, err
		}
		if record = nil; raw != nil {
			if record, err = decodeExecution(raw); err != nil {
				return nil, err
			}
		}
	}
	if record == nil || record.State == cstore.Prepared || neverSent(record) {
		return nil, infrastructure(domain.NotReady)
	}
	if !r.sameTarget(record) {
		if done, err := r.collect(outer, r.attemptOf(record)); err != nil || !done {
			return nil, infrastructure(domain.NotReady)
		}
	}
	return r.followRecord(record, rt.Kind(kind), runKindOf(input), remainingOf(input), outer, detach, glance, modelCalls)
}

// neverSent reports whether the record is an execution closed before its start was sent: terminated without having
// run and without an output.
func neverSent(record *cstore.RuntimeExecution) bool {
	return record.State == cstore.Finished && record.Terminated && record.StartedAt == nil &&
		record.ActiveMS != nil && *record.ActiveMS == 0 && (record.Collected == nil || !*record.Collected)
}

// followable reports whether the record is a sent modifying execution on the current target, which a later
// controller can follow to its result.
func (r *AgentCoreRunner) followable(record *cstore.RuntimeExecution) bool {
	return record.Kind == cstore.Perform && record.State != cstore.Prepared && r.sameTarget(record)
}

// attemptOf is an attempt that follows the record's sent execution.
func (r *AgentCoreRunner) attemptOf(record *cstore.RuntimeExecution) *Attempt {
	return &Attempt{ID: record.ID, SessionID: record.SessionID, Record: record, Touched: true, MayHaveStarted: true,
		Terminated: record.Terminated}
}

// followRecord follows a sent execution to its answer within remainingMS. Following takes no new place: the
// execution already holds its session. Detached, it leaves the execution running untouched.
func (r *AgentCoreRunner) followRecord(record *cstore.RuntimeExecution, kind rt.Kind, runKind string, remainingMS float64,
	outer, detach context.Context, glance bool, modelCalls func(ModelCallRound)) (*answered, error) {
	release := r.hold(record.ID)
	attempt := r.attemptOf(record)
	limit := newDeadline(outer)
	var primary error
	isDetached := false
	scope := Scope{ProjectID: record.ProjectID, ActorID: record.ActorID, RunID: record.RunID}
	err := func() error {
		allowance, err := budget(remainingMS)
		if err != nil {
			return err
		}
		limit.arm(allowance)
		if err := live(limit.ctx); err != nil {
			return err
		}
		return r.follow(attempt, scope, limit.ctx, detach, glance)
	}()
	if err != nil {
		isDetached = errors.Is(err, ErrWorkDetached) && !limit.expired.Load() && outer.Err() == nil
		primary = primaryOf(err, limit, outer)
	}
	limit.stop()
	if !isDetached {
		cleanup, cancel := r.fresh(outer)
		r.cleanup(cleanup, attempt, true)
		cancel()
	}
	release()
	if isDetached {
		return nil, ErrWorkDetached
	}
	if attempt.Lost && !limit.expired.Load() && outer.Err() == nil {
		return nil, infrastructure(domain.NotReady)
	}
	if attempt.Output == nil {
		return nil, &ClientFailure{PrimaryCode: codeOf(primary)}
	}
	return r.answer(attempt, primary, kind, runKind, modelCalls, nil)
}
