package runshandler

import (
	"context"
	"encoding/json"
	"errors"
	"slices"

	deliveryhandler "github.com/haandol/milo/server/internal/api/features/delivery/handler"
	factoryloopdomain "github.com/haandol/milo/server/internal/api/features/factory-loop/domain"
	profilehandler "github.com/haandol/milo/server/internal/api/features/profile/handler"
	requestsdomain "github.com/haandol/milo/server/internal/api/features/requests/domain"
	requestshandler "github.com/haandol/milo/server/internal/api/features/requests/handler"
	reviewhandler "github.com/haandol/milo/server/internal/api/features/review/handler"
	ticketshandler "github.com/haandol/milo/server/internal/api/features/tickets/handler"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/budget"
	"github.com/haandol/milo/server/internal/domain/improvement"
	"github.com/haandol/milo/server/internal/domain/reviewtier"
	"github.com/haandol/milo/server/internal/domain/ticket"
	"github.com/haandol/milo/server/internal/domain/workscope"
	"github.com/haandol/milo/server/internal/jsjson"
)

// supersededReason is why project preparation waiting for a user on an older source version was replaced.
const supersededReason = "현재 코드 버전의 준비로 대체했습니다."

// pullSupersededReason is why a queued pull request task for an older state of its pull request was cancelled.
const pullSupersededReason = "PR의 현재 상태가 바뀌어 이 작업의 결과를 쓰지 않습니다."

// admissionKinds are the kinds of work Enqueue queues.
var admissionKinds = []cstore.TaskKind{cstore.TaskKindBaseline, cstore.TaskKindOntology, cstore.TaskKindAnalysis,
	cstore.TaskKindDecision, cstore.TaskKindChange, cstore.TaskKindReview}

// Enqueue queues work under the actor's current authority, or answers the active run of the same logical work.
// Work on a request (analysis, decision drafting, code work) needs current contributor access and must be
// started by the request's requester, its assignee or a project administrator, whether the request came from a
// ticket event or was typed into the console. Project preparation needs an administrator, and model generation
// an administrator or designated domain expert who, for generation tied to a request, also owns that request. A
// cancelled request answers cancelled; a request revision that a newer ticket revision or answer replaced starts
// no work except reviews of what it already produced (conflict); the project must be active with a validated
// profile whose workflow includes the stage (not_ready). The run fixes what it works from: the request text and,
// for decision and code work, its analysis; the current source version, baseline and adopted model; the profile
// with its checks, workflow and limits; the request's approved decision revisions; and the basis. Later changes
// to any of them are noticed by the admission checks before each start and round, never silently taken over by
// admitted work. Work of the same logical request continues the allowance of its latest run. Analysis waits
// with not_ready while its baseline's model re-evaluation is pending; a re-evaluation that is needed but not
// queued yet is queued first, in the same write, under a current administrator's authority. Whoever asks, a
// split request starts no work of its own and a subtask's code work waits until the subtasks it depends on
// merged or ended without a change (not_ready); an unstarted subtask of a cancelled parent starts nothing
// (cancelled), nor does a subtask of a replaced parent revision (conflict). The answer is the run as stored.
func (r *Runs) Enqueue(ctx context.Context, actor *cstore.User, projectID string, kind cstore.TaskKind, requestID *string,
	options EnqueueOptions) (json.RawMessage, error) {
	if err := check(!r.isStopping(), domain.NotReady); err != nil {
		return nil, err
	}
	project, err := r.admissionProject(ctx, actor, projectID, kind)
	if err != nil {
		return nil, err
	}
	if err := r.ctx.Active(project); err != nil {
		return nil, err
	}
	var request *entry[cstore.WorkRequest]
	if requestID != nil && *requestID != "" {
		if request, err = requireEntry[cstore.WorkRequest](ctx, r.ctx, "requests", *requestID); err != nil {
			return nil, err
		}
		if err := check(request.value.ProjectID == projectID, domain.NotFound); err != nil {
			return nil, err
		}
		if _, err := r.ctx.OwnRequest(ctx, actor.ID, request.value); err != nil {
			return nil, err
		}
	}
	if err := check(slices.Contains(admissionKinds, kind), domain.InvalidInput); err != nil {
		return nil, err
	}
	preparation := kind == cstore.TaskKindBaseline || kind == cstore.TaskKindOntology || kind == cstore.TaskKindReview
	if err := check(preparation || request != nil, domain.InvalidInput); err != nil {
		return nil, err
	}
	var review *entry[cstore.Review]
	if options.ReviewID != "" {
		if review, err = requireEntry[cstore.Review](ctx, r.ctx, "reviews", options.ReviewID); err != nil {
			return nil, err
		}
		if err := check(review.value.ProjectID == projectID && sameOptional(review.value.RequestID, requestID), domain.NotFound); err != nil {
			return nil, err
		}
		if err := reviewhandler.AssertReviewAdmission(ctx, r.ctx, actor.ID, review.value); err != nil {
			return nil, err
		}
	}
	if kind == cstore.TaskKindReview {
		if err := check(review != nil && options.ReviewRevision != 0, domain.InvalidInput); err != nil {
			return nil, err
		}
		if review.value.RunID != nil && *review.value.RunID != "" && review.value.RequestedFromRevision != nil &&
			*review.value.RequestedFromRevision == options.ReviewRevision {
			return r.ctx.Store.Require(ctx, "runs", *review.value.RunID)
		}
		if err := check(review.value.Revision == options.ReviewRevision, domain.Conflict); err != nil {
			return nil, err
		}
	}
	source, err := r.ctx.CurrentSource(ctx, actor.ID, projectID)
	if err != nil {
		return nil, err
	}
	target := projectID
	if requestID != nil {
		target = *requestID
	}
	run, err := r.queueing(ctx, actor, projectID, "run.queued", target, func(ctx context.Context, ended *[]*runRecord) (*runRecord, error) {
		return r.admit(ctx, actor, projectID, kind, request, review, options, source, ended)
	})
	if err != nil {
		return nil, err
	}
	return run.raw(), nil
}

// admissionProject is the project the actor may start work of the kind in: business-model generation needs an
// administrator or designated domain expert, project preparation an administrator, other work a contributor.
func (r *Runs) admissionProject(ctx context.Context, actor *cstore.User, projectID string, kind cstore.TaskKind) (*cstore.Project, error) {
	switch kind {
	case cstore.TaskKindOntology:
		return r.ctx.BusinessModelOwner(ctx, actor.ID, projectID)
	case cstore.TaskKindBaseline:
		return r.ctx.Project(ctx, actor.ID, projectID, cstore.Admin)
	}
	return r.ctx.Project(ctx, actor.ID, projectID, cstore.Contributor)
}

// sameOptional reports whether two optional ids are the same, absence included.
func sameOptional(a, b *string) bool {
	if a == nil || b == nil {
		return a == nil && b == nil
	}
	return *a == *b
}

// EnqueuePullTask queues a task of one Milo pull request delivered for a request, under the actor's current
// authority over that request, or answers the task already queued or executing for the same remote state. The
// task continues the allowance of the run that delivered the pull request: a review or re-check uses active
// time only, while a conflict resolution or CI repair also counts as one code-modification round of the request
// and is admitted only while the request stands behind the pull request's change (see
// deliveryhandler.PullWorkStops). An exhausted allowance, for a modifying task also one whose rounds are used
// up, is refused with budget_exhausted before anything is written. A queued task for an older state of the same
// pull request is cancelled, since its result could never be used. The task fixes the current profile, so a
// re-check runs exactly the registered checks. The answer is the run as stored.
func (r *Runs) EnqueuePullTask(ctx context.Context, actor *cstore.User, projectID string, task PullTask) (json.RawMessage, error) {
	if err := check(!r.isStopping(), domain.NotReady); err != nil {
		return nil, err
	}
	run, err := r.queueing(ctx, actor, projectID, "run.queued", task.PullID, func(ctx context.Context, ended *[]*runRecord) (*runRecord, error) {
		return r.admitPullTask(ctx, actor, projectID, task, ended)
	})
	if err != nil {
		return nil, err
	}
	return run.raw(), nil
}

