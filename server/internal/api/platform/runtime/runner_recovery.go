package runtimeplatform

import (
	"context"
	"time"

	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// discardDeadline bounds a workspace removal: the probe, the hook (twice its time when it installs tools first)
// and the termination grace.
func discardDeadline(hook *rt.DiscardHook, termination time.Duration) time.Duration {
	var hookMS int64
	if hook != nil {
		hookMS = hook.TimeoutMS
		if hook.Tools != nil {
			hookMS *= 2
		}
	}
	return 60*time.Second + time.Duration(hookMS)*time.Millisecond + termination
}

// discardHook is a removal's hook (a JSON value, or nil for none) as the runtime contract reads it.
func discardHook(hook any) (rt.Nullable[rt.DiscardHook], error) {
	if hook == nil {
		return rt.Nullable[rt.DiscardHook]{Present: true, Null: true}, nil
	}
	body, err := jsjson.Stringify(hook)
	var value rt.DiscardHook
	if err != nil || rt.Decode("discardHook", body, &value) != nil {
		return rt.Nullable[rt.DiscardHook]{}, fail(domain.InvalidInput)
	}
	return rt.Nullable[rt.DiscardHook]{Present: true, Value: value}, nil
}

// DiscardWorkspace removes the cached workspace of a request that ended, in that request's session, after the
// adopted profile's removal hook; the session is stopped afterwards. It is refused while an execution of the
// session may still run (conflict), and takes a free session only, never waiting for one (not_ready): it is
// only cleanup, and a later pass tries again.
func (r *AgentCoreRunner) DiscardWorkspace(ctx context.Context, owner WorkspaceOwner, hook any) (*rt.RuntimeDiscard, error) {
	return track(r, ctx, false, func(outer context.Context) (*rt.RuntimeDiscard, error) {
		sessionID := ChangeSession(owner.ProjectID, owner.RequestID)
		records, err := r.records(lasting(outer), &owner.ProjectID)
		if err != nil {
			return nil, err
		}
		for _, record := range records {
			if record.SessionID == sessionID && !(record.State == cstore.Finished && record.Terminated) {
				return nil, fail(domain.Conflict)
			}
		}
		release, err := r.permit(outer, nil, false)
		if err != nil {
			return nil, err
		}
		if release == nil {
			return nil, fail(domain.NotReady)
		}
		defer release()
		id, err := r.newID()
		if err != nil {
			return nil, err
		}
		defer func() {
			cleanup, cancel := r.fresh(outer)
			defer cancel()
			r.stopSession(cleanup, sessionID, id)
		}()
		control := rt.RuntimeControl{Version: 1, Operation: rt.Discard, ExpectedRevision: r.transport.Target().Revision}
		if control.Hook, err = discardHook(hook); err != nil {
			return nil, err
		}
		value, _ := control.Hook.Get()
		var bound *rt.DiscardHook
		if !control.Hook.Null {
			bound = &value
		}
		signal, cancel := context.WithTimeout(outer, discardDeadline(bound, r.termination))
		defer cancel()
		reply, err := r.invoke(signal, sessionID, control)
		if err != nil {
			return nil, err
		}
		if reply.Discard == nil {
			return nil, fail(domain.ProviderUnavailable)
		}
		return reply.Discard, nil
	})
}

// Recover recovers fixed identities after a restart by reads and exact cancellation only; it never recreates
// grants or resends start. A live execution in followed is left running for its run to follow and named in the
// answer (Followed is nil when followed is); every other unfinished execution is collected, or cancelled
// exactly and stopped, and stays unresolved until its end is confirmed. The model calls of each output it
// collects go to collected. A recovery already under way is shared, and reports to its own collected; it runs
// until it ends or the runner closes, whatever ctx does.
func (r *AgentCoreRunner) Recover(ctx context.Context, followed map[string]bool, collected CollectedRounds) (Recovery, error) {
	r.mu.Lock()
	if r.stopping {
		r.mu.Unlock()
		answer := Recovery{}
		if followed != nil {
			answer.Followed = []string{}
		}
		return answer, nil
	}
	running := r.recovery
	if running == nil {
		running = &recovery{done: make(chan struct{})}
		r.recovery = running
		go func() {
			running.result, running.err = r.recoverRecords(lasting(ctx), followed, collected)
			r.mu.Lock()
			r.recovery = nil
			r.mu.Unlock()
			close(running.done)
		}()
	}
	r.mu.Unlock()
	<-running.done
	return running.result, running.err
}

func (r *AgentCoreRunner) recoverRecords(ctx context.Context, followed map[string]bool, collected CollectedRounds) (Recovery, error) {
	records, err := r.records(ctx, nil)
	if err != nil {
		return Recovery{}, err
	}
	terminated := true
	var kept []string
	if followed != nil {
		kept = []string{}
	}
	for i := range records {
		record := &records[i]
		if record.State == cstore.Finished && record.Terminated {
			continue
		}
		if r.isStopping() {
			return Recovery{Terminated: false, Followed: kept}, nil
		}
		if r.isLive(record.ID) {
			terminated = false
			continue
		}
		// An execution its run follows keeps running; following it collects and ends it.
		if followed[record.ID] && r.followable(record) {
			kept = append(kept, record.ID)
			continue
		}
		if !r.settle(ctx, record, true, collected) {
			terminated = false
		}
	}
	return Recovery{Terminated: terminated, Followed: kept}, nil
}

// reportCollected hands the model calls of an output a call collected without following its execution to
// collected, as an interrupted round of the execution's run. Only the first collection of an output reports
// it: a record already collected before was reported by whoever read it then. It never changes what the call
// does.
func reportCollected(before *cstore.RuntimeExecution, attempt *Attempt, collected CollectedRounds) {
	output := attempt.Output
	if collected == nil || output == nil || len(output.ModelCalls) == 0 || (before.Collected != nil && *before.Collected) ||
		attempt.Record == nil || attempt.Record.Collected == nil || !*attempt.Record.Collected {
		return
	}
	defer func() { _ = recover() }()
	collected(RoundOf(before.ID, *output, true), before.RunID)
}

// settle ends one unfinished execution nobody follows: a never-sent one is closed, a finished one's result is
// collected and its session stopped, anything else is cancelled exactly and stopped. True once its end is
// confirmed. The model calls of an output it collects, directly or once its cancellation ended the execution,
// go to collected.
func (r *AgentCoreRunner) settle(ctx context.Context, record *cstore.RuntimeExecution, stopSession bool, collected CollectedRounds) bool {
	attempt := r.attemptOf(record)
	attempt.MayHaveStarted = record.State != cstore.Prepared
	defer reportCollected(record, attempt, collected)
	return r.settleAttempt(ctx, record, attempt, stopSession)
}

func (r *AgentCoreRunner) settleAttempt(ctx context.Context, record *cstore.RuntimeExecution, attempt *Attempt, stopSession bool) bool {
	ok, err := func() (bool, error) {
		if err := identity(record); err != nil {
			return false, err
		}
		if record.State == cstore.Prepared {
			closed, err := r.closeUnsent(ctx, record)
			if err != nil || !closed {
				return false, err
			}
			r.ended(record.ID)
			return true, nil
		}
		signal, cancel := r.fresh(ctx)
		defer cancel()
		done, err := r.collect(signal, attempt)
		if err != nil {
			return false, err
		}
		if done {
			if stopSession && r.sameTarget(record) {
				r.stopSession(signal, record.SessionID, record.ID)
			}
			return true, nil
		}
		if r.sameTarget(record) {
			r.cleanup(signal, attempt, stopSession)
		}
		if attempt.Terminated {
			r.ended(record.ID)
			return true, nil
		}
		r.unresolve(record.ID)
		return false, nil
	}()
	if err != nil {
		if !attempt.Terminated {
			r.unresolve(record.ID)
		}
		return attempt.Terminated
	}
	return ok
}

// Observe reads every unfinished execution of run runID again by its output and exact status only; it never
// sends start, cancel or stop. An execution whose output is collected, whose termination the runtime reports,
// that was never sent, or whose session a release replaced has ended. Running when one is seen still running
// (or this process follows it), Unknown when one cannot be read now, Ended otherwise.
func (r *AgentCoreRunner) Observe(ctx context.Context, runID string, collected CollectedRounds) (Observation, error) {
	if r.isStopping() {
		return Unknown, nil
	}
	return track(r, ctx, true, func(signal context.Context) (Observation, error) {
		records, err := r.records(lasting(signal), nil)
		if err != nil {
			return "", err
		}
		answer := Ended
		for i := range records {
			record := &records[i]
			if record.RunID == nil || *record.RunID != runID || (record.State == cstore.Finished && record.Terminated) {
				continue
			}
			seen, err := r.observeRecord(record, signal, collected)
			if err != nil {
				seen = Unknown
			}
			if seen == Running {
				return Running, nil
			}
			if seen == Unknown {
				answer = Unknown
			}
		}
		return answer, nil
	})
}

func (r *AgentCoreRunner) observeRecord(record *cstore.RuntimeExecution, outer context.Context, collected CollectedRounds) (Observation, error) {
	if r.isLive(record.ID) {
		return Running, nil
	}
	if err := identity(record); err != nil {
		return "", err
	}
	if record.State == cstore.Prepared {
		closed, err := r.closeUnsent(outer, record)
		if err != nil {
			return "", err
		}
		if !closed {
			// Its call marked it sent meanwhile: it may run now.
			return Running, nil
		}
		r.ended(record.ID)
		return Ended, nil
	}
	attempt := r.attemptOf(record)
	signal, cancel := context.WithTimeout(outer, PollTimeoutMS*time.Millisecond)
	defer cancel()
	if done, err := r.collect(signal, attempt); err == nil && done {
		reportCollected(record, attempt, collected)
		return Ended, nil
	}
	settled := Unknown
	if record.Terminated {
		settled = Ended
	}
	// Only the target that ran the execution can report its status.
	if !r.sameTarget(record) {
		return settled, nil
	}
	err := func() error {
		reply, err := r.invoke(signal, record.SessionID, command(record, rt.Status))
		if err != nil {
			return err
		}
		observed, err := observationOf(reply, record)
		if err != nil {
			return err
		}
		return r.observed(signal, attempt, observed)
	}()
	if err != nil {
		// A session on another revision refuses an exact status outright: the release that replaced the session
		// ended the execution with it.
		if refusedOnRevision(err) {
			if _, err := r.save(outer, record, jsjson.Obj("state", string(cstore.Finished), "terminated", true)); err != nil {
				return "", err
			}
			r.ended(record.ID)
			return Ended, nil
		}
		return settled, nil
	}
	if attempt.Terminated {
		r.mu.Lock()
		delete(r.unresolved, record.ID)
		r.mu.Unlock()
		return Ended, nil
	}
	if state := attempt.Observed.State; state == rt.RuntimeObservationStateRunning || state == rt.Starting {
		return Running, nil
	}
	return Unknown, nil
}

// Sweep ends the executions no step follows any more: every unfinished execution started more than
// olderThanMS ago that is not in followed. Without a resident controller nothing else would end the execution of
// a run that stopped while its work kept running, and it would hold a session for good. A request's modifying
// rounds share one session, so a session an execution still followed uses is never stopped: ending an older
// execution there cancels only that execution. The model calls of each output it collects go to collected.
func (r *AgentCoreRunner) Sweep(ctx context.Context, followed map[string]bool, olderThanMS int64, collected CollectedRounds) error {
	if r.isStopping() {
		return nil
	}
	ctx = lasting(ctx)
	records, err := r.records(ctx, nil)
	if err != nil {
		return err
	}
	inUse := map[string]bool{}
	for _, record := range records {
		if !record.Terminated && (followed[record.ID] || r.isLive(record.ID)) {
			inUse[record.SessionID] = true
		}
	}
	for i := range records {
		record := &records[i]
		if r.isStopping() {
			return nil
		}
		if record.State == cstore.Finished && record.Terminated {
			continue
		}
		if followed[record.ID] || r.isLive(record.ID) {
			continue
		}
		if float64(r.now())-record.CreatedAt < float64(olderThanMS) {
			continue
		}
		r.settle(ctx, record, !inUse[record.SessionID], collected)
	}
	return nil
}
