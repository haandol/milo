package requestshandler

import (
	"context"
	"slices"

	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/ticket"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// maxTitle is how much of a decision's title, in UTF-16 code units, a premise question quotes.
const maxTitle = 200

// The changed premises a request's owner reads among its analysis questions.
const (
	SupersededRevision = "같은 요청의 새 입력 개정이 있습니다. 이 개정의 분석으로는 실행하지 않으며 새 개정의 분석을 확인해야 합니다."
	SourceMoved        = "분석한 뒤 대상 코드 버전이 바뀌었습니다. 현재 코드로 다시 분석해야 합니다."
	BaselineRenewed    = "분석한 뒤 다른 기준선이 채택되었습니다. 현재 기준선으로 다시 분석해야 합니다."
	OntologySwitched   = "분석한 뒤 온톨로지 사용 설정이 바뀌었습니다. 현재 설정으로 다시 분석해야 합니다."
	ParentRevised      = "상위 요청의 새 입력 개정이 분해를 다시 정했습니다. 이 하위 작업을 계속할지 담당자가 확인해야 합니다."
	ModelReplaced      = "분석한 뒤 다른 업무 모델이 채택되었습니다. 현재 업무 모델로 다시 분석해야 합니다."
	// EarlierAnalysis is why a change made under an earlier analysis is not merged automatically.
	EarlierAnalysis = "요청을 다시 분석했거나 요청이 실행 준비 상태가 아니어서, 이전 분석으로 만든 이 변경을 자동으로 병합하지 않습니다."
)

// decisionBasisChanged is the question naming a decision whose fixed basis no longer matches.
func decisionBasisChanged(title string) string {
	return "분석·결정한 뒤 결정의 근거가 바뀌었습니다. 다시 분석하고 결정을 다시 만들어야 합니다: " + js.PrefixUTF16(title, maxTitle)
}

// OutdatedAnalysis reports whether an analysis ended without a result only because the baseline it was
// admitted on is no longer the project's current adopted one (baselineID, with baseline its record or nil), as
// when a merge moved the branch while the analysis was queued or running. Its request still waits for
// analysis: the loop prepares the current version, renews or waits for an administrator's adoption, and
// analyses the request again there. Any other ending, including a refusal on the current adopted baseline,
// stays with the request's owner.
func OutdatedAnalysis(run *cstore.RunsClass, baselineID *string, baseline *cstore.Baseline) bool {
	return run.Kind == cstore.RunKindAnalysis && run.Status == cstore.RunStatusFailed && text(run.Reason) == "not_ready" && run.ResultID == nil &&
		(!equalNullable(run.BaselineID, baselineID) || baseline == nil || baseline.Status != cstore.BaselineStatusAdopted ||
			baseline.AdoptedSHA == nil || *baseline.AdoptedSHA != run.SourceSHA)
}

// equalNullable reports whether two nullable strings are the same value, null equal only to null.
func equalNullable(a, b *string) bool {
	if a == nil || b == nil {
		return a == nil && b == nil
	}
	return *a == *b
}

// RetriedReview reports whether a failed analysis of a ticket request, which is its ticket's review, is tried
// again: it ended on a model failure, a stopped or timed-out session, a malformed answer or a verdict that
// could not be recorded, none of which is a verdict. The loop analyses the request again at a later pass,
// each attempt drawing on the request's cumulative limits, which admission enforces; an attempt that used them
// up ends the review, and so does a template error, which starts no model and is the factory definition's to
// fix. A cancelled, held or unconfirmed end is no failure. Callers apply it to the analyses of ticket requests
// only.
func RetriedReview(run *cstore.RunsClass) bool {
	return run.Kind == cstore.RunKindAnalysis && run.Status == cstore.RunStatusFailed &&
		run.Stage != "budget_exhausted" && run.Stage != "template_error"
}

// ReviewRetryDue is when the next attempt of a ticket request's review may start, given the runs of that
// request: its latest analyses that ended in a failure tried again (see RetriedReview) are consecutive
// failures, and the next attempt waits 10 s × 2^(n−1) after the n-th of them ended, capped at the retry wait the
// failed attempt's admission fixed, as Symphony retries a worker that exited abnormally. The wait uses no
// active time or round, and once the request's limits are used up admission ends the review whatever it is.
// Nil when the latest analysis is no such failure.
func ReviewRetryDue(runs []*cstore.RunsClass) *float64 {
	var analyses []*cstore.RunsClass
	for _, run := range runs {
		if run.Kind == cstore.RunKindAnalysis {
			analyses = append(analyses, run)
		}
	}
	slices.SortStableFunc(analyses, func(a, b *cstore.RunsClass) int { return compareNumbers(b.CreatedAt, a.CreatedAt) })
	count := slices.IndexFunc(analyses, func(run *cstore.RunsClass) bool { return !RetriedReview(run) })
	if count < 0 {
		count = len(analyses)
	}
	if count == 0 {
		return nil
	}
	latest := analyses[0]
	var limit *float64
	if factory := latest.Profile.Factory; factory != nil && factory.Agent != nil {
		limit = factory.Agent.RetryBackoffMaxMS
	}
	due := latest.UpdatedAt + ticket.RetryDelayMS(count, limit)
	return &due
}

// compareNumbers orders numbers as a sort comparator subtracting them does.
func compareNumbers(a, b float64) int {
	switch {
	case a < b:
		return -1
	case a > b:
		return 1
	}
	return 0
}

// SuccessorRevision is the newer input revision that replaces the request within the same logical request: a
// later ticket revision or a recorded clarification answer. A replaced revision stays readable history, but it
// no longer starts analysis, decision drafting or code work, admitted work starts no further repair round and
// no model after waiting for a worker, and its pull requests are not merged automatically; only the model call
// already in progress keeps its input. Nil while the request is the latest revision. An edit recorded while
// Milo's ticket review label gated the ticket (an unapplied revision) replaces nothing until it is applied.
func SuccessorRevision(ctx context.Context, s platform.StateStore, request *cstore.WorkRequest) (*Request, error) {
	requests, err := listRecords[cstore.WorkRequest](ctx, s, "requests", inProject(request.ProjectID))
	if err != nil {
		return nil, err
	}
	for _, item := range requests {
		if text(item.Value.PredecessorID) == request.ID && item.Value.PredecessorID != nil && !unapplied(item.Value) {
			return &item, nil
		}
	}
	return nil, nil
}

// unapplied reports whether a revision is an unapplied edit, which replaces nothing.
func unapplied(request *cstore.WorkRequest) bool {
	return request.Unapplied != nil && *request.Unapplied
}

// ReplacedRevisions are the ids of the revisions among requests that a newer input revision replaced, by the
// rule of SuccessorRevision: an edit recorded while Milo's ticket review label gated the ticket replaces
// nothing.
func ReplacedRevisions(requests []*cstore.WorkRequest) map[string]bool {
	replaced := map[string]bool{}
	for _, request := range requests {
		if !unapplied(request) && text(request.PredecessorID) != "" {
			replaced[*request.PredecessorID] = true
		}
	}
	return replaced
}

// parentID is a request's parent, "" when it has none.
func parentID(request *cstore.WorkRequest) string {
	id, _ := request.ParentID.Get()
	return id
}

// isSubtask reports whether a request was split from a parent.
func isSubtask(request *cstore.WorkRequest) bool {
	origin, ok := request.Origin.Get()
	return ok && origin == cstore.Subtask
}

// ParentRevisionReplaced reports whether the request is a subtask whose parent revision was replaced by a
// newer input revision. Its fixed request and split are then no longer the parent's: like a replaced revision
// of its own, it starts no further work until the newer parent revision's analysis carried it over, started it
// afresh or stopped it.
func ParentRevisionReplaced(ctx context.Context, s platform.StateStore, request *cstore.WorkRequest) (bool, error) {
	if !isSubtask(request) || parentID(request) == "" {
		return false, nil
	}
	parent, err := getRecord[cstore.WorkRequest](ctx, s, "requests", parentID(request))
	if err != nil || parent == nil {
		return false, err
	}
	successor, err := SuccessorRevision(ctx, s, parent.Value)
	return successor != nil, err
}

// awaitsParentConfirmation reports whether the request waits for its owner to confirm that a newer revision of
// its parent changed its split.
func awaitsParentConfirmation(request *cstore.WorkRequest) bool {
	return request.State == cstore.NeedsClarification && request.Analysis != nil &&
		contains(request.Analysis.Uncertainties, ParentRevised)
}

// DroppedByParentRevision reports whether the request is a started subtask that the newest revision of its
// parent no longer has: it waits for its owner's confirmation of a parent revision, its parent revision was
// replaced, and the newest revision of the parent was analysed without moving it there. The owner's answer
// continues it as its own work, outside the replaced split. While the newest parent revision is not analysed
// yet, nothing has dropped it: an answer keeps it in its split, and that analysis carries it over, starts it
// afresh or sends it to its owner again.
func DroppedByParentRevision(ctx context.Context, s platform.StateStore, request *cstore.WorkRequest) (bool, error) {
	if !awaitsParentConfirmation(request) || !isSubtask(request) || parentID(request) == "" {
		return false, nil
	}
	records, err := listRecords[cstore.WorkRequest](ctx, s, "requests", inProject(request.ProjectID))
	if err != nil {
		return false, err
	}
	requests := values(records)
	find := func(keep func(*cstore.WorkRequest) bool) *cstore.WorkRequest {
		if index := slices.IndexFunc(requests, keep); index >= 0 {
			return requests[index]
		}
		return nil
	}
	newest := find(func(item *cstore.WorkRequest) bool { return item.ID == parentID(request) })
	for seen := map[string]bool{}; newest != nil && !seen[newest.ID]; {
		seen[newest.ID] = true
		id := newest.ID
		next := find(func(item *cstore.WorkRequest) bool {
			return item.PredecessorID != nil && *item.PredecessorID == id && !unapplied(item)
		})
		if next == nil {
			break
		}
		newest = next
	}
	return newest != nil && newest.ID != parentID(request) && newest.Analysis != nil, nil
}

// DeliveredUnderCurrentAnalysis reports whether the change the run delivered rests on its request as the
// request stands now: the request is ready and still holds the analysis the run's code work was admitted
// under. A request analysed again, into a split, a question, a decision or even the same kind, or sent to
// confirmation no longer vouches for a change made under its earlier analysis, so Milo merges automatically
// only a change that its current analysis admitted; new code work under that analysis delivers one. With
// waiting, a request that waits for analysis or decision confirmation while it still holds that very analysis —
// after a round left the approved scope, for example — vouches for it too, as a draft for manual review needs;
// a split parent never does. Work without a request has no analysis to compare.
func DeliveredUnderCurrentAnalysis(ctx context.Context, s platform.StateStore, run *cstore.RunsClass, waiting bool) (bool, error) {
	if text(run.RequestID) == "" {
		return true, nil
	}
	request, err := requireRecord[cstore.WorkRequest](ctx, s, "requests", *run.RequestID)
	if err != nil {
		return false, err
	}
	state := request.Value.State
	standing := state == cstore.Ready
	if waiting {
		standing = state != cstore.Split && state != cstore.WorkRequestStateDone && state != cstore.WorkRequestStateCancelled
	}
	admitted, ok := run.AnalysisSnapshot.Get()
	current := request.Value.Analysis
	return standing && ok && current != nil && admitted.RequestRevision == current.RequestRevision &&
		equalNullable(admitted.RequestSourceRevision, current.RequestSourceRevision) &&
		admitted.SourceSHA == current.SourceSHA && admitted.BaselineID == current.BaselineID &&
		admitted.Kind == current.Kind, nil
}

// ParentRevisionUnconfirmed reports whether a subtask's delivered change rests on a parent revision its owner
// has not confirmed: the parent revision was replaced, or a newer one changed its split and the owner has not
// yet answered or analysed it again. Milo does not merge such a change automatically.
func ParentRevisionUnconfirmed(ctx context.Context, s platform.StateStore, request *cstore.WorkRequest) (bool, error) {
	if !isSubtask(request) {
		return false, nil
	}
	if awaitsParentConfirmation(request) {
		return true, nil
	}
	return ParentRevisionReplaced(ctx, s, request)
}

// ChangedPremises are why the analysis of a request no longer describes the work it would start: a newer
// revision of the same request exists, the branch moved away from the analysed version (branchSHA), another
// baseline was adopted, the ontology setting differs from the one analysed under, or a decision's fixed basis
// no longer matches the current project understanding. Changes of adopted business meaning are reported by
// RequireMeaningReconfirmation. Empty when every premise still holds, and for a request without an analysis.
func ChangedPremises(ctx context.Context, c *platform.Context, project *cstore.Project, request Request, branchSHA string) ([]string, error) {
	return changedPremises(ctx, c, project, request, request.Value.DecisionIDS, branchSHA)
}

// changedPremises are ChangedPremises with the decisions whose basis is a premise.
func changedPremises(ctx context.Context, c *platform.Context, project *cstore.Project, request Request, decisionIDs []string, branchSHA string) ([]string, error) {
	analysis := request.Value.Analysis
	reasons := []string{}
	if analysis == nil {
		return reasons, nil
	}
	successor, err := SuccessorRevision(ctx, c.Store, request.Value)
	if err != nil {
		return nil, err
	}
	if successor != nil {
		reasons = append(reasons, SupersededRevision)
	}
	if analysis.SourceSHA != branchSHA {
		reasons = append(reasons, SourceMoved)
	}
	if project.BaselineID == nil || analysis.BaselineID != *project.BaselineID {
		reasons = append(reasons, BaselineRenewed)
	}
	if (analysis.OntologyID != nil) != project.OntologyEnabled {
		reasons = append(reasons, OntologySwitched)
	}
	basis, err := c.Basis(ctx, project, request.Object)
	if err != nil {
		return nil, err
	}
	for _, id := range decisionIDs {
		decision, err := requireRecord[cstore.Decision](ctx, c.Store, "decisions", id)
		if err != nil {
			return nil, err
		}
		if decision.Value.Basis != basis {
			reasons = append(reasons, decisionBasisChanged(decision.Value.Title))
		}
	}
	return reasons, nil
}

// reanalysedPremises are the changed premises a passed ticket's content follows by analysing again with its
// review fixed.
var reanalysedPremises = []string{SourceMoved, BaselineRenewed, OntologySwitched, ModelReplaced}

// PassedTicketPremises are the changed premises of a ticket request whose content passed its review: those of
// ChangedPremises, and another adopted business model than the one it was analysed under. A decision's basis
// is a premise only while decisions gate the analysed work, as for a feature or a contract change. passed is
// false, with no reasons, for a request without an analysis and for any other request.
func PassedTicketPremises(ctx context.Context, c *platform.Context, tickets TicketReviews, request Request, branchSHA string) (reasons []string, passed bool, err error) {
	analysis := request.Value.Analysis
	if analysis == nil {
		return nil, false, nil
	}
	if passed, err = tickets.PassedTicketReview(ctx, request.Value); err != nil || !passed {
		return nil, false, err
	}
	stored, err := requireRecord[cstore.Project](ctx, c.Store, "projects", request.Value.ProjectID)
	if err != nil {
		return nil, false, err
	}
	project := stored.Value
	decisionIDs := []string{}
	if analysis.Kind != cstore.Bug || analysis.ContractChanges {
		decisionIDs = request.Value.DecisionIDS
	}
	if reasons, err = changedPremises(ctx, c, project, request, decisionIDs, branchSHA); err != nil {
		return nil, false, err
	}
	var baseline *Stored[cstore.Baseline]
	if id := text(project.BaselineID); id != "" {
		if baseline, err = getRecord[cstore.Baseline](ctx, c.Store, "baselines", id); err != nil {
			return nil, false, err
		}
	}
	var adopted *string
	if baseline != nil {
		adopted = baseline.Value.OntologyID
	}
	if project.OntologyEnabled && analysis.OntologyID != nil && !equalNullable(analysis.OntologyID, adopted) {
		reasons = append(reasons, ModelReplaced)
	}
	return reasons, true, nil
}

// The work a ticket request whose content passed its review does next (see PassedTicketWork).
const (
	PassedTicketAnalysis = "analysis"
	PassedTicketDecision = "decision"
)

// PassedTicketWork is what a ticket request whose content passed its review does next, given its changed
// premises (see PassedTicketPremises). Its content is not reviewed again. A moved source, another adopted
// baseline or business model, or a switched ontology setting analyses it again with the review's items and
// scenarios fixed (PassedTicketAnalysis), writing nothing new on the ticket. Once its analysis rests on the
// current premises, decisions whose basis changed are drafted again (PassedTicketDecision) and wait for their
// review like any other decision. "" when no premise changed, and for a newer input revision of the same
// request, which goes to confirmation.
func PassedTicketWork(reasons []string) string {
	if len(reasons) == 0 || contains(reasons, SupersededRevision) {
		return ""
	}
	if slices.ContainsFunc(reasons, func(reason string) bool { return contains(reanalysedPremises, reason) }) {
		return PassedTicketAnalysis
	}
	return PassedTicketDecision
}

// RequirePremiseConfirmation moves a ready request, or a needs_decision request whose decisions wait for
// review, to needs_clarification once its analysis premises changed, instead of leaving it advertised while
// neither code work nor decision approval can be admitted any more. The reasons join the analysis questions,
// so the requester or assignee sees what changed and can answer or re-analyse against the current source. The
// earlier analysis result stays in its run record. It reports false, changing nothing, when the request is no
// longer the observed revision in one of those states or every premise still holds, and for a ticket request
// whose content passed its review and which follows its changed premises by analysing again or drafting its
// decisions again (see PassedTicketWork): the control loop starts that work, and the content is not reviewed
// again. It runs inside the caller's transaction. premises, when not nil (even empty), are the changed premises
// of observed this transaction already found, which stand for the record only while it is still that
// revision; nil premises are found here.
func RequirePremiseConfirmation(ctx context.Context, c *platform.Context, tickets TicketReviews, observed *cstore.WorkRequest,
	actorID, branchSHA string, premises []string) (bool, error) {
	request, err := requireRecord[cstore.WorkRequest](ctx, c.Store, "requests", observed.ID)
	if err != nil {
		return false, err
	}
	state := request.Value.State
	reviewing := state == cstore.NeedsDecision && len(request.Value.DecisionIDS) > 0
	if request.Value.Revision != observed.Revision || (state != cstore.Ready && !reviewing) || request.Value.Analysis == nil {
		return false, nil
	}
	reasons := premises
	if premises == nil {
		passed, isPassed, err := PassedTicketPremises(ctx, c, tickets, request, branchSHA)
		if err != nil {
			return false, err
		}
		if isPassed && PassedTicketWork(passed) != "" {
			return false, nil
		}
		reasons = passed
		if !isPassed {
			project, err := requireRecord[cstore.Project](ctx, c.Store, "projects", request.Value.ProjectID)
			if err != nil {
				return false, err
			}
			if reasons, err = ChangedPremises(ctx, c, project.Value, request, branchSHA); err != nil {
				return false, err
			}
		}
	}
	if len(reasons) == 0 {
		return false, nil
	}
	return true, ConfirmChangedPremises(ctx, c, request.Object, actorID, reasons)
}

// ConfirmChangedPremises moves an analysed request to needs_clarification with the reasons joined to its
// analysis questions (each question once, in order), so its requester or assignee confirms the changed
// premise before any further decision drafting or code round, and records it as the actor's
// request.premise_changed. The earlier analysis result stays in its run record. It runs inside the caller's
// transaction; request is the current revision of the record, as stored, with the analysis to keep.
func ConfirmChangedPremises(ctx context.Context, c *platform.Context, request *jsjson.Object, actorID string, reasons []string) error {
	analysis, ok := request.Object("analysis")
	if !ok {
		return fail(domain.InternalError)
	}
	revision, _ := request.Number("revision")
	if _, err := c.Store.Put(ctx, "requests", jsjson.MustStringify(request.Clone().
		Set("state", string(cstore.NeedsClarification)).
		Set("analysis", analysis.Clone().Set("kind", string(cstore.Clarification)).
			Set("uncertainties", joinQuestions(member(analysis, "uncertainties"), reasons))).
		Set("updatedAt", c.Now())), int64(revision)); err != nil {
		return err
	}
	projectID, _ := request.String("projectId")
	id, _ := request.String("id")
	return c.Store.Audit(ctx, projectID, actorID, "request.premise_changed", id, c.Now())
}

// joinQuestions are a request's questions followed by more, each once in its first place.
func joinQuestions(questions any, more []string) []any {
	seen := map[string]bool{}
	out := []any{}
	add := func(question string) {
		if !seen[question] {
			seen[question] = true
			out = append(out, question)
		}
	}
	list, _ := questions.([]any)
	for _, item := range list {
		if question, ok := item.(string); ok {
			add(question)
		}
	}
	for _, question := range more {
		add(question)
	}
	return out
}