func (r *Runs) admitPullTask(ctx context.Context, actor *cstore.User, projectID string, task PullTask, ended *[]*runRecord) (*runRecord, error) {
	c := r.ctx
	project, err := c.Project(ctx, actor.ID, projectID, cstore.Contributor)
	if err != nil {
		return nil, err
	}
	if err := c.Active(project); err != nil {
		return nil, err
	}
	pull, err := requireEntry[cstore.PullsClass](ctx, c, "pulls", task.PullID)
	if err != nil {
		return nil, err
	}
	if err := check(pull.value.ProjectID == projectID, domain.NotFound); err != nil {
		return nil, err
	}
	delivered, err := r.requireRun(ctx, pull.value.RunID)
	if err != nil {
		return nil, err
	}
	if err := check(delivered.value.Kind == cstore.RunKindChange && delivered.value.RequestID != nil && *delivered.value.RequestID != "",
		domain.NotReady); err != nil {
		return nil, err
	}
	request, err := requireEntry[cstore.WorkRequest](ctx, c, "requests", *delivered.value.RequestID)
	if err != nil {
		return nil, err
	}
	if _, err := c.OwnRequest(ctx, actor.ID, request.value); err != nil {
		return nil, err
	}
	if err := check(request.value.State != cstore.WorkRequestStateCancelled, domain.Cancelled); err != nil {
		return nil, err
	}
	modifying := ModifyingPullTask(task.Kind)
	// A round that commits to the pull request needs a request that still stands behind its change.
	if modifying {
		stops, err := deliveryhandler.PullWorkStops(ctx, c.Store, ticketshandler.Waits{Ctx: c}, delivered.value, false)
		if err != nil {
			return nil, err
		}
		if err := check(len(stops) == 0, domain.NotReady); err != nil {
			return nil, err
		}
	}
	projectRuns, err := r.listRuns(ctx, &projectID)
	if err != nil {
		return nil, err
	}
	var earlier []*runRecord
	for _, run := range projectRuns {
		if run.value.Kind == task.Kind && run.value.PullTask != nil && run.value.PullTask.PullID == task.PullID && activeStatus(run.value.Status) {
			earlier = append(earlier, run)
		}
	}
	for _, run := range earlier {
		if run.value.PullTask.Fingerprint == task.Fingerprint {
			return run, nil
		}
	}
	// Work not begun is superseded, also work waiting to be tried again after an infrastructure failure.
	for _, stale := range earlier {
		if stale.value.Status != cstore.RunStatusQueued || (stale.value.Stage != "queued" && stale.value.Stage != "retry_waiting") {
			continue
		}
		cancelled, err := r.putRun(ctx, stale.object.Clone().Set("status", string(cstore.RunStatusCancelled)).Set("stage", "superseded").
			Set("reason", pullSupersededReason).Set("cancelRequested", true).Set("updatedAt", r.nowMS()), stale.value.Revision)
		if err != nil {
			return nil, err
		}
		*ended = append(*ended, cancelled)
	}
	allowance := budget.RunBudget(delivered.value)
	shared := *delivered.value
	shared.Budget = &allowance
	activeMS, rounds, err := budget.Usage(runValues(projectRuns), &shared, r.nowMS())
	if err != nil {
		return nil, err
	}
	if err := check(activeMS < allowance.Limits.ActiveMS && (!modifying || rounds < allowance.Limits.Rounds) &&
		budget.TokensLeft(runValues(projectRuns), &shared), domain.BudgetExhausted); err != nil {
		return nil, err
	}
	profile, err := requireEntry[cstore.Profile](ctx, c, "profiles", project.ProfileID)
	if err != nil {
		return nil, err
	}
	if err := check(profile.value.Validated, domain.NotReady); err != nil {
		return nil, err
	}
	if task.Kind == cstore.PullCheck {
		if err := check(len(profile.value.Checks) > 0, domain.NotReady); err != nil {
			return nil, err
		}
	}
	entity, err := c.Entity(projectID, "")
	if err != nil {
		return nil, err
	}
	pullTask := jsjson.Obj("pullId", task.PullID, "headSha", task.HeadSHA, "baseSha", task.BaseSHA, "fingerprint", task.Fingerprint)
	if task.Failures != nil {
		pullTask.Set("failures", task.Failures)
	}
	passed, err := ticketshandler.PassedTicketReview(ctx, c, request.value)
	if err != nil {
		return nil, err
	}
	snapshot := jsjson.Obj("id", request.value.ID, "title", request.value.Title,
		"body", admissionRequestBody(request.value.Body, passed), "source", member(request.object, "source"))
	run := entity.Object().Set("kind", string(task.Kind)).Set("pullTask", pullTask).Set("budget", admissionBudget(delivered)).
		Set("requestSnapshot", snapshot).Set("requestId", request.value.ID).Set("logicalKey", "pull:"+task.PullID).
		Set("actorId", actor.ID).Set("originalActorId", actor.ID).Set("resumedBy", []any{}).
		Set("status", string(cstore.RunStatusQueued)).Set("stage", "queued").Set("reason", nil).Set("sourceSha", task.HeadSHA).
		Set("baselineId", optionalText(project.BaselineID)).Set("ontologyId", orNull(member(delivered.object, "ontologyId"))).
		Set("profile", profile.object).Set("decisionIds", []any{}).Set("decisionRevisions", []any{})
	basis, err := c.Basis(ctx, project, request.object)
	if err != nil {
		return nil, err
	}
	admissionInitial(run.Set("basis", basis))
	return r.putRun(ctx, run, 0)
}

// admissionInitial sets the accounting and results a new run starts without, in the order every new run keeps
// them: activeMs, rounds, activeSince, cancelRequested, predecessorId (when not set already), changes, checks,
// attempts, model, toolVersion, usage, resultId.
func admissionInitial(run *jsjson.Object) *jsjson.Object {
	run.Set("activeMs", 0.0).Set("rounds", 0.0).Set("activeSince", nil).Set("cancelRequested", false)
	if !run.Has("predecessorId") {
		run.Set("predecessorId", nil)
	}
	return run.Set("changes", []any{}).Set("checks", []any{}).Set("attempts", []any{}).Set("model", nil).
		Set("toolVersion", nil).Set("usage", nil).Set("resultId", nil)
}

// optionalText is an optional text as a JSON value: null without one.
func optionalText(value *string) any {
	if value == nil {
		return nil
	}
	return *value
}

// admissionBudget is the run's allowance as a record keeps it: its own budget as stored, or the allowance it
// shares by its request or else by its project, kind and source version, with its profile's limits as stored
// (see budget.RunBudget).
func admissionBudget(run *runRecord) any {
	if budget, ok := run.object.Object("budget"); ok {
		return budget
	}
	profile, _ := run.object.Object("profile")
	return jsjson.Obj("id", budget.RunBudget(run.value).ID, "limits", member(profile, "limits"))
}

// admissionRequestBody is the request's text for later work with its passed ticket review's items appended: the
// requester's or the review's business meaning, never authority (see ticket.RequestWithReview).
func admissionRequestBody(body string, review *cstore.TicketReview) string {
	if review == nil {
		return body
	}
	return ticket.RequestWithReview(body, &review.Items)
}

