package runshandler

import (
	"context"
	"errors"
	"slices"
	"strings"

	profiledomain "github.com/haandol/milo/server/internal/api/features/profile/domain"
	reviewdomain "github.com/haandol/milo/server/internal/api/features/review/domain"
	runsdomain "github.com/haandol/milo/server/internal/api/features/runs/domain"
	"github.com/haandol/milo/server/internal/api/platform"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/budget"
	"github.com/haandol/milo/server/internal/domain/reviewtier"
	"github.com/haandol/milo/server/internal/domain/ticket"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The texts a preserved round's attempt and a run out of allowance record.
const (
	preservedIsolationSummary   = "격리를 벗어난 쓰기가 감지된 라운드의 결과를 근거로만 보존했습니다."
	preservedInterruptedSummary = "중단된 실행의 부분 결과를 보존했습니다."
	preservedUnacceptedSummary  = "수락하지 않은 라운드의 결과를 근거로 보존했습니다."
	budgetExhaustedReason       = "누적 활성 실행시간 한도에 도달했습니다."
	tokensExhaustedReason       = "누적 토큰 한도에 도달했습니다."
)

// preserveRound keeps a counted code round that is not accepted as the run's result: an interrupted
// execution, or one whose admission or source version no longer held when the model returned. Its changes and
// actual checks stay on the run and its attempts with a verification that remains unconfirmed (note joins its
// reasons), so the round does not vanish from the history. A round that changed files outside the reviewed
// scope, touched protected paths without an approved decision, or claimed that it needs a contract outside the
// scope keeps its changes on the attempt and returns a ready request to decision confirmation, as an accepted
// round would. With review, such a round that was not cancelled leaves the run waiting for that confirmation in
// scope_review, with its active time recorded; the answer says whether it does. A round whose runner saw it
// cross an isolation boundary is evidence only: the run keeps the changes, checks and checkpoint it had, the
// attempt keeps the round's changes, and a run that was not cancelled stops in isolation_violation for manual
// review (answered true). A result whose candidate is not a change round, and a run requeued meanwhile, keep
// nothing (false). The audit records run.round_recorded.
func (r *Runs) preserveRound(ctx context.Context, id string, result *jsjson.Object, snapshot *rt.RuntimeSnapshot, note string, review bool) (bool, error) {
	partial, ok := execCandidate(member(result, "candidate"))
	if !ok || member(partial, "kind") != string(cstore.RunKindChange) {
		return false, nil
	}
	violated := member(result, "isolationViolated") == true
	owner, err := r.requireRun(ctx, id)
	if err != nil {
		return false, err
	}
	hooks, err := roundHooks(ctx, r.ctx, owner.value.ProjectID, member(result, "hooks"))
	if err != nil {
		return false, err
	}
	changes, checks := member(partial, "changes"), member(partial, "checks")
	changeValues, _ := typed[[]cstore.FileChange](changes)
	answer := false
	err = r.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
		answer = false
		current, err := r.requireRun(ctx, id)
		if err != nil {
			return err
		}
		if current.value.Kind != cstore.RunKindChange || Requeued(current.value) {
			return nil
		}
		verification := reviewdomain.VerifyBusinessChange(reviewdomain.BusinessChange{
			Analysis: rawJSON(member(current.object, "analysisSnapshot")), Profile: rawJSON(member(current.object, "profile")),
			Snapshot: snapshot, Changes: rawJSON(changes), Checks: rawJSON(checks), WorkflowComplete: false})
		verification.Reasons = append(verification.Reasons, note)
		outside := member(partial, "scopeChanged") == true || verification.Verdict == cstore.BusinessVerificationVerdictViolated ||
			slices.ContainsFunc(changeValues, func(change cstore.FileChange) bool {
				return domain.IsProtectedPath(change.Path) && len(current.value.DecisionIDS) == 0
			})
		request, err := r.execRequest(ctx, current)
		if err != nil {
			return err
		}
		live := !current.value.CancelRequested && (request == nil || request.value.State != cstore.WorkRequestStateCancelled)
		waits := outside && review && live && !violated
		stops := violated && live
		_, round, err := r.usage(ctx, current)
		if err != nil {
			return err
		}
		// An interrupted round in scope keeps its progress for the resumed run; anything else stays evidence.
		var checkpoint *cstore.RunCheckpoint
		if stored, ok := current.value.Checkpoint.Get(); ok {
			checkpoint = &stored
		}
		advances := note == InterruptedRound && !outside && !violated
		progress := runsdomain.RoundProgress(checkpoint, changeValues, round, advances)
		verified := verificationRecord(verification, items(checks), nil)
		summary := preservedUnacceptedSummary
		switch {
		case violated:
			summary = preservedIsolationSummary
		case note == InterruptedRound:
			summary = preservedInterruptedSummary
		}
		observations := member(result, "workflowObservations")
		if nullish(observations) {
			observations = []any{}
		}
		attempt := jsjson.Obj("round", round, "checks", checks, "summary", summary, "workflowObservations", observations,
			"businessVerification", verified)
		// Changes outside the approved scope, or of a round that crossed its isolation, stay reviewable without
		// becoming what the run delivers or where a later round starts.
		if outside || violated {
			attempt.Set("changes", changes)
		}
		if violated {
			attempt.Set("isolationViolated", true)
		}
		if len(hooks) > 0 {
			attempt.Set("hooks", HookRecords(hooks))
		}
		attempt.Set("start", jsjson.Obj("round", orNumber(progress.Start.Round), "digest", progress.Start.Digest)).
			Set("roundPaths", stringList(progress.RoundPaths))
		if workspace := member(result, "workspace"); jsjson.Truthy(workspace) {
			attempt.Set("workspace", workspace)
		}
		if workID := member(result, "workId"); jsjson.Truthy(workID) {
			attempt.Set("workId", workID)
		}
		now := r.nowMS()
		object := current.object.Clone()
		if !violated {
			object.Set("changes", changes).Set("checks", checks).Set("businessVerification", verified).Set("workflowObservations", observations)
		}
		var checkpointValue any
		if advances {
			checkpointValue = jsjson.Obj("round", round, "digest", progress.Checkpoint.Digest, "changes", changes)
		} else {
			checkpointValue = orNull(member(current.object, "checkpoint"))
		}
		attempts := append(slices.Clone(items(member(current.object, "attempts"))), attempt)
		object.Set("checkpoint", checkpointValue).Set("attempts", attempts).Set("model", member(result, "model")).
			Set("toolVersion", member(result, "toolVersion")).
			// The round's tokens were spent even though its result is not the run's.
			Set("usage", roundUsage(current, result)).
			Set("rateLimits", latestRateLimits(current, member(result, "rateLimits")))
		if waits {
			budget.EndedActiveTime(object, current.value, now).Set("status", string(cstore.AwaitingUser)).Set("stage", "scope_review").
				Set("reason", ScopeReview)
		}
		if stops {
			budget.EndedActiveTime(object, current.value, now).Set("status", string(cstore.RunStatusFailed)).Set("stage", "isolation_violation").
				Set("reason", IsolationReason)
		}
		if _, err := r.putRun(ctx, object.Set("updatedAt", now), current.value.Revision); err != nil {
			return err
		}
		// What a round that crossed its isolation claims about the scope is not a basis for a decision.
		if outside && !violated && request != nil && request.value.State == cstore.Ready {
			if _, err := putEntry[cstore.WorkRequest](ctx, r.ctx, "requests", request.object.Clone().Set("state", string(cstore.NeedsDecision)).
				Set("updatedAt", now), request.value.Revision); err != nil {
				return err
			}
		}
		if err := r.ctx.Store.Audit(ctx, current.value.ProjectID, current.value.ActorID, "run.round_recorded", id, r.ctx.Now()); err != nil {
			return err
		}
		answer = waits || stops
		return nil
	})
	return answer, err
}

