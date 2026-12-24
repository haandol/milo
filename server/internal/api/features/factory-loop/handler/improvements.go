package factoryloophandler

import (
	"context"
	"encoding/json"
	"slices"
	"strings"

	factoryloopdomain "github.com/haandol/milo/server/internal/api/features/factory-loop/domain"
	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// Improvements are the Factory Milo loop's improvement requests (the batch of a pattern review): a finished
// pattern review's execution-method proposals, one point per recurring cause, become one change run that works
// all points in one workspace on the product loop's kernel — plan, build, and an evaluation that is the
// benchmark comparison of the definition it built — and is presented as one commit of one pull request once that
// evaluation decided. An improvement changes only the factory definition's template, checks and hooks, the
// harness instructions and the mechanical checks a registered check runs. A request nothing can present or
// decide any more ends with its reason.
type Improvements struct {
	ctx        *platform.Context
	evolutions *Evolutions
	benchmarks *Benchmarks
	delivery   ImprovementDelivery
	runs       Runs
}

// NewImprovements returns the improvement requests of the context.
func NewImprovements(c *platform.Context, evolutions *Evolutions, benchmarks *Benchmarks, delivery ImprovementDelivery, runs Runs) *Improvements {
	return &Improvements{ctx: c, evolutions: evolutions, benchmarks: benchmarks, delivery: delivery, runs: runs}
}

// Messages people read about a batch's end and its bundle.
const (
	replacedByDefinition = "다른 정의로 다시 비교해 이 묶음을 대신합니다."
	comparisonPending    = "정의 비교가 끝나지 않았습니다."
	rebuiltDefinition    = "다시 빌드한 정의로 비교합니다."
	allowanceSpent       = "개선 요청의 활성 시간 한도를 다 써서 비교하지 못했습니다."
	comparisonUnfinished = "정의 비교를 마치지 못했습니다."
	regressionsFailure   = "회귀 사례가 있습니다: "
	weakeningFailure     = "약화 변경이 있습니다: "
	unconfirmedDraft     = "약화 여부를 사람이 확인해야 하는 변경이 있습니다: "
	evaluationNotPassed  = "평가가 통과하지 않았고 남은 한도가 없습니다."
	evaluationUnfinished = "평가를 마치지 못했습니다."
	closedUnmerged       = "개선 묶음 PR이 병합되지 않고 닫혔습니다."
	basisMoved           = "기준선이 바뀌어 이 개선 묶음을 게시할 수 없습니다. 묶은 지적은 다음 패턴 리뷰에서 다시 셉니다."
)

// field is one member link writes on a batch's improvement; Undefined removes it.
type field struct {
	key   string
	value any
}

// Link records fields of a batch's improvement on its latest revision.
func (m *Improvements) link(ctx context.Context, runID string, fields ...field) error {
	c := m.ctx
	return c.Store.Atomic(ctx, func(ctx context.Context) error {
		latest, err := requiredRaw[cstore.RunsClass](ctx, c.Store, "runs", runID)
		if err != nil {
			return err
		}
		improvement := memberObject(latest.Object, "improvement")
		if improvement == nil {
			improvement = jsjson.NewObject()
		} else {
			improvement = improvement.Clone()
		}
		for _, item := range fields {
			improvement.Set(item.key, item.value)
		}
		_, err = c.Store.Put(ctx, "runs", jsjson.MustStringify(latest.Object.Clone().Set("improvement", improvement)), int64(latest.Value.Revision))
		return err
	})
}

// EndBundle ends a bundle still waiting for activation with Milo's reason, so its batch is no longer open.
func (m *Improvements) EndBundle(ctx context.Context, projectID, evolutionID, reason string) error {
	c := m.ctx
	return c.Store.Atomic(ctx, func(ctx context.Context) error {
		bundle, err := storedRaw[cstore.Evolution](ctx, c.Store, "evolutions", evolutionID)
		if err != nil || bundle.Value == nil || bundle.Value.Status != cstore.EvolutionStatusProposed {
			return err
		}
		object := bundle.Object.Clone().Set("status", "rejected").
			Set("rejection", jsjson.Obj("actorId", nil, "reason", reason, "at", c.Now())).Set("updatedAt", c.Now())
		if _, err := c.Store.Put(ctx, "evolutions", jsjson.MustStringify(object), int64(bundle.Value.Revision)); err != nil {
			return err
		}
		return c.Store.Audit(ctx, projectID, "system", "evolution.closed", bundle.Value.ID, c.Now())
	})
}

// WaitingBundle is the bundle of an improvement request whose evaluation decided and that still waits for a
// decision, the only kind compared again; a zero entry when the request still works, ended, or has no such
// bundle.
func (m *Improvements) WaitingBundle(ctx context.Context, run *cstore.RunsClass) (entry[cstore.Evolution], error) {
	if (run.Status != cstore.RunStatusCompleted && run.Status != cstore.RunStatusFailed) || run.Improvement == nil || run.Improvement.Ended != nil {
		return entry[cstore.Evolution]{}, nil
	}
	id := textOf(run.Improvement.EvolutionID)
	if id == "" {
		return entry[cstore.Evolution]{}, nil
	}
	bundle, err := requiredRaw[cstore.Evolution](ctx, m.ctx.Store, "evolutions", id)
	if err != nil || bundle.Value.Status != cstore.EvolutionStatusProposed {
		return entry[cstore.Evolution]{}, err
	}
	return bundle, nil
}

// ImprovementActions are what an actor may do with a batch now, as the server decides each request.
type ImprovementActions struct {
	End       bool
	Recompare bool
	LeaveOut  []string
}

// Object is the actions as the API answers them: end, recompare, leaveOut.
func (a ImprovementActions) Object() *jsjson.Object {
	return jsjson.Obj("end", a.End, "recompare", a.Recompare, "leaveOut", stringList(a.LeaveOut))
}

// Actions are what the actor may do with the batch now, for the console to offer exactly those controls: End
// when End would accept it, Recompare when a merged batch's default branch holds a MILO.md other than the
// compared one, so Recompare without points would start a comparison, and LeaveOut the points a redo of its
// open pull request may leave out (empty when no redo is possible). A member who is not an administrator may do
// none of it. It changes nothing but what a provider read records, and a provider read that fails answers that
// no comparison would start.
func (m *Improvements) Actions(ctx context.Context, actor *cstore.User, projectID, runID string) (ImprovementActions, error) {
	c := m.ctx
	none := ImprovementActions{LeaveOut: []string{}}
	project, err := c.Project(ctx, actor.ID, projectID, cstore.Viewer)
	if err != nil {
		return none, err
	}
	owned, err := requireOwned[cstore.RunsClass](ctx, c.Store, "runs", runID, projectID)
	if err != nil {
		return none, err
	}
	run := owned.Value
	if err := invariant(factoryloopdomain.IsImprovementRun(run), domain.NotFound); err != nil {
		return none, err
	}
	role, err := c.Role(ctx, actor.ID, projectID)
	if err != nil {
		return none, err
	}
	if role != cstore.Admin {
		return none, nil
	}
	end := false
	if run.Improvement.Ended == nil {
		_, endErr := m.Endable(ctx, run)
		end = endErr == nil
	}
	var bundle entry[cstore.Evolution]
	if c.Active(project) == nil {
		if bundle, err = m.WaitingBundle(ctx, run); err != nil {
			return none, err
		}
	}
	pull, err := m.pullOf(ctx, run)
	if err != nil {
		return none, err
	}
	if bundle.Value == nil || pull == nil {
		return ImprovementActions{End: end, LeaveOut: []string{}}, nil
	}
	committed := factoryloopdomain.LeavableOut(run)
	switch pull.Remote.State {
	case cstore.Open:
		if len(committed) <= 1 {
			committed = []string{}
		}
		return ImprovementActions{End: end, LeaveOut: committed}, nil
	case cstore.RemotePullStateMerged:
	default:
		return ImprovementActions{End: end, LeaveOut: []string{}}, nil
	}
	recompare := false
	if held, err := m.HeldDefinition(ctx, actor, run, pull); err == nil {
		// Only a definition a comparison can be made from is offered.
		if _, err := m.DefinitionCandidate(ctx, held); err == nil {
			recompare, _ = m.NewDefinition(ctx, run, held.File)
		}
	}
	return ImprovementActions{End: end, Recompare: recompare, LeaveOut: []string{}}, nil
}

// pullOf is the pull request Milo recorded for the run, nil without one.
func (m *Improvements) pullOf(ctx context.Context, run *cstore.RunsClass) (*cstore.PullsClass, error) {
	pulls, err := looseListed[cstore.PullsClass](ctx, m.ctx.Store, "pulls", &run.ProjectID)
	if err != nil {
		return nil, err
	}
	for _, pull := range pulls {
		if pull.RunID == run.ID {
			return pull, nil
		}
	}
	return nil, nil
}

// pointObjects are a pattern review's improvement points as a batch records them: id, cause, requestIds, the
// proposal's before, after, reason, registeredCheck and noCheckReason, as the review states them, the
// enforcement the proposal plans, and checkRequired for a point whose cause needs a check.
func pointObjects(review entry[cstore.Review]) []any {
	points := factoryloopdomain.ImprovementPoints(review.Value)
	proposals := objects(member(memberObject(review.Object, "assessment"), "proposals"))
	out := make([]any, len(points))
	for i, point := range points {
		var proposal *jsjson.Object
		for _, item := range proposals {
			if member(item, "id") == point.ID {
				proposal = item
				break
			}
		}
		out[i] = jsjson.Obj("id", point.ID, "cause", string(point.Cause), "requestIds", stringList(point.RequestIDS),
			"proposal", jsjson.Obj("before", member(proposal, "before"), "after", member(proposal, "after"),
				"reason", member(proposal, "reason"), "registeredCheck", member(proposal, "registeredCheck"),
				"noCheckReason", member(proposal, "noCheckReason")),
			"enforcement", string(factoryloopdomain.EnforcementOf(point)))
		if factoryloopdomain.NeedsCheck(point) {
			out[i].(*jsjson.Object).Set("checkRequired", true)
		}
	}
	return out
}

// StartPending continues the project's batches on each control pass: an unfinished publication continues, a
// batch whose publication its moved basis no longer admits ends with that reason, a batch whose pull request
// closed unmerged ends, and a published batch is compared; an ended batch is left as it is. Then, unless a
// batch is in progress, it opens the improvement run of a finished pattern review that proposes
// execution-method changes, once per review, under the review's allowance and an administrator's authority, with
// the kept evaluation cases of its comparison fixed, and answers it; nil when it opened none.
func (m *Improvements) StartPending(ctx context.Context, projectID string) (json.RawMessage, error) {
	c := m.ctx
	admin, err := c.Administrator(ctx, projectID)
	if err != nil || admin == nil {
		return nil, err
	}
	runs, err := listed[cstore.RunsClass](ctx, c.Store, "runs", &projectID)
	if err != nil {
		return nil, err
	}
	improvements := improvementBatches(runs)
	pulls, err := looseListed[cstore.PullsClass](ctx, c.Store, "pulls", &projectID)
	if err != nil {
		return nil, err
	}
	bundles, err := listed[cstore.Evolution](ctx, c.Store, "evolutions", &projectID)
	if err != nil {
		return nil, err
	}
	byID := bundlesByID(bundles)
	for _, run := range improvements {
		if (run.Status != cstore.RunStatusCompleted && run.Status != cstore.RunStatusFailed) || run.Improvement == nil || run.Improvement.Ended != nil {
			continue
		}
		// A decided request still in progress whose publication failed, or was settled as not applied, publishes
		// it again. One whose outcome is uncertain is only read back, by the control pass once no invocation can
		// still be sending it, never resent; a request whose bundle was rejected or that ended publishes nothing.
		pull := factoryloopdomain.BatchPull(run, values(pulls))
		if run.Improvement.Commit == nil || (run.Improvement.Published != nil && *run.Improvement.Published) ||
			(pull != nil && (pull.Remote.State == cstore.RemotePullStateClosed || pull.Remote.State == cstore.RemotePullStateMerged)) ||
			factoryloopdomain.StateOfBatch(run, values(pulls), byID) != factoryloopdomain.BatchOpen {
			continue
		}
		unsettled, err := UnsettledPublications(ctx, c, run)
		if err != nil {
			return nil, err
		}
		if len(unsettled) > 0 {
			continue
		}
		if err := m.delivery.PublishImprovement(ctx, admin, projectID, run.ID); err != nil {
			// The next control pass judges the refused publication again.
			_ = m.EndUnpublishable(ctx, run)
		}
	}
	if err := m.CloseUnmerged(ctx, projectID); err != nil {
		return nil, err
	}
	progress, err := ImprovementInProgress(ctx, c, projectID)
	if err != nil || progress == BatchOpen {
		return nil, err
	}
	reviews, err := entries[cstore.Review](ctx, c.Store, "reviews", &projectID)
	if err != nil {
		return nil, err
	}
	for _, review := range reviews {
		if review.Value.Kind != cstore.Pattern || review.Value.Status != cstore.ReviewStatusCompleted || review.Value.Assessment == nil {
			continue
		}
		if slices.ContainsFunc(improvements, func(run *cstore.RunsClass) bool { return run.Improvement.ReviewID == review.Value.ID }) {
			continue
		}
		points := factoryloopdomain.ImprovementPoints(review.Value)
		if len(points) == 0 {
			continue
		}
		project, err := c.Project(ctx, admin.ID, projectID, cstore.Admin)
		if err != nil {
			return nil, err
		}
		if err := c.Active(project); err != nil {
			return nil, err
		}
		// One batch per review: its identity derives from the review, so a concurrent start finds it instead.
		id := platform.Hash(jsjson.Obj("improvementBatch", review.Value.ID))[:36]
		kept, err := KeptCases(ctx, c, projectID)
		if err != nil {
			return nil, err
		}
		// The grouped requests' work whose fixed probes every comparison of the request replays.
		origin := []string{}
		for _, run := range runs {
			if run.Kind == cstore.RunKindChange && run.Benchmark == nil && textOf(run.RequestID) != "" &&
				slices.ContainsFunc(points, func(point cstore.ImprovementPoint) bool { return slices.Contains(point.RequestIDS, *run.RequestID) }) {
				origin = append(origin, run.ID)
			}
		}
		js.SortUTF16(origin)
		// The kept cases its comparison uses are fixed now, before any of its results exist.
		improvement := jsjson.Obj("reviewId", review.Value.ID, "points", pointObjects(review),
			"caseIds", stringList(kept.CaseIDs), "casesLeftOut", stringList(kept.CasesLeftOut), "originRunIds", stringList(origin))
		run, err := m.batchRun(ctx, batchInput{project: project, id: id, actor: admin, improvement: improvement,
			caseIDs: kept.CaseIDs, reviewID: review.Value.ID, budgetID: platform.Hash(jsjson.Obj("improvement", review.Value.ID))})
		if err != nil {
			return nil, err
		}
		return m.queue(ctx, admin, projectID, id, run)
	}
	return nil, nil
}

// queue stores the batch run unless one of the id exists, as the actor's improvement.queued, and answers it.
func (m *Improvements) queue(ctx context.Context, actor *cstore.User, projectID, id string, run *jsjson.Object) (json.RawMessage, error) {
	c := m.ctx
	var queued json.RawMessage
	err := c.Write(ctx, actor.ID, projectID, "improvement.queued", id, func(ctx context.Context) error {
		existing, err := c.Store.Get(ctx, "runs", id)
		if err != nil || existing != nil {
			queued = existing
			return err
		}
		queued, err = c.Store.Put(ctx, "runs", jsjson.MustStringify(run), 0)
		return err
	})
	if err != nil {
		return nil, err
	}
	return queued, nil
}

// EndUnpublishable ends a batch whose publication can no longer be admitted because the project's basis (its
// baseline and the version that baseline adopted) moved since the batch started: its changes rest on what is no
// longer the project's understanding, so it ends with that reason instead of holding the project's one
// improvement in progress for ever. A publication of it whose outcome is still unsettled keeps it, to be read
// back.
func (m *Improvements) EndUnpublishable(ctx context.Context, run *cstore.RunsClass) error {
	c := m.ctx
	project, err := required[cstore.Project](ctx, c.Store, "projects", run.ProjectID)
	if err != nil {
		return err
	}
	basis, err := c.Basis(ctx, project, nil)
	if err != nil {
		return err
	}
	if run.Basis == basis {
		return nil
	}
	unsettled, err := UnsettledPublications(ctx, c, run)
	if err != nil || len(unsettled) > 0 {
		return err
	}
	return m.EndBatch(ctx, run.ID, nil, basisMoved)
}

// endInput is what an end states: the batch revision the administrator saw and a reason of 1 to 4,000
// characters once trimmed.
func readEnd(raw any) (float64, string, error) {
	object, err := strictInput(raw, "revision", "reason")
	if err != nil {
		return 0, "", err
	}
	revision, err := positiveInteger(object, "revision", 0, false)
	if err != nil {
		return 0, "", err
	}
	reason, ok := member(object, "reason").(string)
	reason = jsjson.Trim(reason)
	if length := jsjson.CodePoints(reason); !ok || length < 1 || length > 4000 {
		return 0, "", invalid()
	}
	return *revision, reason, nil
}

// End is an administrator ending a batch still in progress, with a reason, and answers the batch as stored: a
// queued or running batch stops as its run is cancelled, and a completed one is published and compared no more.
// A batch whose comparison is starting or whose bundle and comparison wait for a decision cannot be ended
// (not_ready), nor one with a publication whose outcome is unknown (outcome_unknown) unless the read right before
// the end lets that publication end with the batch; then its receipt is recorded as ended_with_batch. A batch
// whose bundle was adopted is never ended. The reason is kept with the project's secrets redacted. A refused end
// changes nothing. The findings an ended batch held count again at the next pattern review.
func (m *Improvements) End(ctx context.Context, actor *cstore.User, projectID, runID string, raw any) (json.RawMessage, error) {
	c := m.ctx
	revision, text, err := readEnd(raw)
	if err != nil {
		return nil, err
	}
	if _, err := c.Project(ctx, actor.ID, projectID, cstore.Admin); err != nil {
		return nil, err
	}
	owned, err := requireOwned[cstore.RunsClass](ctx, c.Store, "runs", runID, projectID)
	if err != nil {
		return nil, err
	}
	run := owned.Value
	if err := invariant(factoryloopdomain.IsImprovementRun(run), domain.NotFound); err != nil {
		return nil, err
	}
	if err := invariant(run.Revision == revision, domain.Conflict); err != nil {
		return nil, err
	}
	rewritten, err := m.Endable(ctx, run)
	if err != nil {
		return nil, err
	}
	// The reason is stored on the batch and on each publication that ends with it with the project's secrets
	// redacted, as every other settlement reason.
	reason, err := c.Store.Redact(ctx, projectID, text)
	if err != nil {
		return nil, err
	}
	// Work still queued or running stops first, so nothing it would still do follows the end.
	stopping := slices.Contains(factoryloopdomain.Active, run.Status)
	if stopping {
		if _, err := m.runs.Cancel(ctx, actor, projectID, run.ID, revision); err != nil {
			return nil, err
		}
	}
	var answer json.RawMessage
	err = c.Write(ctx, actor.ID, projectID, "improvement.ended", run.ID, func(ctx context.Context) error {
		if _, err := c.Project(ctx, actor.ID, projectID, cstore.Admin); err != nil {
			return err
		}
		current, err := requiredRaw[cstore.RunsClass](ctx, c.Store, "runs", run.ID)
		if err != nil {
			return err
		}
		var unclear []entry[cstore.Operation]
		if stopping {
			if err := invariant(current.Value.CancelRequested && current.Value.Improvement.Ended == nil, domain.Conflict); err != nil {
				return err
			}
		} else {
			if err := invariant(current.Value.Revision == revision, domain.Conflict); err != nil {
				return err
			}
			if unclear, err = m.EndChecks(ctx, current.Value); err != nil {
				return err
			}
			// Only the publications the read let end with the batch do so, as they were when read.
			same := len(unclear) == len(rewritten)
			for _, receipt := range unclear {
				same = same && slices.ContainsFunc(rewritten, func(read entry[cstore.Operation]) bool {
					return read.Value.ID == receipt.Value.ID && read.Value.Revision == receipt.Value.Revision
				})
			}
			if err := invariant(same, domain.Conflict); err != nil {
				return err
			}
		}
		now := c.Now()
		for _, receipt := range unclear {
			object := receipt.Object.Clone().Set("state", "confirmed").Set("result", nil).
				Set("settlement", jsjson.Obj("actorId", actor.ID, "at", now, "reason", reason, "outcome", "ended_with_batch")).
				Set("updatedAt", now)
			if _, err := c.Store.Put(ctx, "operations", jsjson.MustStringify(object), int64(receipt.Value.Revision)); err != nil {
				return err
			}
			if err := c.Store.Audit(ctx, projectID, actor.ID, "external.settled_ended_with_batch", receipt.Value.ID, now); err != nil {
				return err
			}
		}
		answer, err = c.Store.Put(ctx, "runs", jsjson.MustStringify(endedBatch(current.Object, reason, actor.ID, float64(now))),
			int64(current.Value.Revision))
		return err
	})
	if err != nil {
		return nil, err
	}
	return answer, nil
}

// endedBatch is the batch run (as stored) recording that it ended at `at` for reason, by actorID (nil: Milo),
// in the TypeScript key order; the end lets go of a comparison claim it still carries.
func endedBatch(run *jsjson.Object, reason string, actorID any, at float64) *jsjson.Object {
	improvement := memberObject(run, "improvement").Clone().Set("comparing", jsjson.Undefined{}).
		Set("ended", jsjson.Obj("reason", reason, "actorId", actorID, "at", at))
	return run.Clone().Set("improvement", improvement).Set("updatedAt", at)
}

// Endable is what an end of the batch must hold, read right before it: it refuses as EndChecks does, and with
// outcome_unknown unless each publication of it whose outcome is unclear may end with the batch (see
// ImprovementDelivery.EndsWithBatch), also when that read fails. Answers those publications, which end with the
// batch.
func (m *Improvements) Endable(ctx context.Context, run *cstore.RunsClass) ([]entry[cstore.Operation], error) {
	unclear, err := m.EndChecks(ctx, run)
	if err != nil {
		return nil, err
	}
	for _, receipt := range unclear {
		ends, err := m.delivery.EndsWithBatch(ctx, receipt.Value)
		if err := invariant(err == nil && ends, domain.OutcomeUnknown); err != nil {
			return nil, err
		}
	}
	return unclear, nil
}

// EndChecks refuses with not_ready unless the batch is still in progress, no comparison of it is starting (a
// claim that outlived its lifetime is no one's and refuses nothing) and no bundle of it waits for a decision,
// without reading the provider; answers the publications of it that may have reached the provider unconfirmed.
// A completed batch that ended without activation while its pull request is closed or merged may still be ended
// while such a publication of it holds its logical change, so that publication ends with it. A batch whose
// bundle was adopted is never ended.
func (m *Improvements) EndChecks(ctx context.Context, run *cstore.RunsClass) ([]entry[cstore.Operation], error) {
	c := m.ctx
	var bundle *cstore.Evolution
	if run.Improvement != nil && textOf(run.Improvement.EvolutionID) != "" {
		var err error
		if bundle, err = stored[cstore.Evolution](ctx, c.Store, "evolutions", *run.Improvement.EvolutionID); err != nil {
			return nil, err
		}
	}
	pulls, err := looseListed[cstore.PullsClass](ctx, c.Store, "pulls", &run.ProjectID)
	if err != nil {
		return nil, err
	}
	byID := map[string]cstore.Evolution{}
	if bundle != nil {
		byID[bundle.ID] = *bundle
	}
	state := factoryloopdomain.StateOfBatch(run, values(pulls), byID)
	operations, err := UnsettledPublications(ctx, c, run)
	if err != nil {
		return nil, err
	}
	unclear := make([]entry[cstore.Operation], 0, len(operations))
	for _, operation := range operations {
		item, err := requiredRaw[cstore.Operation](ctx, c.Store, "operations", operation.ID)
		if err != nil {
			return nil, err
		}
		unclear = append(unclear, item)
	}
	var presented cstore.RemotePullState
	if pull := factoryloopdomain.BatchPull(run, values(pulls)); pull != nil {
		presented = pull.Remote.State
	}
	adopted := bundle != nil && bundle.Status == cstore.EvolutionStatusAdopted
	proposed := bundle != nil && bundle.Status == cstore.EvolutionStatusProposed
	// Its pull request closed or merged, or none was recorded: the request's one commit is that publication.
	endedWithUnclear := state == factoryloopdomain.BatchEnded && len(unclear) > 0 && run.Status == cstore.RunStatusCompleted &&
		(run.Improvement == nil || run.Improvement.Ended == nil) && !adopted && presented != cstore.Open
	if err := invariant(!factoryloopdomain.ComparisonClaimed(run.Improvement, float64(c.Now())) && !proposed &&
		(state == factoryloopdomain.BatchOpen || endedWithUnclear), domain.NotReady); err != nil {
		return nil, err
	}
	return unclear, nil
}

// EndBatch records on the batch why it ended and who ended it (nil: Milo), once.
func (m *Improvements) EndBatch(ctx context.Context, runID string, actorID *string, reason string) error {
	c := m.ctx
	return c.Store.Atomic(ctx, func(ctx context.Context) error {
		current, err := requiredRaw[cstore.RunsClass](ctx, c.Store, "runs", runID)
		if err != nil || (current.Value.Improvement != nil && current.Value.Improvement.Ended != nil) {
			return err
		}
		if _, err := c.Store.Put(ctx, "runs", jsjson.MustStringify(endedBatch(current.Object, reason, orNil(actorID), float64(c.Now()))),
			int64(current.Value.Revision)); err != nil {
			return err
		}
		actor := "system"
		if actorID != nil {
			actor = *actorID
		}
		return c.Store.Audit(ctx, current.Value.ProjectID, actor, "improvement.ended", runID, c.Now())
	})
}

// batchInput is what a batch run is made of: the project, its id, the actor, its improvement (as the run records
// it) with the kept cases and review it names, its allowance (activeMS: an administrator's new finite allowance
// for a revision, the definition's otherwise) and the batch it revises.
type batchInput struct {
	project     *cstore.Project
	id          string
	actor       *cstore.User
	improvement *jsjson.Object
	caseIDs     []string
	reviewID    string
	budgetID    string
	activeMS    *float64
	predecessor *string
}

// batchRun is a queued improvement request on the project's current source, baseline and profile, under the
// active factory loop definition and its limits, or an administrator's allowance for a revision. Its fixed
// analysis names each point as a behavior to change and each kept case as one to preserve. A first request and
// a revision without some points are built alike.
func (m *Improvements) batchRun(ctx context.Context, input batchInput) (*jsjson.Object, error) {
	c := m.ctx
	project := input.project
	source, err := c.CurrentSource(ctx, input.actor.ID, project.ID)
	if err != nil {
		return nil, err
	}
	definition, err := ActiveFactoryLoopDefinition(ctx, c.Store, project)
	if err != nil {
		return nil, err
	}
	settings := defaultSettings()
	if definition != nil {
		raw, err := c.Store.Require(ctx, "factoryLoopDefinitions", definition.ID)
		if err != nil {
			return nil, err
		}
		if settings, err = record(raw); err != nil {
			return nil, err
		}
	}
	productRaw, err := c.Store.Require(ctx, "profiles", project.ProfileID)
	if err != nil {
		return nil, err
	}
	product, err := record(productRaw)
	if err != nil {
		return nil, err
	}
	var baseline *cstore.Baseline
	if textOf(project.BaselineID) != "" {
		if baseline, err = required[cstore.Baseline](ctx, c.Store, "baselines", *project.BaselineID); err != nil {
			return nil, err
		}
	}
	if err := invariant(baseline != nil, domain.NotReady); err != nil {
		return nil, err
	}
	var kept []*jsjson.Object
	for _, id := range input.caseIDs {
		raw, err := c.Store.Require(ctx, "evaluationCases", id)
		if err != nil {
			return nil, err
		}
		item, err := record(raw)
		if err != nil {
			return nil, err
		}
		kept = append(kept, item)
	}
	var typed []cstore.ImprovementPoint
	if err := json.Unmarshal(jsjson.MustStringify(orNull(member(input.improvement, "points"))), &typed); err != nil {
		return nil, err
	}
	title, body := factoryloopdomain.ImprovementRequest(typed)
	var ontologyID any
	if project.OntologyEnabled {
		ontologyID = orNil(baseline.OntologyID)
	}
	basis, err := c.Basis(ctx, project, nil)
	if err != nil {
		return nil, err
	}
	limits := memberObject(settings, "limits").Clone()
	if input.activeMS != nil {
		limits.Set("activeMs", *input.activeMS)
	}
	entity, err := c.Entity(project.ID, input.id)
	if err != nil {
		return nil, err
	}
	return entity.Object().Set("kind", "change").Set("improvement", input.improvement).Set("requestId", nil).
		Set("logicalKey", "improvement:"+project.ID).Set("actorId", input.actor.ID).Set("originalActorId", input.actor.ID).
		Set("resumedBy", []any{}).Set("status", "queued").Set("stage", "queued").Set("reason", nil).
		Set("sourceSha", source.BranchSHA).Set("baselineId", orNil(project.BaselineID)).Set("ontologyId", ontologyID).
		Set("profile", factoryLoopProfile(product, settings)).Set("decisionIds", []any{}).Set("decisionRevisions", []any{}).
		Set("basis", basis).Set("budget", jsjson.Obj("id", input.budgetID, "limits", limits)).
		Set("requestSnapshot", jsjson.Obj("id", input.id, "title", title, "body", body,
			"source", jsjson.Obj("provider", "direct", "objectId", input.reviewID, "revision", "1", "url", nil))).
		Set("analysisSnapshot", improvementAnalysis(typed, kept, baseline.ID, source.BranchSHA, ontologyID)).
		Set("phase", "planning").Set("activeMs", 0.0).Set("rounds", 0.0).Set("activeSince", nil).Set("cancelRequested", false).
		Set("predecessorId", orNil(input.predecessor)).Set("changes", []any{}).Set("checks", []any{}).Set("attempts", []any{}).
		Set("model", nil).Set("toolVersion", nil).Set("usage", nil).Set("resultId", nil), nil
}

// factoryLoopProfile is the profile a run of the factory loop works under, in the TypeScript key order: the
// product's active profile (as stored), whose registered checks every improvement build still runs, with the
// factory loop settings' allowance, added checks, turn and retry limits, workspace hooks and language tools over
// the product's, and work template (see factoryloopdomain.FactoryLoopProfile). settings is the active definition
// as stored, or the default settings.
func factoryLoopProfile(product, settings *jsjson.Object) *jsjson.Object {
	own := objects(member(product, "checks"))
	var added []any
	for _, check := range objects(member(settings, "checks")) {
		if !slices.ContainsFunc(own, func(item *jsjson.Object) bool { return member(item, "name") == member(check, "name") }) {
			added = append(added, check)
		}
	}
	profile := product.Clone()
	// The added checks are required wherever the product workflow's change work requires its own.
	if workflow := memberObject(product, "workflow"); workflow != nil {
		steps := []any{}
		for _, step := range objects(member(workflow, "steps")) {
			if member(step, "stage") == "change" && slices.Contains(stringsOf(member(step, "outputs")), "change_candidate") {
				required := slices.Clone(elements(step, "requiredChecks"))
				for _, check := range added {
					required = append(required, clone(check))
				}
				step = step.Clone().Set("requiredChecks", required)
			}
			steps = append(steps, step)
		}
		profile.Set("workflow", workflow.Clone().Set("steps", steps))
	}
	instructions := member(settings, "instructions")
	if !jsjson.Truthy(instructions) {
		instructions = factoryloopdomain.DefaultFactoryLoopInstructions
	}
	checks := append(slices.Clone(elements(product, "checks")), added...)
	factory := jsjson.NewObject()
	productFactory := memberObject(product, "factory")
	if productFactory != nil {
		factory = productFactory.Clone()
	}
	factory.Set("agent", member(settings, "agent"))
	productHooks := member(productFactory, "hooks")
	settingsHooks := member(settings, "hooks")
	var hooks any = jsjson.Undefined{}
	if jsjson.Truthy(settingsHooks) || jsjson.Truthy(productHooks) {
		merged := jsjson.NewObject()
		for _, source := range []any{productHooks, settingsHooks} {
			if object, ok := source.(*jsjson.Object); ok && object != nil {
				for _, key := range object.Keys() {
					value, _ := object.Get(key)
					merged.Set(key, value)
				}
			}
		}
		hooks = merged
	}
	factory.Set("hooks", hooks)
	tools := member(settings, "tools")
	if isUndefined(tools) || tools == nil {
		tools = member(productFactory, "tools")
	}
	factory.Set("tools", tools)
	return profile.Set("limits", member(settings, "limits")).Set("checks", checks).Set("harnessInstructions", instructions).
		Set("instructionsTemplate", true).Set("factory", factory)
}

// improvementAnalysis is the fixed analysis an improvement request works from, in the TypeScript key order
// (see factoryloopdomain.ImprovementAnalysis): each point (as the run records it) a behavior to change, each kept
// evaluation case (as stored) a behavior to preserve, and the one work unit the files an improvement may change.
func improvementAnalysis(points []cstore.ImprovementPoint, kept []*jsjson.Object, baselineID, sourceSHA string, ontologyID any) *jsjson.Object {
	verification := func() *jsjson.Object {
		return jsjson.Obj("source", "request", "kind", "not_checkable",
			"detail", "벤치마크 비교가 고정 사례를 현재 정의와 바뀐 정의로 재실행해 판정합니다.", "evidence", []any{})
	}
	scenarios := []any{}
	for _, point := range points {
		scenarios = append(scenarios, jsjson.Obj("id", point.ID, "source", "request",
			"criterion", factoryloopdomain.PointCriterion(point), "input", "근거 요청 "+strings.Join(point.RequestIDS, ", ")+"의 고정 사례",
			"expectedOutcome", "바뀐 정의로 재실행한 근거 요청의 사례가 통과한다", "behavior", "changed",
			"ruleIds", []any{}, "handoffIds", []any{}, "checkRefs", []any{}, "evidence", []any{}, "verification", verification()))
	}
	for _, item := range kept {
		scenario := memberObject(item, "scenario").Clone()
		id, _ := item.String("id")
		scenarios = append(scenarios, scenario.Set("id", "case-"+id).Set("behavior", "preserved").Set("verification", verification()))
	}
	coverage := func() *jsjson.Object {
		return jsjson.Obj("status", "not_applicable", "reason", "팩토리 개선은 업무 모델을 바꾸지 않습니다.", "evidence", []any{})
	}
	paths := func() []any { return stringList(factoryloopdomain.ImprovementPaths) }
	return jsjson.Obj("kind", "bug", "summary", "반복된 실패 원인을 줄이도록 팩토리 정의·하네스 지침·검사를 고칩니다.",
		"affectedPaths", paths(), "checkCandidates", []any{"벤치마크 비교"}, "evidence", []any{}, "importance", "unknown",
		"uncertainties", []any{}, "contractChanges", false, "baselineId", baselineID, "sourceSha", sourceSHA,
		"ontologyId", ontologyID, "requestRevision", 1.0,
		"workScope", jsjson.Obj("basis", "source", "contexts", []any{}, "rules", []any{}, "steps", []any{}, "handoffs", []any{},
			"coverage", jsjson.Obj("contexts", coverage(), "rules", coverage(), "flows", coverage(), "handoffs", coverage()),
			"concepts", []any{},
			"workUnits", []any{jsjson.Obj("id", "factory", "contextId", "factory",
				"responsibility", "팩토리 정의·하네스 지침·등록 검사가 실행하는 기계적 검사", "ruleIds", []any{}, "stepIds", []any{},
				"handoffIds", []any{}, "allowedPaths", paths(), "realizations", []any{}, "preconditions", []any{}, "evidence", []any{},
				"sourceVerdict", "stated")},
			"sharedScope", []any{}, "scenarios", scenarios, "importanceEvidence", []any{}, "uncertainties", []any{}))
}

// CloseUnmerged ends the waiting bundle of each batch whose pull request was closed without merging: the bundle
// is rejected with that reason, so the batch is no longer in progress and its history says why.
func (m *Improvements) CloseUnmerged(ctx context.Context, projectID string) error {
	c := m.ctx
	pulls, err := looseListed[cstore.PullsClass](ctx, c.Store, "pulls", &projectID)
	if err != nil {
		return err
	}
	runs, err := listed[cstore.RunsClass](ctx, c.Store, "runs", &projectID)
	if err != nil {
		return err
	}
	for _, run := range runs {
		if !factoryloopdomain.IsImprovementRun(run) || run.Improvement == nil || textOf(run.Improvement.EvolutionID) == "" {
			continue
		}
		if pull := factoryloopdomain.BatchPull(run, values(pulls)); pull != nil && pull.Remote.State == cstore.RemotePullStateClosed {
			if err := m.EndBundle(ctx, projectID, *run.Improvement.EvolutionID, closedUnmerged); err != nil {
				return err
			}
		}
	}
	return nil
}