// queueing is the actor's audited write that queues or resumes work. operation answers nil when analysis must
// first wait for its baseline's model re-evaluation: the transaction then keeps a re-evaluation it queued,
// records nothing for the actor and the caller is answered not_ready. The runs operation ends, such as waiting
// work the new work replaces, go to ended and count once each when the transaction holds; a rejected operation
// writes nothing and counts nothing.
func (r *Runs) queueing(ctx context.Context, actor *cstore.User, projectID, action, targetID string,
	operation func(ctx context.Context, ended *[]*runRecord) (*runRecord, error)) (*runRecord, error) {
	var ended []*runRecord
	var run *runRecord
	err := r.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
		ended, run = nil, nil
		if err := r.ctx.CheckControl(ctx); err != nil {
			return err
		}
		if _, err := r.ctx.User(ctx, actor.ID); err != nil {
			return err
		}
		result, err := operation(ctx, &ended)
		if err != nil {
			return err
		}
		if result != nil {
			if err := r.ctx.Store.Audit(ctx, projectID, actor.ID, action, targetID, r.ctx.Now()); err != nil {
				return err
			}
		}
		run = result
		return nil
	})
	if err != nil {
		return nil, err
	}
	r.observeEnds(ended)
	if run == nil {
		return nil, fail(domain.NotReady)
	}
	return run, nil
}