// windowRetryDelayMS is how long work that waits for the installation's daily token window waits before it is
// due again: the longest retry wait of its profile.
func windowRetryDelayMS(run *cstore.RunsClass) float64 {
	if limit := roundsRetryCap(run); limit != nil {
		return *limit
	}
	return domain.FactoryRetryBackoffMS.Default
}

// roundsRetryCap is the profile's cap of the wait before an infrastructure retry, nil for the default.
func roundsRetryCap(run *cstore.RunsClass) *float64 {
	if run.Profile.Factory == nil || run.Profile.Factory.Agent == nil {
		return nil
	}
	return run.Profile.Factory.Agent.RetryBackoffMaxMS
}

// postponeRetry moves a due retry whose ticket could not be read before its claim to its next attempt, after
// the next attempt's wait; nothing else of the work changes, and the audit records run.retry_scheduled.
// Answers when that attempt is due, or nil when the work no longer waits for a retry.
func (r *Runs) postponeRetry(ctx context.Context, id string) (*float64, error) {
	var due *float64
	err := r.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
		due = nil
		run, err := r.requireRun(ctx, id)
		if err != nil {
			return err
		}
		retry, ok := run.value.Retry.Get()
		if run.value.Status != cstore.RunStatusQueued || run.value.Stage != "retry_waiting" || !ok {
			return nil
		}
		failures := retry.Failures + 1
		dueAt := r.nowMS() + ticket.RetryDelayMS(int(failures), roundsRetryCap(run.value))
		if _, err := r.putRun(ctx, run.object.Clone().Set("retry", jsjson.Obj("failures", failures, "dueAt", dueAt)).
			Set("updatedAt", r.nowMS()), run.value.Revision); err != nil {
			return err
		}
		if err := r.ctx.Store.Audit(ctx, run.value.ProjectID, run.value.ActorID, "run.retry_scheduled", id, r.ctx.Now()); err != nil {
			return err
		}
		due = &dueAt
		return nil
	})
	return due, err
}

