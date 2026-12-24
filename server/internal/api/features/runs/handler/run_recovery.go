package runshandler

import (
	"context"
	"encoding/json"
	"errors"
	"math"
	"slices"

	projectshandler "github.com/haandol/milo/server/internal/api/features/projects/handler"
	reviewhandler "github.com/haandol/milo/server/internal/api/features/review/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/budget"
	"github.com/haandol/milo/server/internal/domain/reviewtier"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The reasons recovery records, which the run's owner reads.
const (
	recoveryRestartReason     = "프로세스 재시작 후 실제 실행 결과와 누적 사용을 확인해야 합니다."
	recoveryUnsentReason      = "재시작으로 PR 전달이 중단되었습니다. 아무것도 보내지 않았으므로 다시 전달할 수 있습니다."
	recoveryUsedUpReason      = "누적 활성 실행시간 한도에 도달했습니다."
	recoveryPublicationWaits  = "publication_waiting"
	recoveryTerminationStage  = "termination_unknown"
	recoveryEndConfirmedAudit = "run.end_confirmed"
)

// Recover is restart recovery. A round whose execution is still live on the runtime is followed to its result and
// accepted as usual, so a restart does not end it. Other work that was executing, or parked waiting for a free
// worker, when the previous process stopped has no execution left that this process can observe. When the runner
// confirms that every execution it started has ended, such work waits for its owner (awaiting_user in stage
// interrupted): its rounds stay counted and the active time since it last started, up to this recovery, is added
// to its allowance (parked work adds none), so resuming continues within the same finite allowance. Work whose
// active start or usage is not recorded stays unknown in stage usage_unknown instead of being charged nothing.
// When the runner cannot confirm the end, the work stays unknown in stage termination_unknown and keeps its place
// and repository write reservation. Interrupted publications are then made visible, and review targets follow
// their runs.
func (r *Runs) Recover(ctx context.Context) error {
	// A running workflow round whose recorded execution is still live continues by following it, so a restart of
	// the controller does not end the round; anything else is recovered as before.
	runs, err := r.listRuns(ctx, nil)
	if err != nil {
		return err
	}
	candidates := map[string]string{}
	var followed map[string]bool
	for _, run := range runs {
		workID := Attachable(run.value)
		if run.value.Status == cstore.RunStatusRunning && !reviewtier.IsPullTask(run.value.Kind) && KnownUsage(run.value) && workID != "" {
			candidates[workID] = run.value.ID
			if followed == nil {
				followed = map[string]bool{}
			}
			followed[workID] = true
		}
	}
	var collected []CollectedRound
	cleanup, err := r.ctx.Runner.Recover(ctx, followed, Collecting(&collected))
	if err != nil {
		return err
	}
	// The runs whose live execution is followed, in the order the runner named them.
	var resumed []runningFollow
	for _, workID := range cleanup.Followed {
		id, ok := candidates[workID]
		if !ok {
			continue
		}
		if at := slices.IndexFunc(resumed, func(follow runningFollow) bool { return follow.id == id }); at >= 0 {
			resumed[at].workID = workID
			continue
		}
		resumed = append(resumed, runningFollow{id: id, workID: workID})
	}
	err = r.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
		runs, err := r.listRuns(ctx, nil)
		if err != nil {
			return err
		}
		for _, run := range runs {
			if !(run.value.Status == cstore.RunStatusRunning || run.value.Stage == "worker_waiting") ||
				slices.ContainsFunc(resumed, func(follow runningFollow) bool { return follow.id == run.value.ID }) {
				continue
			}
			usageKnown := KnownUsage(run.value)
			elapsed := 0.0
			if usageKnown && run.value.ActiveSince != nil {
				elapsed = math.Max(0, r.nowMS()-*run.value.ActiveSince)
			}
			status, stage := cstore.RunStatusUnknown, recoveryTerminationStage
			if cleanup.Terminated {
				stage = "usage_unknown"
				if usageKnown {
					status, stage = cstore.AwaitingUser, "interrupted"
				}
			}
			activeMS := run.value.ActiveMS
			if usageKnown {
				activeMS += elapsed
			}
			if _, err := r.putRun(ctx, run.object.Clone().Set("status", string(status)).Set("stage", stage).
				Set("reason", recoveryRestartReason).Set("activeMs", activeMS).Set("activeSince", nil).Set("updatedAt", r.nowMS()),
				run.value.Revision); err != nil {
				return err
			}
		}
		return nil
	})
	if err != nil {
		return err
	}
	// The recovered work's outcome is recorded: the rounds recovery collected go to their agent traces.
	r.TraceCollected(ctx, &collected)
	for _, follow := range resumed {
		r.FollowAfterRestart(follow.id, follow.workID)
	}
	if err := r.RecoverPublications(ctx, math.Inf(1)); err != nil {
		return err
	}
	return reviewhandler.SyncReviewTargets(ctx, r.ctx, nil)
}