// admit admits new work inside the caller's transaction under the actor's current authority, or answers the
// active run of the same logical work. Nil when analysis must first wait for its baseline's model
// re-evaluation, which may have been queued for it. Otherwise nothing is written before every admission check
// passed, so a rejection leaves the caller's transaction unchanged. The runs it ends, preparation of an older
// source version it replaces, go to ended for the caller to count once its transaction holds.
func (r *Runs) admit(ctx context.Context, actor *cstore.User, projectID string, kind cstore.TaskKind, request *entry[cstore.WorkRequest],
	review *entry[cstore.Review], options EnqueueOptions, source *sourceport.ProbeResult, ended *[]*runRecord) (*runRecord, error) {
	c := r.ctx
	var requestID *string
	if request != nil {
		requestID = &request.value.ID
	}
	current, err := r.admissionProject(ctx, actor, projectID, kind)
	if err != nil {
		return nil, err
	}
	if err := c.Active(current); err != nil {
		return nil, err
	}
	profile, err := requireEntry[cstore.Profile](ctx, c, "profiles", current.ProfileID)
	if err != nil {
		return nil, err
	}
	if err := check(profile.value.Validated && (kind == cstore.TaskKindReview || slices.Contains(profile.value.Stages, kind)), domain.NotReady); err != nil {
		return nil, err
	}
	if _, err := admissionWorkflow(profile.object); err != nil {
		return nil, err
	}
	if review != nil && options.ReviewRevision != 0 {
		latest, err := requireEntry[cstore.Review](ctx, c, "reviews", review.value.ID)
		if err != nil {
			return nil, err
		}
		if err := check(latest.value.Revision == options.ReviewRevision, domain.Conflict); err != nil {
			return nil, err
		}
	}
	var currentRequest *entry[cstore.WorkRequest]
	var passed *cstore.TicketReview
	if request != nil {
		if currentRequest, err = requireEntry[cstore.WorkRequest](ctx, c, "requests", request.value.ID); err != nil {
			return nil, err
		}
		if _, err := c.OwnRequest(ctx, actor.ID, currentRequest.value); err != nil {
			return nil, err
		}
		if err := check(currentRequest.value.State != cstore.WorkRequestStateCancelled, domain.Cancelled); err != nil {
			return nil, err
		}
		// A replaced input revision starts no further work; only reviews of its finished work continue.
		if kind != cstore.TaskKindReview {
			successor, err := requestshandler.SuccessorRevision(ctx, c.Store, currentRequest.value)
			if err != nil {
				return nil, err
			}
			if err := check(successor == nil, domain.Conflict); err != nil {
				return nil, err
			}
			// A request held by its ticket's state, or whose recorded ticket is outside the selection, starts no
			// new work until the ticket is back.
			waits, err := ticketshandler.WaitsForTicket(ctx, c.Store, currentRequest.value)
			if err != nil {
				return nil, err
			}
			if err := check(!waits, domain.NotReady); err != nil {
				return nil, err
			}
		}
		// The passed ticket review of a ticket request's content is the business meaning its frozen input
		// carries below; its analysis, which is that review, receives it as a fixed review instead.
		if passed, err = ticketshandler.PassedTicketReview(ctx, c, currentRequest.value); err != nil {
			return nil, err
		}
		// A split request, a subtask waiting for its dependencies and the subtasks of a cancelled or replaced
		// parent start nothing, whichever entry asks.
		if err := RefuseByDecomposition(ctx, c, currentRequest.value, string(kind), false); err != nil {
			return nil, err
		}
	}
	logicalKey := projectID + ":" + string(kind)
	if currentRequest != nil {
		logicalKey = currentRequest.value.LogicalKey
	}
	projectRuns, err := r.listRuns(ctx, &projectID)
	if err != nil {
		return nil, err
	}
	var existing []*runRecord
	for _, run := range projectRuns {
		if run.value.Kind == cstore.RunKind(kind) && run.value.LogicalKey == logicalKey {
			existing = append(existing, run)
		}
	}
	slices.SortStableFunc(existing, newestFirst)
	// Project preparation without a request belongs to one source version. A run on an older version that only
	// waits for a user can never resume there, so it is superseded once this admission succeeds; one whose
	// execution or termination is unconfirmed keeps blocking.
	superseded := func(run *runRecord) bool {
		return currentRequest == nil && review == nil && run.value.Status == cstore.AwaitingUser && run.value.SourceSHA != source.BranchSHA
	}
	supersede := func() error {
		for _, run := range existing {
			if !superseded(run) {
				continue
			}
			cancelled, err := r.putRun(ctx, run.object.Clone().Set("status", string(cstore.RunStatusCancelled)).Set("stage", "superseded").
				Set("reason", supersededReason).Set("cancelRequested", true).Set("updatedAt", r.nowMS()), run.value.Revision)
			if err != nil {
				return err
			}
			*ended = append(*ended, cancelled)
		}
		return nil
	}
	for _, active := range existing {
		if !activeStatus(active.value.Status) || superseded(active) {
			continue
		}
		if err := check(sameOptional(active.value.RequestID, requestID), domain.NotReady); err != nil {
			return nil, err
		}
		if kind == cstore.TaskKindReview {
			var reviewID *string
			if review != nil {
				reviewID = &review.value.ID
			}
			if err := check(sameOptional(active.value.ReviewID, reviewID), domain.NotReady); err != nil {
				return nil, err
			}
		} else if review != nil {
			if err := check(active.value.ReviewID != nil && *active.value.ReviewID == review.value.ID && active.value.ReviewRevision != nil &&
				*active.value.ReviewRevision == review.value.Revision, domain.NotReady); err != nil {
				return nil, err
			}
		}
		evolutionID := optionalText(current.EvolutionID)
		if !(active.value.Status == cstore.AwaitingUser && active.value.Stage == "scope_review" && jsjson.Truthy(evolutionID) &&
			!sameOptional(active.value.EvolutionID, current.EvolutionID)) {
			if err := supersede(); err != nil {
				return nil, err
			}
			return active, nil
		}
		break
	}
	var previous *runRecord
	if len(existing) > 0 {
		previous = existing[0]
	}
	// A pattern review spans requests, so it runs on the allowance the administrator gave it, not a request's.
	var pattern *jsjson.Object
	isPattern := kind == cstore.TaskKindReview && review != nil && review.value.Kind == cstore.Pattern
	if isPattern {
		pattern, _ = review.object.Object("budget")
		if err := check(pattern != nil, domain.InvalidInput); err != nil {
			return nil, err
		}
	}
	var reviewOrigin *runRecord
	if kind == cstore.TaskKindReview && review != nil && pattern == nil {
		sessions := review.value.Evidence.Sessions
		if len(sessions) == 0 {
			return nil, fail(domain.NotFound)
		}
		if reviewOrigin, err = r.requireRun(ctx, sessions[len(sessions)-1].RunID); err != nil {
			return nil, err
		}
	}
	var related []*runRecord
	for _, run := range projectRuns {
		var keep bool
		switch {
		case currentRequest != nil:
			keep = run.value.RequestID != nil && run.value.LogicalKey == currentRequest.value.LogicalKey
		case pattern != nil:
			id, _ := pattern.String("id")
			keep = budget.RunBudget(run.value).ID == id
		case reviewOrigin != nil:
			keep = budget.RunBudget(run.value).ID == budget.RunBudget(reviewOrigin.value).ID
		default:
			keep = run.value.RequestID == nil && run.value.Kind == cstore.RunKind(kind) && run.value.SourceSHA == source.BranchSHA
		}
		if keep {
			related = append(related, run)
		}
	}
	for _, run := range related {
		status := run.value.Status
		if err := check(status != cstore.RunStatusQueued && status != cstore.RunStatusRunning && status != cstore.RunStatusUnknown,
			domain.NotReady); err != nil {
			return nil, err
		}
	}
	predecessors := map[string]bool{}
	for _, run := range related {
		if run.value.PredecessorID != nil {
			predecessors[*run.value.PredecessorID] = true
		}
	}
	var heads []*runRecord
	for _, run := range related {
		if !predecessors[run.value.ID] {
			heads = append(heads, run)
		}
	}
	slices.SortStableFunc(heads, newestFirst)
	var latest *runRecord
	if len(heads) > 0 {
		latest = heads[0]
	}
	// Decision work on a request with a returned decision redrafts that decision from its opinion.
	var redraft *requestshandler.Decision
	if kind == cstore.TaskKindDecision && currentRequest != nil {
		if redraft, err = requestshandler.RedraftTarget(ctx, c.Store, currentRequest.value, runValues(projectRuns)); err != nil {
			return nil, err
		}
	}
	// The allowance the new run continues: as a record keeps it, and as the rules read it.
	var allowance any
	var limits *cstore.Limits
	switch {
	case pattern != nil:
		allowance = pattern
		limits = &review.value.Budget.Limits
	case reviewOrigin != nil:
		allowance = admissionBudget(reviewOrigin)
		shared := budget.RunBudget(reviewOrigin.value).Limits
		limits = &shared
	case latest != nil:
		allowance = admissionBudget(latest)
		shared := budget.RunBudget(latest.value).Limits
		limits = &shared
	}
	if reviewOrigin != nil {
		activeMS, _, err := r.usage(ctx, reviewOrigin)
		if err != nil {
			return nil, err
		}
		if err := check(activeMS < budget.RunBudget(reviewOrigin.value).Limits.ActiveMS, domain.BudgetExhausted); err != nil {
			return nil, err
		}
		runs, err := r.allowanceRuns(ctx, reviewOrigin)
		if err != nil {
			return nil, err
		}
		if err := check(budget.TokensLeft(runs, reviewOrigin.value), domain.BudgetExhausted); err != nil {
			return nil, err
		}
	}
	if latest != nil && allowance != nil {
		activeMS, rounds, err := r.usage(ctx, latest)
		if err != nil {
			return nil, err
		}
		// limits are the allowance's: for a pattern review or a review's origin they are not latest's own, so
		// this is not budget.TokensReached. Nothing was written since the project's runs were listed above.
		tokens, known := budget.Tokens(runValues(projectRuns), latest.value)
		if activeMS >= limits.ActiveMS || ((kind == cstore.TaskKindChange || currentRequest != nil) && rounds >= limits.Rounds) ||
			!known || tokens >= budget.TokenLimit(*limits) {
			id := admissionBudgetID(allowance)
			origin, err := r.getRun(ctx, id)
			if err != nil {
				return nil, err
			}
			if origin == nil {
				origin = latest
			}
			// A redraft never starts a new allowance, whoever starts it.
			allowed := kind != cstore.TaskKindReview && profile.value.EvolutionID == nil && redraft == nil
			if allowed {
				role, err := c.Role(ctx, actor.ID, projectID)
				if err != nil {
					return nil, err
				}
				allowed = role == cstore.Admin && profile.value.ID != origin.value.Profile.ID
			}
			if err := check(allowed, domain.BudgetExhausted); err != nil {
				return nil, err
			}
			allowance = nil
		}
	}
	var baseline *entry[cstore.Baseline]
	if current.BaselineID != nil && *current.BaselineID != "" {
		if baseline, err = getEntry[cstore.Baseline](ctx, c, "baselines", *current.BaselineID); err != nil {
			return nil, err
		}
	}
	if kind != cstore.TaskKindBaseline && kind != cstore.TaskKindReview {
		if err := check(baseline != nil && baseline.value.Status == cstore.BaselineStatusAdopted && baseline.value.AdoptedSHA != nil &&
			*baseline.value.AdoptedSHA == source.BranchSHA, domain.NotReady); err != nil {
			return nil, err
		}
	}
	if kind == cstore.TaskKindOntology {
		if err := check(current.OntologyEnabled, domain.NotReady); err != nil {
			return nil, err
		}
	}
	var evolution *entry[cstore.Evolution]
	if current.EvolutionID != nil && *current.EvolutionID != "" {
		if evolution, err = getEntry[cstore.Evolution](ctx, c, "evolutions", *current.EvolutionID); err != nil {
			return nil, err
		}
	}
	sameRequest := false
	if evolution != nil && evolution.value.RequestID != nil && *evolution.value.RequestID != "" && currentRequest != nil {
		evolved, err := requireEntry[cstore.WorkRequest](ctx, c, "requests", *evolution.value.RequestID)
		if err != nil {
			return nil, err
		}
		sameRequest = evolved.value.LogicalKey == currentRequest.value.LogicalKey
	}
	adoptedOntology := func() *string {
		if !current.OntologyEnabled || baseline == nil {
			return nil
		}
		return baseline.value.OntologyID
	}
	// A ticket's content that passed its review was analysed by that review: whichever entry asks, it is analysed
	// again, with the review fixed, only once its source, baseline, business model or a decision's basis changed,
	// or within the evolution its iteration started.
	if kind == cstore.TaskKindAnalysis && currentRequest != nil && currentRequest.value.Analysis != nil && passed != nil && !sameRequest {
		changed := !sameOptional(currentRequest.value.Analysis.OntologyID, adoptedOntology())
		if !changed {
			premises, err := requestshandler.ChangedPremises(ctx, c, current,
				requestshandler.Request{Value: currentRequest.value, Object: currentRequest.object}, source.BranchSHA)
			if err != nil {
				return nil, err
			}
			changed = len(premises) > 0
		}
		if err := check(changed, domain.NotReady); err != nil {
			return nil, err
		}
	}
	if kind == cstore.TaskKindAnalysis && baseline != nil {
		waits, err := r.awaitsReevaluation(ctx, current, baseline.value, source, ended)
		if err != nil {
			return nil, err
		}
		if waits {
			return nil, nil
		}
	}
	// A ticket request's analysis is its ticket's review, whose requester cannot adopt a business model: with the
	// ontology on and no model adopted for the baseline and source, it waits instead of asking, whichever entry
	// asks, and starts once an owner adopts one or an administrator turns the ontology off.
	if kind == cstore.TaskKindAnalysis && currentRequest != nil && baseline != nil && ticketshandler.NeedsTicketReview(c, currentRequest.value) {
		ready, err := requestshandler.ModelReady(ctx, c.Store, current, baseline.value, source.BranchSHA)
		if err != nil {
			return nil, err
		}
		if err := check(ready, domain.NotReady); err != nil {
			return nil, err
		}
	}
	// A ticket request's analysis is its ticket's review, which a content gets once, whichever entry asks: a
	// content Milo lost the record of is recovered from the ticket's own section first, and a failed one waits for
	// the requester's edit without another analysis. A pass read above is that record already: settling it
	// writes nothing and answers it unchanged.
	if kind == cstore.TaskKindAnalysis && currentRequest != nil && passed == nil && ticketshandler.NeedsTicketReview(c, currentRequest.value) {
		settled, err := ticketshandler.SettleTicketReview(ctx, c, currentRequest.value)
		if err != nil {
			return nil, err
		}
		if settled != nil && settled.Status == cstore.TicketTicketReviewStatusFailed {
			return nil, nil
		}
	}
	if kind == cstore.TaskKindDecision {
		analysis := (*cstore.Analysis)(nil)
		if currentRequest != nil {
			analysis = currentRequest.value.Analysis
		}
		if err := check(analysis != nil && (analysis.Kind == cstore.Feature || analysis.Kind == cstore.ContractChange), domain.NotReady); err != nil {
			return nil, err
		}
	}
	if kind == cstore.TaskKindChange {
		if err := check(currentRequest != nil && currentRequest.value.State == cstore.Ready && currentRequest.value.Analysis != nil,
			domain.NotReady); err != nil {
			return nil, err
		}
		analysis := currentRequest.value.Analysis
		var baselineID *string
		if baseline != nil {
			baselineID = &baseline.value.ID
		}
		if err := check(analysis.SourceSHA == source.BranchSHA && baselineID != nil && analysis.BaselineID == *baselineID &&
			(analysis.OntologyID != nil) == current.OntologyEnabled, domain.Conflict); err != nil {
			return nil, err
		}
		// A passed ticket's content analysed under another adopted business model is analysed again first.
		if passed != nil && current.OntologyEnabled {
			var ontologyID *string
			if baseline != nil {
				ontologyID = baseline.value.OntologyID
			}
			if err := check(sameOptional(analysis.OntologyID, ontologyID), domain.Conflict); err != nil {
				return nil, err
			}
		}
		if err := check(len(analysis.Uncertainties) == 0, domain.NotReady); err != nil {
			return nil, err
		}
		if analysis.Kind != cstore.Bug || analysis.ContractChanges {
			if err := check(len(currentRequest.value.DecisionIDS) > 0, domain.NotReady); err != nil {
				return nil, err
			}
			for _, id := range currentRequest.value.DecisionIDS {
				decision, err := requireEntry[cstore.Decision](ctx, c, "decisions", id)
				if err != nil {
					return nil, err
				}
				approved := decision.value.Status == cstore.Approved
				if approved {
					basis, err := c.Basis(ctx, current, currentRequest.object)
					if err != nil {
						return nil, err
					}
					approved = decision.value.Basis == basis
				}
				if err := check(approved, domain.NotReady); err != nil {
					return nil, err
				}
			}
		}
	}
	decisionRevisions := []any{}
	if kind == cstore.TaskKindChange {
		var ids []string
		if currentRequest != nil {
			ids = currentRequest.value.DecisionIDS
		}
		frozen, err := r.approvals.ApprovedDecisions(ctx, projectID, ids, true)
		if err != nil {
			return nil, err
		}
		decisionRevisions = frozenRecords(frozen)
	}
	entity, err := c.Entity(projectID, "")
	if err != nil {
		return nil, err
	}
	run := entity.Object().Set("kind", string(kind))
	if current.EvolutionID != nil && *current.EvolutionID != "" {
		run.Set("evolutionId", *current.EvolutionID)
	}
	if sameRequest {
		run.Set("requiredScenarios", member(evolution.object, "scenarios"))
	}
	if review != nil {
		run.Set("reviewId", review.value.ID).Set("reviewRevision", review.value.Revision).Set("reviewGeneration", review.value.Generation)
	}
	if kind != cstore.TaskKindReview && review != nil && jsjson.Truthy(member(review.object, "assessment")) {
		run.Set("reviewGuidanceSnapshot", member(review.object, "assessment"))
	}
	if kind == cstore.TaskKindReview && review != nil {
		generation := review.value.Generation
		if review.value.Assessment != nil {
			generation++
		}
		run.Set("reviewSnapshot", member(review.object, "evidence")).Set("reviewGeneration", generation)
	}
	// The ticket review's items travel with the request text of later work: business meaning, never authority.
	if currentRequest != nil {
		body := currentRequest.value.Body
		if kind != cstore.TaskKindAnalysis {
			body = admissionRequestBody(body, passed)
		}
		run.Set("requestSnapshot", jsjson.Obj("id", currentRequest.value.ID, "title", currentRequest.value.Title, "body", body,
			"source", member(currentRequest.object, "source")))
	} else {
		run.Set("requestSnapshot", nil)
	}
	if kind == cstore.TaskKindChange || kind == cstore.TaskKindDecision {
		var analysis any
		if currentRequest != nil {
			analysis = orNull(member(currentRequest.object, "analysis"))
		}
		run.Set("analysisSnapshot", analysis)
	}
	if kind == cstore.TaskKindBaseline {
		draft, err := r.admittedDraft(ctx, projectID)
		if err != nil {
			return nil, err
		}
		run.Set("factoryDraft", draft)
	}
	sourceSHA, baselineID, ontologyID := any(source.BranchSHA), any(nil), any(nil)
	if baseline != nil {
		baselineID = baseline.value.ID
	}
	if reviewOrigin != nil {
		sourceSHA = reviewOrigin.value.SourceSHA
		baselineID = orNull(member(reviewOrigin.object, "baselineId"))
	}
	if current.OntologyEnabled {
		if reviewOrigin != nil {
			ontologyID = orNull(member(reviewOrigin.object, "ontologyId"))
		} else if baseline != nil {
			ontologyID = optionalText(baseline.value.OntologyID)
		}
	}
	var runProfile any = profile.object
	// A pattern review is the factory loop's: it works under the active factory loop definition.
	if pattern != nil {
		if runProfile, err = r.admissionLoopProfile(ctx, current, profile.object); err != nil {
			return nil, err
		}
	}
	decisionIDs := []any{}
	var requestObject *jsjson.Object
	if currentRequest != nil {
		decisionIDs = stringList(currentRequest.value.DecisionIDS)
		requestObject = currentRequest.object
	}
	run.Set("requestId", optionalText(requestID)).Set("logicalKey", logicalKey).Set("actorId", actor.ID).
		Set("originalActorId", actor.ID).Set("resumedBy", []any{}).Set("status", string(cstore.RunStatusQueued)).Set("stage", "queued").
		Set("reason", nil).Set("sourceSha", sourceSHA).Set("baselineId", baselineID).Set("ontologyId", ontologyID).
		Set("profile", runProfile).Set("decisionIds", decisionIDs).Set("decisionRevisions", decisionRevisions)
	if redraft != nil {
		run.Set("redraft", jsjson.Obj("decisionId", redraft.Value.ID, "revision", redraft.Value.Revision))
	}
	basis, err := c.Basis(ctx, current, requestObject)
	if err != nil {
		return nil, err
	}
	run.Set("basis", basis)
	var predecessor any
	switch {
	case latest != nil:
		predecessor = latest.value.ID
	case previous != nil:
		predecessor = previous.value.ID
	}
	run.Set("activeMs", 0.0).Set("rounds", 0.0).Set("activeSince", nil).Set("cancelRequested", false).Set("predecessorId", predecessor)
	admissionInitial(run)
	if kind == cstore.TaskKindReview && review != nil {
		latestReview, err := requireEntry[cstore.Review](ctx, c, "reviews", review.value.ID)
		if err != nil {
			return nil, err
		}
		if err := check(latestReview.value.Revision == options.ReviewRevision, domain.Conflict); err != nil {
			return nil, err
		}
		if err := reviewhandler.AssertReviewAdmission(ctx, c, actor.ID, latestReview.value); err != nil {
			return nil, err
		}
		generation, _ := run.Get("reviewGeneration")
		updated := latestReview.object.Clone().Set("generation", generation).Set("status", "queued").Set("runId", entity.ID).
			Set("requestedFromRevision", options.ReviewRevision).Set("previousRevision", latestReview.value.Revision).
			Set("assessment", nil).Set("reason", nil).Set("updatedAt", r.nowMS())
		if _, err := c.Store.Put(ctx, "reviews", jsjson.MustStringify(updated), int64(latestReview.value.Revision)); err != nil {
			return nil, err
		}
	}
	if err := supersede(); err != nil {
		return nil, err
	}
	run.Set("iterationId", reviewhandler.IterationID(run))
	if allowance == nil {
		allowance = jsjson.Obj("id", entity.ID, "limits", member(profile.object, "limits"))
	}
	run.Set("budget", allowance).Set("decisionRevisions", decisionRevisions)
	return r.putRun(ctx, run, 0)
}