// scheduleRetry parks a run whose round ended in an infrastructure failure before its work started: it waits
// as queued in retry_waiting until 10 s × 2^(n − 1) after the failure (n consecutive failures), capped by its
// profile's retry wait, and the round and active time it used are given back. The due time and the count are
// durable, so a restart keeps them; the audit records run.retry_scheduled and the operational log the retry.
// Work that was cancelled, held or whose project stopped meanwhile ends as it would have (false); work
// requeued meanwhile belongs to its next claim (true, nothing written).
func (r *Runs) scheduleRetry(ctx context.Context, id string, failure *InfrastructureRetry) (bool, error) {
	var parked *runRecord
	var request *entry[cstore.WorkRequest]
	refused := false
	err := r.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
		parked, request, refused = nil, nil, false
		run, err := r.requireRun(ctx, id)
		if err != nil {
			return err
		}
		// Work cancelled and resumed by someone else while it waited for a worker belongs to its next claim.
		if Requeued(run.value) {
			return nil
		}
		if request, err = r.execRequest(ctx, run); err != nil {
			return err
		}
		project, err := requireEntry[cstore.Project](ctx, r.ctx, "projects", run.value.ProjectID)
		if err != nil {
			return err
		}
		hold := false
		if request != nil {
			_, hold = request.value.Hold.Get()
		}
		if run.value.CancelRequested || project.value.Status != cstore.ProjectStatusActive ||
			(request != nil && request.value.State == cstore.WorkRequestStateCancelled) || hold {
			refused = true
			return nil
		}
		failures := 1.0
		if retry, ok := run.value.Retry.Get(); ok {
			failures = retry.Failures + 1
		}
		now := r.nowMS()
		dueAt := now + ticket.RetryDelayMS(int(failures), roundsRetryCap(run.value))
		if failure.Window {
			failures, dueAt = failures-1, now+windowRetryDelayMS(run.value)
		}
		object := run.object.Clone().Set("status", string(cstore.RunStatusQueued)).Set("stage", "retry_waiting").Set("reason", failure.Code).
			Set("activeMs", failure.ActiveMS).Set("activeSince", nil).Set("rounds", failure.Rounds).
			Set("retry", jsjson.Obj("failures", failures, "dueAt", dueAt)).Set("updatedAt", now)
		if parked, err = r.putRun(ctx, object, run.value.Revision); err != nil {
			return err
		}
		return r.ctx.Store.Audit(ctx, run.value.ProjectID, run.value.ActorID, "run.retry_scheduled", id, r.ctx.Now())
	})
	if err != nil {
		return false, err
	}
	if refused {
		return false, nil
	}
	if parked != nil {
		retry, _ := parked.value.Retry.Get()
		keys := platform.LogKeys{ProjectID: parked.value.ProjectID, RunID: id, Code: failure.Code, Failures: &retry.Failures, DueAt: &retry.DueAt}
		if parked.value.RequestID != nil {
			keys.RequestID = *parked.value.RequestID
		}
		keys.Ticket = roundsTicketIdentifier(request)
		r.ctx.Log("run.retry_scheduled", keys)
	}
	return true, nil
}