// runningFollow is a run whose live execution restart recovery follows.
type runningFollow struct {
	id     string
	workID string
}

// TraceCollected hands the rounds a call collected without following their executions — restart recovery, a
// sweep or a read of an unclear end — to their agent traces as interrupted rounds, once their work's outcome is
// recorded: a run's round to the run's trace, a review of no run to its validation's. It empties collected.
// Observation only: it never fails the work.
func (r *Runs) TraceCollected(ctx context.Context, collected *[]CollectedRound) {
	rounds := *collected
	*collected = nil
	for _, item := range rounds {
		if item.RunID != nil && *item.RunID != "" {
			one := []runtimeplatform.ModelCallRound{item.Round}
			r.traceRounds(ctx, *item.RunID, &one)
			continue
		}
		if r.OnReviewCollected != nil {
			func() {
				defer func() { _ = recover() }()
				_ = r.OnReviewCollected(ctx, item.Round)
			}()
		}
	}
}

// FollowAfterRestart continues a round a previous controller started by following its live execution to its
// result, which is then accepted like any other round: the restart neither ends the round nor counts it twice.
func (r *Runs) FollowAfterRestart(id, workID string) {
	r.Spawn(id, ExecutionStep{Resuming: true, Attach: workID})
}

// stopUnadmitted asks work this process runs to stop when it no longer passes its admission, or was cancelled and
// resumed elsewhere; the model call in progress keeps its input. The grace counts from a recorded cancellation or
// from the instant the active-time allowance ended, whichever came first.
func (r *Runs) stopUnadmitted(ctx context.Context, run *runRecord, work *execution) {
	refused := check(!Requeued(run.value), domain.Conflict)
	if refused == nil {
		refused = r.checkAdmission(ctx, run, true)
	}
	if refused == nil {
		return
	}
	now := r.nowMS()
	left := 0.0
	if activeMS, _, err := r.usage(ctx, run); err == nil {
		left = budget.RunBudget(run.value).Limits.ActiveMS - activeMS
	}
	work.abort(&Stop{Since: math.Min(StopSince(run.value, now), now+math.Min(0, left))})
}