// newestFirst orders runs by creation, the newest first.
func newestFirst(a, b *runRecord) int {
	switch {
	case a.value.CreatedAt > b.value.CreatedAt:
		return -1
	case a.value.CreatedAt < b.value.CreatedAt:
		return 1
	}
	return 0
}

// admissionBudgetID is the id of an allowance as a record keeps it.
func admissionBudgetID(budget any) string {
	return textOf(field(budget, "id"))
}

// frozenRecords are frozen decision revisions as a run keeps them: id, revision, digest.
func frozenRecords(frozen []cstore.FrozenDecision) []any {
	out := make([]any, len(frozen))
	for i, decision := range frozen {
		out[i] = jsjson.Obj("id", decision.ID, "revision", decision.Revision, "digest", decision.Digest)
	}
	return out
}

// admissionWorkflow is the workflow a profile as stored permits (see domain.ValidateWorkflow): its explicit
// workflow, or its stages' built-in contracts without one. A profile whose structure the contract refuses
// fails with domain.ErrMalformedProfile, which is no public failure.
func admissionWorkflow(profile *jsjson.Object) (*rt.Workflow, error) {
	var fields struct {
		Stages []domain.Stage            `json:"stages"`
		Checks []domain.DevelopmentCheck `json:"checks"`
		Limits rt.Limits                 `json:"limits"`
	}
	if err := json.Unmarshal(jsjson.MustStringify(profile), &fields); err != nil {
		return nil, errors.Join(domain.ErrMalformedProfile, err)
	}
	input := domain.WorkflowProfile{Stages: fields.Stages, Checks: fields.Checks, Limits: fields.Limits}
	if workflow, ok := profile.Get("workflow"); ok {
		if _, undefined := workflow.(jsjson.Undefined); !undefined {
			input.Workflow = jsjson.MustStringify(workflow)
		}
	}
	workflow, err := domain.ValidateWorkflow(input)
	if err != nil {
		return nil, err
	}
	return &workflow, nil
}