// roundsTicketIdentifier is the human identifier of the request's ticket, "" without one.
func roundsTicketIdentifier(request *entry[cstore.WorkRequest]) string {
	if request == nil {
		return ""
	}
	if snapshot, ok := request.value.Ticket.Get(); ok && snapshot.Identifier != nil {
		return *snapshot.Identifier
	}
	return ""
}

// recordFailedEnd records the end of work whose execution failed and was neither retried nor detached:
// unconfirmed (outcome_unknown), cancelled — held when its request's hold stopped it — or failed, with the
// stage and reason its failure gives: a pull request round that crossed its isolation, the end of its
// allowance (its active time, or the tokens its allowance recorded), a malformed model answer, a repository snapshot past its limit, a work template that failed, or the failure's code. Answers whether an
// earlier write had already ended the work; work requeued meanwhile is left to its next claim.
func (r *Runs) recordFailedEnd(ctx context.Context, id string, failure error) (bool, error) {
	code := domain.InternalError
	var retry *InfrastructureRetry
	if errors.As(failure, &retry) {
		code = domain.Code(retry.Code)
	} else if public := codeOf(failure); public != "" {
		code = public
	}
	var template *profiledomain.TemplateError
	errors.As(failure, &template)
	var rejectedError *domain.ModelOutputRejected
	rejected := errors.As(failure, &rejectedError)
	var snapshotError *domain.SnapshotTooLarge
	tooLarge := errors.As(failure, &snapshotError)
	endedBefore := false
	var logged *runRecord
	var loggedRequest *entry[cstore.WorkRequest]
	err := r.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
		endedBefore, logged, loggedRequest = false, nil, nil
		run, err := r.requireRun(ctx, id)
		if err != nil {
			return err
		}
		// Work cancelled and resumed by someone else while it waited for a worker belongs to its next claim.
		if Requeued(run.value) {
			return nil
		}
		endedBefore = domain.RunEnded(run.value.Status)
		// An end someone else recorded (a confirmation of an unclear end, a settlement) stands: a late outcome of
		// this execution, such as a start refused because that end settled its record, never rewrites it.
		if endedBefore {
			return nil
		}
		runs, err := r.allowanceRuns(ctx, run)
		if err != nil {
			return err
		}
		activeMS, _, err := budget.Usage(runs, run.value, r.nowMS())
		if err != nil {
			return err
		}
		timeSpent := activeMS >= budget.RunBudget(run.value).Limits.ActiveMS
		tokensSpent := budget.TokensReached(runs, run.value)
		spent := timeSpent || tokensSpent
		request, err := r.execRequest(ctx, run)
		if err != nil {
			return err
		}
		project, err := requireEntry[cstore.Project](ctx, r.ctx, "projects", run.value.ProjectID)
		if err != nil {
			return err
		}
		active := project.value.Status == cstore.ProjectStatusActive
		cancelled := run.value.CancelRequested || !active || (request != nil && request.value.State == cstore.WorkRequestStateCancelled)
		// Work stopped by its request's hold waits for the ticket's return instead of looking cancelled.
		var requestValue *cstore.WorkRequest
		if request != nil {
			requestValue = request.value
		}
		held := cancelled && HeldStop(run.value, requestValue, active)
		// A pull request round whose runner saw it cross an isolation boundary stops for manual review, as a
		// change run's round does; its recorded attempt keeps the round's changes as evidence.
		attempts := run.value.Attempts
		violated := code != domain.OutcomeUnknown && !cancelled && reviewtier.IsPullTask(run.value.Kind) && len(attempts) > 0 &&
			attempts[len(attempts)-1].IsolationViolated != nil && *attempts[len(attempts)-1].IsolationViolated
		unknown := code == domain.OutcomeUnknown
		status := cstore.RunStatusFailed
		switch {
		case unknown:
			status = cstore.RunStatusUnknown
		case cancelled:
			status = cstore.RunStatusCancelled
		}
		var stage, reason string
		switch {
		case unknown:
			stage = "termination_unknown"
		case held:
			stage = "held"
		case violated:
			stage = "isolation_violation"
		case spent:
			stage = "budget_exhausted"
		case rejected && len(rejectedError.Unverified) > 0:
			stage = domain.ReviewUnverifiedStage
		case rejected:
			stage = domain.ModelOutputRejectedStage
		case tooLarge:
			stage = domain.SnapshotTooLargeStage
		case template != nil:
			stage = "template_error"
		default:
			stage = string(code)
		}
		switch {
		case held:
			reason = HeldReason
		case violated:
			reason = IsolationReason
		case timeSpent:
			reason = budgetExhaustedReason
		case tokensSpent:
			reason = tokensExhaustedReason
		case rejected && len(rejectedError.Unverified) > 0:
			reason = ReviewUnverifiedReason + " " + strings.Join(rejectedError.Unverified, " ")
		case rejected:
			reason = ModelOutputRejectedReason
		case tooLarge:
			reason = domain.SnapshotTooLargeReason
		case template != nil:
			reason = TemplateReason(template.Phase)
		default:
			reason = string(code)
		}
		now := r.nowMS()
		object := budget.EndedActiveTime(run.object.Clone(), run.value, now).Set("status", string(status)).Set("stage", stage).Set("reason", reason)
		// A run that ends on its template keeps why, also once its changes are delivered as a draft.
		if !unknown && !held && !violated && !spent && template != nil {
			object.Set("templateError", TemplateReason(template.Phase))
		}
		// Only consecutive infrastructure failures count towards the next wait.
		if jsjson.Truthy(member(run.object, "retry")) {
			object.Set("retry", nil)
		}
		if _, err := r.putRun(ctx, object.Set("updatedAt", now), run.value.Revision); err != nil {
			return err
		}
		if template != nil {
			logged, loggedRequest = run, request
		}
		return nil
	})
	if err != nil {
		return false, err
	}
	if logged != nil {
		keys := platform.LogKeys{ProjectID: logged.value.ProjectID, RunID: logged.value.ID, Code: "template_" + string(template.Phase) + "_error",
			Ticket: roundsTicketIdentifier(loggedRequest)}
		if logged.value.RequestID != nil {
			keys.RequestID = *logged.value.RequestID
		}
		r.ctx.Log("run.template_failed", keys)
	}
	return endedBefore, nil
}