// RecoverPublications makes a publication interrupted by a restart wait visibly instead of looking finished, and
// keep blocking new work of the same logical change. One that never started sending is released, so the same
// change can be published again after a fresh authority check; one that may have reached the provider is settled
// only by reading the remote state back. The resident controller recovers every receipt at its start
// (admittedBefore +Inf). The dispatcher pass, which runs beside steps and requests that may still publish, passes
// an earlier admittedBefore: only receipts last written before that instant, by invocations that have surely
// ended, are recovered, and a run with a younger receipt is left to the invocation still handling it. Repeating it
// changes nothing more.
func (r *Runs) RecoverPublications(ctx context.Context, admittedBefore float64) error {
	releasedRaw, err := projectshandler.ReleaseUnsentOperations(ctx, r.ctx, admittedBefore)
	if err != nil {
		return err
	}
	var released []string
	for _, raw := range releasedRaw {
		operation, err := decode[cstore.Operation]("operations", raw)
		if err != nil {
			return err
		}
		if operation.Kind == cstore.Publish && !slices.Contains(released, operation.TargetID) {
			released = append(released, operation.TargetID)
		}
	}
	return r.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
		operations, err := list[cstore.Operation](ctx, r.ctx, "operations", nil)
		if err != nil {
			return err
		}
		var receipts []*cstore.Operation
		for _, operation := range operations {
			if operation.Kind == cstore.Publish && projectshandler.MayHaveApplied(operation) {
				receipts = append(receipts, operation)
			}
		}
		live := map[string]bool{}
		for _, operation := range receipts {
			if operation.UpdatedAt >= admittedBefore {
				live[operation.TargetID] = true
			}
		}
		pending := slices.Clone(released)
		for _, operation := range receipts {
			if !slices.Contains(pending, operation.TargetID) {
				pending = append(pending, operation.TargetID)
			}
		}
		for _, id := range pending {
			if live[id] {
				continue
			}
			run, err := r.getRun(ctx, id)
			if err != nil {
				return err
			}
			if run == nil || run.value.Kind != cstore.RunKindChange || run.value.ResultID != nil || run.value.CancelRequested ||
				(run.value.Status != cstore.RunStatusCompleted && run.value.Status != cstore.RunStatusFailed) {
				continue
			}
			sent := slices.ContainsFunc(receipts, func(operation *cstore.Operation) bool { return operation.TargetID == id })
			reason := recoveryUnsentReason
			if sent {
				reason = string(domain.OutcomeUnknown)
			}
			if _, err := r.putRun(ctx, run.object.Clone().Set("status", string(cstore.AwaitingExternal)).Set("stage", recoveryPublicationWaits).
				Set("reason", reason).Set("updatedAt", r.nowMS()), run.value.Revision); err != nil {
				return err
			}
		}
		return nil
	})
}

// recoveryObserve reads the run's executions again through the runner: supported false when the runner cannot
// read executions again.
func (r *Runs) recoveryObserve(ctx context.Context, runID string, collected *[]CollectedRound) (observation runtimeplatform.Observation, supported bool, err error) {
	observer, ok := r.ctx.Runner.(runtimeplatform.Observer)
	if !ok {
		return "", false, nil
	}
	observation, err = observer.Observe(ctx, runID, Collecting(collected))
	if errors.Is(err, errors.ErrUnsupported) {
		return "", false, nil
	}
	return observation, true, err
}

// ConfirmEnds reads again, by status and output only, the executions of work whose end could not be confirmed
// (unknown in stage termination_unknown); nothing is started, cancelled or stopped. Work whose every execution is
// confirmed ended leaves unknown as that end says (see endedOutcome) and frees its place and repository write
// reservation; work that cannot be confirmed keeps both. Work the confirmation ends counts as finished once;
// reading it again counts nothing. Without a runner that can read executions again nothing changes.
func (r *Runs) ConfirmEnds(ctx context.Context) error {
	if r.ctx.Runner == nil || r.failed() != nil || r.isStopping() {
		return nil
	}
	if _, ok := r.ctx.Runner.(runtimeplatform.Observer); !ok {
		return nil
	}
	runs, err := r.listRuns(ctx, nil)
	if err != nil {
		return err
	}
	for _, run := range runs {
		if run.value.Status != cstore.RunStatusUnknown || run.value.Stage != recoveryTerminationStage || r.runningWork(run.value.ID) != nil {
			continue
		}
		stop, err := r.confirmEnd(ctx, run)
		if err != nil || stop {
			return err
		}
	}
	return nil
}