// admissionLoopProfile is the profile a run of the factory loop works under, as a record keeps it (see
// factoryloopdomain.FactoryLoopProfile): the product's active profile as stored, with the active factory loop
// definition's allowance, added checks (those whose names the product's checks lack, required wherever the
// product workflow's change work requires its own), turn and retry limits, workspace hooks over the product's,
// language tools (the product's when the loop names none) and work template. Without an active definition the
// default settings apply.
func (r *Runs) admissionLoopProfile(ctx context.Context, project *cstore.Project, product *jsjson.Object) (*jsjson.Object, error) {
	var settings *jsjson.Object
	if id, ok := project.FactoryLoopDefinitionID.Get(); ok && id != "" {
		raw, err := r.ctx.Store.Require(ctx, "factoryLoopDefinitions", id)
		if err != nil {
			return nil, err
		}
		if settings, err = record(raw); err != nil {
			return nil, err
		}
	} else {
		settings, _ = jsonValue(factoryloopdomain.FactoryLoopSettingsOf(nil)).(*jsjson.Object)
	}
	names := map[string]bool{}
	for _, check := range items(member(product, "checks")) {
		names[textOf(field(check, "name"))] = true
	}
	var added []any
	for _, check := range items(member(settings, "checks")) {
		if !names[textOf(field(check, "name"))] {
			added = append(added, check)
		}
	}
	profile := product.Clone()
	// The added checks are required wherever the product workflow's change work requires its own.
	if workflow, ok := member(product, "workflow").(*jsjson.Object); ok && jsjson.Truthy(workflow) {
		steps := mapped(items(member(workflow, "steps")), func(value any) any {
			step, ok := value.(*jsjson.Object)
			if !ok || textOf(member(step, "stage")) != string(cstore.TaskKindChange) ||
				!slices.Contains(items(member(step, "outputs")), any("change_candidate")) {
				return value
			}
			required := append(slices.Clone(items(member(step, "requiredChecks"))), added...)
			return step.Clone().Set("requiredChecks", required)
		})
		profile.Set("workflow", workflow.Clone().Set("steps", steps))
	}
	instructions := member(settings, "instructions")
	if !jsjson.Truthy(instructions) {
		instructions = factoryloopdomain.DefaultFactoryLoopInstructions
	}
	checks := append(slices.Clone(items(member(product, "checks"))), added...)
	if checks == nil {
		checks = []any{}
	}
	profile.Set("limits", member(settings, "limits")).Set("checks", checks).Set("harnessInstructions", instructions).
		Set("instructionsTemplate", true)
	// The improvement build runs the product's registered checks, so it is prepared as the product's work is:
	// each workspace hook and the language tools the factory loop definition leaves out are the product's.
	factory := jsjson.NewObject()
	if own, ok := member(product, "factory").(*jsjson.Object); ok && own != nil {
		factory = own.Clone()
	}
	factory.Set("agent", member(settings, "agent"))
	productHooks := field(product, "factory", "hooks")
	loopHooks := member(settings, "hooks")
	var hooks any = jsjson.Undefined{}
	if jsjson.Truthy(loopHooks) || jsjson.Truthy(productHooks) {
		merged := jsjson.NewObject()
		for _, part := range []any{productHooks, loopHooks} {
			if object, ok := part.(*jsjson.Object); ok && object != nil {
				spread(merged, object)
			}
		}
		hooks = merged
	}
	tools := member(settings, "tools")
	if nullish(tools) {
		tools = field(product, "factory", "tools")
	}
	factory.Set("hooks", hooks).Set("tools", tools)
	return profile.Set("factory", factory), nil
}

// checkAdmission checks a run's current authority, project state, budget and fixed basis, before queued work
// starts, before every round, when the runner parks the run for a worker and again before the model starts. A
// replaced input revision is refused with conflict at each of these points: only the model call already in
// progress keeps its input. given marks the two checks made around such a call, the periodic check of running
// work and the check before its result is accepted. Code work needs its request to be ready; a request returned
// to analysis or decision confirmation admits no further rounds, and neither does a CI repair or
// conflict-resolution round of a pull request its request no longer stands behind. The decomposition rules hold
// at each point too (see requestshandler.DecompositionRefusal): a split request does no work of its own, an
// unstarted subtask of a cancelled parent is not claimed, and a subtask's code work waits for the subtasks it
// depends on.
func (r *Runs) checkAdmission(ctx context.Context, run *runRecord, given bool) error {
	c := r.ctx
	// An evaluation finishes the build already admitted, on its admitted input, at every step that admits it.
	inProgress := given || (run.value.Kind == cstore.RunKindChange && run.value.Phase != nil && *run.value.Phase == cstore.RunPhaseEvaluating)
	profile, _ := run.object.Object("profile")
	if _, err := admissionWorkflow(profile); err != nil {
		return err
	}
	actor, err := c.User(ctx, run.value.ActorID)
	if err != nil {
		return err
	}
	if run.value.RequestID != nil && *run.value.RequestID != "" {
		request, err := requireEntry[cstore.WorkRequest](ctx, c, "requests", *run.value.RequestID)
		if err != nil {
			return err
		}
		if err := check(request.value.State != cstore.WorkRequestStateCancelled, domain.Cancelled); err != nil {
			return err
		}
		if !inProgress && run.value.Kind != cstore.RunKindReview {
			successor, err := requestshandler.SuccessorRevision(ctx, c.Store, request.value)
			if err != nil {
				return err
			}
			if err := check(successor == nil, domain.Conflict); err != nil {
				return err
			}
		}
		if run.value.Kind == cstore.RunKindChange {
			if err := check(request.value.State == cstore.Ready, domain.NotReady); err != nil {
				return err
			}
		}
		if err := RefuseByDecomposition(ctx, c, request.value, string(run.value.Kind), inProgress); err != nil {
			return err
		}
		// A CI repair or conflict-resolution round commits to the pull request only while its request stands
		// behind the change. A hold is not refused here: held work is not claimed, and running work it stopped
		// ends held.
		if ModifyingPullTask(run.value.Kind) && run.value.PullTask != nil {
			pull, err := requireEntry[cstore.PullsClass](ctx, c, "pulls", run.value.PullTask.PullID)
			if err != nil {
				return err
			}
			delivered, err := r.requireRun(ctx, pull.value.RunID)
			if err != nil {
				return err
			}
			stops, err := deliveryhandler.PullWorkStops(ctx, c.Store, ticketshandler.Waits{Ctx: c}, delivered.value, false)
			if err != nil {
				return err
			}
			for _, stop := range stops {
				if err := check(stop == deliveryhandler.StopHeld, domain.NotReady); err != nil {
					return err
				}
			}
		}
	}
	project, err := r.runAuthority(ctx, actor, run)
	if err != nil {
		return err
	}
	if err := c.Active(project); err != nil {
		return err
	}
	// Turning the ontology off also stops generation queued, waiting or resumed before the change.
	if run.value.Kind == cstore.RunKindOntology {
		if err := check(project.OntologyEnabled, domain.NotReady); err != nil {
			return err
		}
	}
	if run.value.Kind == cstore.RunKindReview {
		if err := check(run.value.ReviewID != nil && *run.value.ReviewID != "" && run.value.ReviewSnapshot != nil, domain.NotReady); err != nil {
			return err
		}
		review, err := requireEntry[cstore.Review](ctx, c, "reviews", *run.value.ReviewID)
		if err != nil {
			return err
		}
		if err := check(review.value.RunID != nil && *review.value.RunID == run.value.ID && run.value.ReviewGeneration != nil &&
			review.value.Generation == *run.value.ReviewGeneration, domain.Conflict); err != nil {
			return err
		}
		if err := reviewhandler.AssertReviewAdmission(ctx, c, actor.ID, review.value); err != nil {
			return err
		}
	}
	if err := check(!run.value.CancelRequested, domain.Cancelled); err != nil {
		return err
	}
	// The allowance's active time and tokens are judged from one list of the project's runs.
	runs, err := r.allowanceRuns(ctx, run)
	if err != nil {
		return err
	}
	activeMS, _, err := budget.Usage(runs, run.value, r.nowMS())
	if err != nil {
		return err
	}
	if err := check(activeMS < budget.RunBudget(run.value).Limits.ActiveMS, domain.BudgetExhausted); err != nil {
		return err
	}
	// New model work needs tokens left; the call in progress and its result are not cut short by them.
	if !given {
		if err := check(budget.TokensLeft(runs, run.value), domain.BudgetExhausted); err != nil {
			return err
		}
	}
	basis, err := c.RunBasis(ctx, project, run.value)
	if err != nil {
		return err
	}
	if err := check(run.value.Basis == basis, domain.Conflict); err != nil {
		return err
	}
	// A pull request review judges a stale baseline itself, as unmapped business meaning.
	if run.value.Kind != cstore.RunKindBaseline && run.value.Kind != cstore.RunKindReview && !reviewtier.IsPullTask(run.value.Kind) {
		if err := check(project.BaselineID != nil && *project.BaselineID != "", domain.NotReady); err != nil {
			return err
		}
		baseline, err := requireEntry[cstore.Baseline](ctx, c, "baselines", *project.BaselineID)
		if err != nil {
			return err
		}
		if err := check(baseline.value.Status == cstore.BaselineStatusAdopted, domain.NotReady); err != nil {
			return err
		}
	}
	// A benchmark replay reuses its case's decisions as fixed history and an improvement request needs none:
	// neither implements a current ticket request.
	if run.value.Kind == cstore.RunKindChange && run.value.Benchmark == nil && run.value.Improvement == nil {
		return r.approvals.AssertFrozenDecisions(ctx, run.value)
	}
	return nil
}

// runAuthority is the actor's current authority over a run's lifecycle: queueing, starting, every round,
// resuming and cancelling. Business-model generation belongs to an administrator or a designated domain
// expert, who must also own the request when the generation is tied to one; other request work belongs to the
// request's owner and other project preparation to an administrator. The answer is the run's project.
func (r *Runs) runAuthority(ctx context.Context, actor *cstore.User, run *runRecord) (*cstore.Project, error) {
	c := r.ctx
	var request *entry[cstore.WorkRequest]
	if run.value.RequestID != nil && *run.value.RequestID != "" {
		var err error
		if request, err = requireEntry[cstore.WorkRequest](ctx, c, "requests", *run.value.RequestID); err != nil {
			return nil, err
		}
	}
	if run.value.Kind == cstore.RunKindOntology {
		project, err := c.BusinessModelOwner(ctx, actor.ID, run.value.ProjectID)
		if err != nil {
			return nil, err
		}
		if request != nil {
			if _, err := c.OwnRequest(ctx, actor.ID, request.value); err != nil {
				return nil, err
			}
		}
		return project, nil
	}
	if request != nil {
		return c.OwnRequest(ctx, actor.ID, request.value)
	}
	return c.Project(ctx, actor.ID, run.value.ProjectID, cstore.Admin)
}

// awaitsReevaluation reports whether analysis on baseline must wait for the model re-evaluation the baseline
// needs. A queued or executing re-evaluation holds it. A needed one that nobody queued yet is queued now, inside
// the caller's transaction and under a current administrator's authority, and holds it too. Analysis proceeds,
// showing the missing model as needing confirmation, once the latest re-evaluation finished or when no
// administrator, profile stage or allowance can queue one. The runs its admission ends go to the caller's ended.
func (r *Runs) awaitsReevaluation(ctx context.Context, project *cstore.Project, baseline *cstore.Baseline, source *sourceport.ProbeResult,
	ended *[]*runRecord) (bool, error) {
	hold, err := requestshandler.AnalysisHold(ctx, r.ctx.Store, project, baseline, source.BranchSHA)
	if err != nil {
		return false, err
	}
	if hold != requestshandler.HoldNeeded {
		return hold == requestshandler.HoldPending, nil
	}
	admin, err := r.ctx.Administrator(ctx, project.ID)
	if err != nil {
		return false, err
	}
	if admin == nil {
		return false, nil
	}
	err = r.ctx.Write(ctx, admin.ID, project.ID, "run.queued", project.ID, func(ctx context.Context) error {
		_, err := r.admit(ctx, admin, project.ID, cstore.TaskKindOntology, nil, nil, EnqueueOptions{}, source, ended)
		return err
	})
	return err == nil, nil
}

// reevaluationPending reports whether a queued analysis waits for the re-evaluation of its baseline's model for
// its source.
func (r *Runs) reevaluationPending(ctx context.Context, run *runRecord) (bool, error) {
	project, err := requireEntry[cstore.Project](ctx, r.ctx, "projects", run.value.ProjectID)
	if err != nil {
		return false, err
	}
	if project.value.BaselineID == nil || *project.value.BaselineID == "" {
		return false, nil
	}
	baseline, err := getEntry[cstore.Baseline](ctx, r.ctx, "baselines", *project.value.BaselineID)
	if err != nil || baseline == nil {
		return false, err
	}
	hold, err := requestshandler.AnalysisHold(ctx, r.ctx.Store, project.value, baseline.value, run.value.SourceSHA)
	return hold == requestshandler.HoldPending, err
}