// confirmEnd confirms one unclear end, as ConfirmEnds does; stop is true when the runner cannot read executions
// again.
func (r *Runs) confirmEnd(ctx context.Context, run *runRecord) (stop bool, err error) {
	var collected []CollectedRound
	// An execution whose output the read collected is closed whatever the run's end: its round is traced.
	defer r.TraceCollected(ctx, &collected)
	observation, supported, err := r.recoveryObserve(ctx, run.value.ID, &collected)
	if !supported {
		return true, nil
	}
	if err != nil || observation != runtimeplatform.Ended {
		return false, nil
	}
	var confirmed *runRecord
	err = r.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
		confirmed = nil
		current, err := r.requireRun(ctx, run.value.ID)
		if err != nil {
			return err
		}
		if current.value.Revision != run.value.Revision {
			return nil
		}
		outcome, err := r.endedOutcome(ctx, current)
		if err != nil {
			return err
		}
		updated, err := r.putRun(ctx, spread(current.object.Clone(), outcome).Set("settlement", nil).Set("updatedAt", r.nowMS()),
			current.value.Revision)
		if err != nil {
			return err
		}
		if err := r.ctx.Store.Audit(ctx, current.value.ProjectID, current.value.ActorID, recoveryEndConfirmedAudit, current.value.ID, r.ctx.Now()); err != nil {
			return err
		}
		confirmed = updated
		return nil
	})
	if err != nil {
		return false, err
	}
	if confirmed != nil {
		r.observeEnds([]*runRecord{confirmed})
	}
	// Held work whose hold was released before its end showed continues now.
	r.ContinueReleased(ctx, run.value.ID)
	return false, nil
}

// endedOutcome is how stopped work whose end is now established ends, as its execution would have ended it:
// cancelled, or held when only its request's hold stopped it (released since or not), when its cancellation is
// recorded, its project is no longer active or its request was cancelled; budget_exhausted once its active-time
// allowance is used up or its allowance recorded its token limit; and otherwise waiting for its owner in stage
// interrupted, as restart recovery leaves it.
// Its recorded active time and rounds stay as they are. The answer is the members to set, in the order the
// TypeScript server spreads them: status, stage, reason, activeMs, activeSince.
func (r *Runs) endedOutcome(ctx context.Context, run *runRecord) (*jsjson.Object, error) {
	var request *cstore.WorkRequest
	if run.value.RequestID != nil && *run.value.RequestID != "" {
		raw, err := r.ctx.Store.Get(ctx, "requests", *run.value.RequestID)
		if err != nil {
			return nil, err
		}
		if raw != nil {
			if request, err = decode[cstore.WorkRequest]("requests", raw); err != nil {
				return nil, err
			}
		}
	}
	active := false
	raw, err := r.ctx.Store.Get(ctx, "projects", run.value.ProjectID)
	if err != nil {
		return nil, err
	}
	if raw != nil {
		project, err := decode[cstore.Project]("projects", raw)
		if err != nil {
			return nil, err
		}
		active = project.Status == cstore.ProjectStatusActive
	}
	cancelled := run.value.CancelRequested || !active || (request != nil && request.State == cstore.WorkRequestStateCancelled)
	held := HeldStop(run.value, request, active)
	usedUp, reason := false, recoveryUsedUpReason
	if activeMS, _, err := r.usage(ctx, run); err == nil {
		usedUp = activeMS >= budget.RunBudget(run.value).Limits.ActiveMS
	}
	if !usedUp {
		if runs, err := r.allowanceRuns(ctx, run); err == nil && budget.TokensReached(runs, run.value) {
			usedUp, reason = true, tokensExhaustedReason
		}
	}
	var outcome *jsjson.Object
	switch {
	case held:
		outcome = jsjson.Obj("status", string(cstore.RunStatusCancelled), "stage", "held", "reason", HeldReason)
	case cancelled:
		outcome = jsjson.Obj("status", string(cstore.RunStatusCancelled), "stage", "cancelled", "reason", "cancelled")
	case usedUp:
		outcome = jsjson.Obj("status", string(cstore.RunStatusFailed), "stage", "budget_exhausted", "reason", reason)
	default:
		outcome = jsjson.Obj("status", string(cstore.AwaitingUser), "stage", "interrupted", "reason", EndedReason)
	}
	return budget.EndedActiveTime(outcome, run.value, r.nowMS()), nil
}

// SettleEnd is an administrator's settlement of work whose end reads could not confirm (unknown in stage
// termination_unknown), after the administrator checked the provider: the work ends as endedOutcome says, its
// unfinished execution records are closed, and its place and repository write reservation are freed. Only a
// current project administrator may settle it, at the revision they reviewed, with a reason. Right before, its
// executions are read once more: one seen still running refuses the settlement (conflict), and so does a read
// that fails (provider_unavailable); either changes nothing. The settlement keeps who, when and why on the run,
// and the audit records it. Work the settlement ends counts as finished once. Work that ends held after its hold
// was released resumes at once. Answers the run as stored afterwards.
func (r *Runs) SettleEnd(ctx context.Context, actor *cstore.User, projectID, id string, input Settlement) (json.RawMessage, error) {
	if _, err := r.ctx.Project(ctx, actor.ID, projectID, cstore.Admin); err != nil {
		return nil, err
	}
	target, err := r.requireRun(ctx, id)
	if err != nil {
		return nil, err
	}
	if err := check(target.value.ProjectID == projectID, domain.NotFound); err != nil {
		return nil, err
	}
	if err := check(target.value.Status == cstore.RunStatusUnknown && target.value.Stage == recoveryTerminationStage, domain.NotReady); err != nil {
		return nil, err
	}
	if err := check(target.value.Revision == input.Revision, domain.Conflict); err != nil {
		return nil, err
	}
	var collected []CollectedRound
	// An execution whose output the last read collected is closed whether or not the settlement holds.
	defer r.TraceCollected(ctx, &collected)
	settled, err := r.settleObserved(ctx, actor, projectID, id, input, &collected)
	if err != nil {
		return nil, err
	}
	return settled.raw(), nil
}

// settleObserved is SettleEnd once the run's admission is checked; the rounds its read collects go to collected.
func (r *Runs) settleObserved(ctx context.Context, actor *cstore.User, projectID, id string, input Settlement, collected *[]CollectedRound) (*runRecord, error) {
	observation, supported, err := r.recoveryObserve(ctx, id, collected)
	if !supported {
		observation = runtimeplatform.Unknown
	} else if err != nil {
		// A read that fails right before a settlement refuses it.
		return nil, fail(domain.ProviderUnavailable)
	}
	if err := check(observation != runtimeplatform.Running, domain.Conflict); err != nil {
		return nil, err
	}
	reason, err := r.ctx.Store.Redact(ctx, projectID, input.Reason)
	if err != nil {
		return nil, err
	}
	var settled *runRecord
	err = r.ctx.Write(ctx, actor.ID, projectID, "run.end_settled", id, func(ctx context.Context) error {
		settled = nil
		if _, err := r.ctx.Project(ctx, actor.ID, projectID, cstore.Admin); err != nil {
			return err
		}
		run, err := r.requireRun(ctx, id)
		if err != nil {
			return err
		}
		if err := check(run.value.Revision == input.Revision, domain.Conflict); err != nil {
			return err
		}
		// Its execution records no longer hold a runtime session's place once the end is settled.
		records, err := r.ctx.Store.List(ctx, "runtimeExecutions", &projectID)
		if err != nil {
			return err
		}
		for _, raw := range records {
			object, err := record(raw)
			if err != nil {
				return err
			}
			if runID, _ := object.String("runId"); runID != id {
				continue
			}
			if state, _ := object.String("state"); state == "finished" && jsjson.Truthy(member(object, "terminated")) {
				continue
			}
			revision, _ := object.Number("revision")
			next := object.Clone().Set("state", "finished").Set("terminated", true).Set("updatedAt", r.nowMS())
			if _, err := r.ctx.Store.Put(ctx, "runtimeExecutions", jsjson.MustStringify(next), int64(revision)); err != nil {
				return err
			}
		}
		outcome, err := r.endedOutcome(ctx, run)
		if err != nil {
			return err
		}
		settled, err = r.putRun(ctx, spread(run.object.Clone(), outcome).
			Set("settlement", jsjson.Obj("actorId", actor.ID, "at", r.nowMS(), "reason", reason)).Set("updatedAt", r.nowMS()),
			run.value.Revision)
		return err
	})
	if err != nil {
		return nil, err
	}
	r.observeEnds([]*runRecord{settled})
	// Held work whose hold was released meanwhile continues as the release would have continued it.
	r.ContinueReleased(ctx, id)
	return r.requireRun(ctx, id)
}