// admittedDecisions are the request's own decisions fixed when code work was admitted, as long as each is still
// approved in the fixed revision and has a scope. Decisions approved later or withdrawn since then do not count;
// prerequisites of other requests never widen the request's approved scope.
func (r *Runs) admittedDecisions(ctx context.Context, run *runRecord) ([]*cstore.Decision, error) {
	var admitted []*cstore.Decision
	for _, frozen := range run.value.DecisionRevisions {
		if !slices.Contains(run.value.DecisionIDS, frozen.ID) {
			continue
		}
		decision, err := requireEntry[cstore.Decision](ctx, r.ctx, "decisions", frozen.ID)
		if err != nil {
			return nil, err
		}
		if decision.value.Status == cstore.Approved && decision.value.Revision == frozen.Revision && decision.value.Scope != nil {
			admitted = append(admitted, decision.value)
		}
	}
	return admitted, nil
}

// assertWorkReady runs the readiness checks workflow work passes before its first round, on the complete
// snapshot of its admitted source: the workflow fits that source, and code work and decisions still match their
// request's analysis, required scenarios, assigned business boundaries, approved scope and, for a bug, its
// discrepancy.
func (r *Runs) assertWorkReady(ctx context.Context, run *runRecord, project *cstore.Project, snapshot *rt.RuntimeSnapshot) error {
	c := r.ctx
	if err := check(snapshot.Complete, domain.NotReady); err != nil {
		return err
	}
	profile, _ := run.object.Object("profile")
	currentProject := func() (*cstore.Project, error) {
		actor, err := c.User(ctx, run.value.ActorID)
		if err != nil {
			return nil, err
		}
		return c.Project(ctx, actor.ID, project.ID, cstore.Viewer)
	}
	if run.value.Kind != cstore.RunKindReview {
		current, err := currentProject()
		if err != nil {
			return err
		}
		workflow, err := admissionWorkflow(profile)
		if err != nil {
			return err
		}
		if err := profilehandler.AssertWorkflowCompatible(ctx, c, r.approvals, current, workflow, snapshot); err != nil {
			return err
		}
	}
	kind := run.value.Kind
	// A benchmark replay and an improvement request work from their fixed analysis and implement no current request.
	if kind == cstore.RunKindChange && (run.value.Benchmark != nil || run.value.Improvement != nil) {
		fixed, ok := run.value.AnalysisSnapshot.Get()
		return check(ok && fixed.WorkScope != nil, domain.NotReady)
	}
	if kind != cstore.RunKindDecision && kind != cstore.RunKindChange {
		return nil
	}
	if run.value.RequestID == nil {
		return fail(domain.NotFound)
	}
	request, err := requireEntry[cstore.WorkRequest](ctx, c, "requests", *run.value.RequestID)
	if err != nil {
		return err
	}
	analysis := request.value.Analysis
	current, err := currentProject()
	if err != nil {
		return err
	}
	var ontology *cstore.Ontology
	if run.value.OntologyID != nil && *run.value.OntologyID != "" {
		stored, err := getEntry[cstore.Ontology](ctx, c, "ontologies", *run.value.OntologyID)
		if err != nil {
			return err
		}
		if stored != nil {
			ontology = stored.value
		}
	}
	if err := check(analysis != nil && analysis.SourceSHA == run.value.SourceSHA && run.value.BaselineID != nil &&
		analysis.BaselineID == *run.value.BaselineID, domain.Conflict); err != nil {
		return err
	}
	var scenarios []cstore.BusinessScenario
	if analysis.WorkScope != nil {
		scenarios = analysis.WorkScope.Scenarios
	}
	if err := check(improvement.ScenariosPreserved(run.value.RequiredScenarios, scenarios), domain.NotReady); err != nil {
		return err
	}
	// Each business boundary of the fixed scope needs a workflow step reviewed for it.
	workflow, err := admissionWorkflow(profile)
	if err != nil {
		return err
	}
	scope := analysis.WorkScope
	if fixed, ok := run.value.AnalysisSnapshot.Get(); ok && fixed.WorkScope != nil {
		scope = fixed.WorkScope
	}
	if err := check(len(profilehandler.UnassignedBoundaries(workflow, domain.Stage(kind), scope)) == 0, domain.NotReady); err != nil {
		return err
	}
	// Code work for a boundary, rule or handoff only the request states needs a decision of this request that was
	// approved when the work was admitted and is still approved in that same revision.
	var approved *workscope.ApprovedScope
	if kind == cstore.RunKindChange {
		decisions, err := r.admittedDecisions(ctx, run)
		if err != nil {
			return err
		}
		approved = &workscope.ApprovedScope{ContextIDs: map[string]bool{}, RuleIDs: map[string]bool{}, HandoffIDs: map[string]bool{}}
		for _, decision := range decisions {
			for _, id := range decision.Scope.ContextIDS {
				approved.ContextIDs[id] = true
			}
			for _, id := range decision.Scope.RuleIDS {
				approved.RuleIDs[id] = true
			}
			for _, id := range decision.Scope.HandoffIDS {
				approved.HandoffIDs[id] = true
			}
		}
	}
	statement := requestsdomain.RequestStatement(request.value.Title, request.value.Body)
	problems := workscope.Problems(analysis.WorkScope, workscope.Context{Snapshot: *snapshot, BaselineID: *run.value.BaselineID,
		OntologyEnabled: current.OntologyEnabled, Ontology: ontology, AffectedPaths: analysis.AffectedPaths,
		Importance: analysis.Importance, Checks: run.value.Profile.Checks, Statement: &statement, ApprovedScope: approved})
	if err := check(len(problems) == 0, domain.NotReady); err != nil {
		return err
	}
	if analysis.Kind == cstore.Bug {
		return check(len(workscope.BugDiscrepancyProblems(*analysis, *snapshot)) == 0, domain.NotReady)
	}
	return nil
}

// admittedDraft is the draft revision a baseline admitted now verifies when its commit has no definition, as the
// run keeps it (revision, digest); nil without one.
func (r *Runs) admittedDraft(ctx context.Context, projectID string) (any, error) {
	draft, err := getEntry[cstore.FactoryDraft](ctx, r.ctx, "factoryDrafts", profilehandler.FactoryDraftID(projectID))
	if err != nil || draft == nil {
		return nil, err
	}
	return jsjson.Obj("revision", draft.value.Revision, "digest", draft.value.Digest), nil
}

// previousBaseline is the earlier baseline candidate a baseline run starts from, as the runner receives it:
// the predecessor's (or the run's own) result when it was made for the same source commit, with its coverage,
// conflicts, summary and changes, without its artifacts and the definition candidate; otherwise nil.
func (r *Runs) previousBaseline(ctx context.Context, run *runRecord) (any, error) {
	var previous *runRecord
	if run.value.PredecessorID != nil && *run.value.PredecessorID != "" {
		var err error
		if previous, err = r.getRun(ctx, *run.value.PredecessorID); err != nil {
			return nil, err
		}
	}
	resultID := run.value.ResultID
	if previous != nil && previous.value.ResultID != nil {
		resultID = previous.value.ResultID
	}
	if resultID == nil || *resultID == "" {
		return nil, nil
	}
	candidate, err := getEntry[cstore.Baseline](ctx, r.ctx, "baselines", *resultID)
	if err != nil || candidate == nil || candidate.value.SourceSHA != run.value.SourceSHA {
		return nil, err
	}
	// The definition candidate comes from the verification alone; the import never writes it.
	changes := []any{}
	for _, change := range items(member(candidate.object, "changes")) {
		if textOf(field(change, "path")) == domain.FactoryPath {
			continue
		}
		if object, ok := change.(*jsjson.Object); ok {
			object = object.Clone()
			object.Delete("artifact")
			change = object
		}
		changes = append(changes, change)
	}
	return jsjson.Obj("coverage", member(candidate.object, "coverage"), "conflicts", member(candidate.object, "conflicts"),
		"summary", member(candidate.object, "summary"), "changes", changes), nil
}