// logEnd writes the operational log of an execution's end, keyed by request, ticket, run and the last runtime
// session. Logging never changes the work it describes.
func (r *Runs) logEnd(ctx context.Context, run *runRecord) {
	if !r.ctx.Logging() {
		return
	}
	keys := platform.LogKeys{ProjectID: run.value.ProjectID, RunID: run.value.ID, Code: run.value.Stage}
	if run.value.Status == cstore.RunStatusCompleted {
		keys.Code = "completed"
	}
	if run.value.RequestID != nil && *run.value.RequestID != "" {
		keys.RequestID = *run.value.RequestID
		raw, err := r.ctx.Store.Get(ctx, "requests", *run.value.RequestID)
		if err != nil {
			return
		}
		if raw != nil {
			request, err := decode[cstore.WorkRequest]("requests", raw)
			if err != nil {
				return
			}
			if ticket, ok := request.Ticket.Get(); ok && ticket.Identifier != nil {
				keys.Ticket = *ticket.Identifier
			}
		}
	}
	records, err := r.ctx.Store.List(ctx, "runtimeExecutions", &run.value.ProjectID)
	if err != nil {
		return
	}
	latest, found := 0.0, false
	for _, raw := range records {
		object, err := record(raw)
		if err != nil {
			return
		}
		if runID, _ := object.String("runId"); runID != run.value.ID {
			continue
		}
		// The latest execution first, the store's order among equals.
		if created, _ := object.Number("createdAt"); !found || created > latest {
			latest, found = created, true
			keys.SessionID, _ = object.String("sessionId")
		}
	}
	r.ctx.Log("run.ended", keys)
}

// traceRounds hands the model calls the runner reported for the run's executions to their agent traces once the
// rounds' outcome is recorded, and empties rounds. Observation only: it never fails the run.
func (r *Runs) traceRounds(ctx context.Context, id string, rounds *[]runtimeplatform.ModelCallRound) {
	taken := *rounds
	*rounds = nil
	for _, round := range taken {
		if r.OnRound == nil {
			continue
		}
		func() {
			defer func() { _ = recover() }()
			run, err := r.requireRun(ctx, id)
			if err != nil {
				return
			}
			_ = r.OnRound(ctx, run.value, round)
		}()
	}
}

// observeEnd observes where a run's execution stopped (see OnEnded). Observation only: it never fails the work.
func (r *Runs) observeEnd(run *runRecord, started *float64, earlierRounds float64, ended, firstEnd bool) {
	if r.OnEnded == nil {
		return
	}
	defer func() { _ = recover() }()
	r.OnEnded(run.value, started, earlierRounds, ended, firstEnd)
}

// observeEnds counts, once each, the runs among runs that a committed write of this service ended without an
// execution of theirs stopping here: a cancellation, a replacement, a claim that refused them, or a confirmed or
// settled end. No span goes with them, and no first round, which only the step that recorded it counts.
func (r *Runs) observeEnds(runs []*runRecord) {
	for _, run := range runs {
		if domain.RunEnded(run.value.Status) {
			r.observeEnd(run, nil, float64(len(run.value.Attempts)), true, true)
		}
	}
}
