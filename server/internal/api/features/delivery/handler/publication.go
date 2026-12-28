package deliveryhandler

import (
	"context"
	"slices"

	deliveryrecords "github.com/haandol/milo/server/internal/api/features/delivery/records"
	factoryloopdomain "github.com/haandol/milo/server/internal/api/features/factory-loop/domain"
	projectshandler "github.com/haandol/milo/server/internal/api/features/projects/handler"
	reviewdomain "github.com/haandol/milo/server/internal/api/features/review/domain"
	"github.com/haandol/milo/server/internal/api/platform"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The titles and texts of Milo's own pull requests.
const (
	// ImprovementTitle is the title of an improvement request's pull request.
	ImprovementTitle = "팩토리 개선 요청"
	// InitializationTitle is the title of a baseline's initialization pull request.
	InitializationTitle = "프로젝트 ADR·하네스 기준선 준비"
	// InitializationNote follows the baseline's summary in its initialization pull request's description.
	InitializationNote = "\n\n관리자가 검토한 초기화 후보입니다. 수동 검토와 병합 뒤 기준선을 채택합니다."
)

// PublishRun publishes a completed code change, or settles its earlier publication. Concurrent calls for one run
// share a single publication. Settling an earlier submission skips the authority check on purpose: it only
// reads the provider and records the remote result, so a revoked user, a paused project or a moved basis can
// still learn what an admitted write did, while every new write is checked again immediately before sending. A
// result recorded already is only read back, changing nothing Milo established for it. A call that found such a
// submission stays a read: if an administrator settles that submission as not applied meanwhile, it answers
// conflict and sends nothing, and the next call publishes after every check.
func (d *Delivery) PublishRun(ctx context.Context, actor *cstore.User, projectID, id string) (*Pull, error) {
	if _, err := d.ctx.Project(ctx, actor.ID, projectID, cstore.Viewer); err != nil {
		return nil, err
	}
	run, err := deliveryrecords.Require[cstore.RunsClass](ctx, d.ctx, "runs", id)
	if err != nil {
		return nil, err
	}
	if err := check(run.Value.ProjectID == projectID, domain.NotFound); err != nil {
		return nil, err
	}
	return d.join(ctx, d.inflight, nil, id, func() (*Pull, error) {
		return d.PublishRunOnce(ctx, actor, projectID, id, false)
	})
}

// PublishRunOnce publishes the change run id, or reads its earlier submission back; with readOnly (see
// SettleRun) it only reads back and never admits a new write.
func (d *Delivery) PublishRunOnce(ctx context.Context, actor *cstore.User, projectID, id string, readOnly bool) (*Pull, error) {
	c := d.ctx
	run, err := deliveryrecords.Require[cstore.RunsClass](ctx, c, "runs", id)
	if err != nil {
		return nil, err
	}
	if err := check(run.Value.ProjectID == projectID && run.Value.Kind == cstore.RunKindChange, domain.NotFound); err != nil {
		return nil, err
	}
	// A run with an earlier submission may only be read back; publish checks every new write itself.
	receipts, err := d.submissions(ctx, projectID, id)
	if err != nil {
		return nil, err
	}
	submitted := len(receipts) > 0
	// A read with nothing left to read back never becomes a publication.
	if err := check(submitted || !readOnly, domain.OutcomeUnknown); err != nil {
		return nil, err
	}
	if !submitted {
		if err := d.guard(ctx, actor, run.Value, true); err != nil {
			return nil, err
		}
	}
	status := run.Value.Status
	publishable := slices.Contains([]cstore.RunStatus{cstore.RunStatusCompleted, cstore.RunStatusFailed, cstore.AwaitingExternal}, status) ||
		(submitted && slices.Contains([]cstore.RunStatus{cstore.RunStatusCancelled, cstore.RunStatusUnknown}, status))
	if err := check(publishable && len(run.Value.Changes) > 0, domain.NotReady); err != nil {
		return nil, err
	}
	// An improvement batch belongs to no request; PublishImprovement publishes it.
	if err := check(run.Value.RequestID != nil, domain.NotFound); err != nil {
		return nil, err
	}
	request, err := deliveryrecords.Require[cstore.WorkRequest](ctx, c, "requests", *run.Value.RequestID)
	if err != nil {
		return nil, err
	}
	about := PublicationRequest{ID: request.Value.ID, Title: request.Value.Title, Body: request.Value.Body}
	pull, err := d.publish(ctx, actor, run, items(member(run.Object, "changes")), PublicationTitle(about.Title, run.Value),
		PublicationBody(about, run.Value, nil),
		// A bootstrap change is never ordinary: business verification passes only with registered checks.
		!reviewdomain.BusinessVerificationPassed(jsjson.MustStringify(run.Object)), run.Value.LogicalKey, "", readOnly)
	if err != nil && sourceport.IsCommitLimitExceeded(err) {
		if refused := d.refusedOverLimits(ctx, id); refused != nil {
			return nil, refused
		}
	}
	return pull, err
}

// refusedOverLimits ends a change run whose publication the provider's commit limits refused: nothing was
// written, so the run does not wait for an outcome. It fails with the reason, keeping its changes and any pull
// request an earlier publication made, and a later publication of the logical change is admitted as before.
func (d *Delivery) refusedOverLimits(ctx context.Context, id string) error {
	c := d.ctx
	var ended []*Run
	err := c.Store.Atomic(ctx, func(ctx context.Context) error {
		ended = nil
		run, err := deliveryrecords.Require[cstore.RunsClass](ctx, c, "runs", id)
		if err != nil {
			return err
		}
		if run.Value.CancelRequested || run.Value.Status == cstore.RunStatusCancelled {
			return nil
		}
		reason := domain.CommitLimitReason
		failed, err := deliveryrecords.Put[cstore.RunsClass](ctx, c, "runs", run.Object.Clone().
			Set("status", string(cstore.RunStatusFailed)).Set("stage", "publication_refused").
			Set("reason", nullText(WithTemplateError(run.Value, &reason))).Set("updatedAt", d.now()), run.Value.Revision)
		if err != nil {
			return err
		}
		if !domain.RunEnded(run.Value.Status) {
			ended = append(ended, failed)
		}
		return nil
	})
	if err != nil {
		return err
	}
	d.observeEnds(ended)
	return nil
}

// PublishImprovement publishes a decided improvement request as one pull request: its final change as one
// commit, a draft unless its evaluation passed with nothing only a person can judge (draftReason). A commit
// already published is not sent again, so a restart continues where the request stopped. A request an
// administrator or Milo ended is published no further; the pull request it made stays as it is. The request is
// presented as that one pull request only: once a person closed or merged it, read right before the commit is
// admitted, nothing more of it is sent, to it or to any other pull request (conflict). A commit admitted earlier
// is only read back. Answers the request's pull request, nil while it has none.
func (d *Delivery) PublishImprovement(ctx context.Context, actor *cstore.User, projectID, runID string) (*Pull, error) {
	c := d.ctx
	run, err := deliveryrecords.Require[cstore.RunsClass](ctx, c, "runs", runID)
	if err != nil {
		return nil, err
	}
	if err := check(run.Value.ProjectID == projectID && factoryloopdomain.IsImprovementRun(run.Value), domain.NotFound); err != nil {
		return nil, err
	}
	if err := check(run.Value.Status == cstore.RunStatusCompleted || run.Value.Status == cstore.RunStatusFailed, domain.NotReady); err != nil {
		return nil, err
	}
	improvement := run.Value.Improvement
	if improvement.Commit != nil && improvement.Ended == nil && (improvement.Published == nil || !*improvement.Published) {
		return d.publishCommit(ctx, actor, run, false)
	}
	pulls, err := deliveryrecords.List[cstore.PullsClass](ctx, c, "pulls", &projectID)
	if err != nil {
		return nil, err
	}
	for _, pull := range pulls {
		if pull.Value.RunID == runID {
			return pull, nil
		}
	}
	return nil, nil
}

// publishCommit publishes the commit of the batch run onto its one pull request — with settleOnly, only reads an
// earlier receipt of exactly that commit back — and then counts it as published.
func (d *Delivery) publishCommit(ctx context.Context, actor *cstore.User, run *Run, settleOnly bool) (*Pull, error) {
	c := d.ctx
	draftReason, _ := run.Value.Improvement.DraftReason.Get()
	pull, err := d.publish(ctx, actor, run, items(deliveryrecords.Member(run.Object, "improvement", "commit")), ImprovementTitle,
		ImprovementBody(run.Value), draftReason != "", run.Value.LogicalKey, "improvement "+run.Value.ID, settleOnly)
	if err != nil {
		return nil, err
	}
	err = c.Store.Atomic(ctx, func(ctx context.Context) error {
		latest, err := deliveryrecords.Require[cstore.RunsClass](ctx, c, "runs", run.Value.ID)
		if err != nil {
			return err
		}
		if published := latest.Value.Improvement.Published; published != nil && *published {
			return nil
		}
		improvement, _ := latest.Object.Object("improvement")
		_, err = deliveryrecords.Put[cstore.RunsClass](ctx, c, "runs",
			latest.Object.Clone().Set("improvement", improvement.Clone().Set("published", true)), latest.Value.Revision)
		return err
	})
	if err != nil {
		return nil, err
	}
	return pull, nil
}

// PublishBaseline publishes the administrator-reviewed baseline revision as a draft initialization PR for manual
// review. Publication never adopts: the baseline waits for the provider-confirmed merge and an explicit adoption.
// A candidate whose own publication may have reached the provider is only read back. Before a new initialization
// PR, every other candidate of the project with such a publication is settled from the provider first, reading
// only: while one stays unclear nothing is sent (outcome_unknown), and a source version whose initialization PR
// is open gets no second one (conflict).
func (d *Delivery) PublishBaseline(ctx context.Context, actor *cstore.User, projectID, id string, revision float64) (*Pull, error) {
	return d.initialization(ctx, actor, projectID, id, revision, false)
}

func (d *Delivery) initialization(ctx context.Context, actor *cstore.User, projectID, id string, revision float64, settleOnly bool) (*Pull, error) {
	c := d.ctx
	if _, err := c.Project(ctx, actor.ID, projectID, cstore.Admin); err != nil {
		return nil, err
	}
	candidate, err := deliveryrecords.Require[cstore.Baseline](ctx, c, "baselines", id)
	if err != nil {
		return nil, err
	}
	if err := check(candidate.Value.ProjectID == projectID, domain.NotFound); err != nil {
		return nil, err
	}
	if err := check(candidate.Value.Revision == revision, domain.Conflict); err != nil {
		return nil, err
	}
	if err := check(candidate.Value.Status == cstore.BaselineStatusCandidate && len(candidate.Value.Changes) > 0, domain.NotReady); err != nil {
		return nil, err
	}
	run, err := deliveryrecords.Require[cstore.RunsClass](ctx, c, "runs", candidate.Value.RunID)
	if err != nil {
		return nil, err
	}
	if !settleOnly {
		receipts, err := d.submissions(ctx, projectID, run.Value.ID)
		if err != nil {
			return nil, err
		}
		if len(receipts) == 0 {
			if err := d.beforeInitialization(ctx, actor, candidate); err != nil {
				return nil, err
			}
		}
	}
	// The artifact kind is review metadata; the provider receives only the file changes.
	var changes []any
	for _, item := range items(member(candidate.Object, "changes")) {
		change := item.(*jsjson.Object).Clone()
		change.Delete("artifact")
		changes = append(changes, change)
	}
	pull, err := d.publish(ctx, actor, run, changes, InitializationTitle, candidate.Value.Summary+InitializationNote,
		true, candidate.Value.ID, "", settleOnly)
	if err != nil {
		return nil, err
	}
	err = c.Write(ctx, actor.ID, projectID, "baseline.publication_recorded", id, func(ctx context.Context) error {
		if _, err := c.Project(ctx, actor.ID, projectID, cstore.Admin); err != nil {
			return err
		}
		current, err := deliveryrecords.Require[cstore.Baseline](ctx, c, "baselines", id)
		if err != nil {
			return err
		}
		if err := check(current.Value.Revision == revision, domain.Conflict); err != nil {
			return err
		}
		_, err = deliveryrecords.Put[cstore.Baseline](ctx, c, "baselines", current.Object.Clone().Set("pullId", pull.Value.ID).
			Set("status", string(cstore.AwaitingMerge)).Set("updatedAt", d.now()), revision)
		return err
	})
	if err != nil {
		return nil, err
	}
	return pull, nil
}

// beforeInitialization holds a new initialization PR of candidate: each other candidate of the project whose
// initialization publication may have reached the provider is settled first by reading only, and an unclear one
// stops the new write with outcome_unknown. Another initialization PR of the same source version that the
// provider still shows open refuses the new one with conflict, so a lost response never becomes a second
// initialization PR of that version.
func (d *Delivery) beforeInitialization(ctx context.Context, actor *cstore.User, candidate *Record[cstore.Baseline]) error {
	c := d.ctx
	projectID := candidate.Value.ProjectID
	baselines, err := deliveryrecords.List[cstore.Baseline](ctx, c, "baselines", &projectID)
	if err != nil {
		return err
	}
	for _, other := range baselines {
		if other.Value.ID == candidate.Value.ID || other.Value.Status != cstore.BaselineStatusCandidate {
			continue
		}
		receipts, err := d.submissions(ctx, projectID, other.Value.RunID)
		if err != nil {
			return err
		}
		if len(receipts) > 0 {
			if _, err := d.SettleBaseline(ctx, actor, projectID, other.Value.ID); err != nil {
				return err
			}
		}
	}
	if baselines, err = deliveryrecords.List[cstore.Baseline](ctx, c, "baselines", &projectID); err != nil {
		return err
	}
	for _, other := range baselines {
		if other.Value.ID == candidate.Value.ID || other.Value.Status != cstore.AwaitingMerge || other.Value.PullID == nil ||
			*other.Value.PullID == "" || other.Value.SourceSHA != candidate.Value.SourceSHA {
			continue
		}
		pull, err := d.Refresh(ctx, actor, projectID, *other.Value.PullID)
		if err != nil {
			return err
		}
		if err := check(pull.Value.Remote.State != cstore.Open, domain.Conflict); err != nil {
			return err
		}
	}
	return nil
}

func fingerprint(run *Run, changes []any, draft bool, branch string) string {
	return platform.Hash(jsjson.Obj("run", run.Value.ID, "source", run.Value.SourceSHA, "changes", changes,
		"draft", draft, "branch", branch))
}

// publish writes changes as the pull request of the logical change logicalKey. One logical change has at most
// one open pull request: an earlier one a later one superseded is never recorded open again, even once a person
// reopens it (see Refresh), and a write while Milo records another one open beside the pull request it updates
// or opens is refused (conflict) before anything is sent. An open one is updated in place on its branch, and
// only while its head is still the one Milo published and the provider, reading that pull request by its id
// right before, still shows it open: one a person closed meanwhile is recorded so, its branch gets nothing, and
// the write goes to a new branch, so a person's pull request opened from that branch is never updated.
// Otherwise the branch is named after the logical change and the number of its finished (merged or closed) pull
// requests: a merged pull request is never reused, and every run of the same delivery shares one branch, so a
// rerun after a lost response finds the earlier remote result instead of opening a second pull request. A
// branch an earlier pull request of the logical change is on, or a person's that a publication ended with its
// improvement batch left, is skipped, and so is the branch of a publication settled as not applied while the
// provider lists any pull request there. An ended improvement batch's own open pull request is never updated by
// a later run, and a new write waits while it or such a person's pull request is open. The branch and the draft
// decision are recorded on the run before each attempt. Once a write of exactly these changes may have reached
// the provider, they stay fixed: reading a lost result back uses the receipt that write was admitted under, even
// if the rule deciding drafts changes later. Different changes of the same run are a new write: they wait while
// an earlier write of the run is still unsettled, and otherwise get their own draft decision and a fresh
// admission check. Any new write also waits while a write of another run of the same logical change, or a Milo
// commit on its pull request, is unsettled; a lost write is settled only by a commit holding exactly the tree it
// intended that no other run's publication produced — below a later head, the single such commit written onto
// the head the write was made onto — and a person's commit read back above that commit stays the pull request's
// head without becoming Milo's. The pull request counts as development-checked only when it is an ordinary one,
// the run's own verification proves its changes and its head is the one Milo wrote. A call that found a write of
// exactly these changes to read back — and every settleOnly call — stays a read: should an administrator settle
// that write as not applied, or restart recovery release it, before it is read, the call answers conflict and
// admits and sends nothing, since none of the checks of a new write ran for it. changes are the file changes as
// their record keeps them; commitLabel, when not empty, follows the run's id in the commit's task id.
func (d *Delivery) publish(ctx context.Context, actor *cstore.User, run *Run, changes []any, title, body string, proposedDraft bool,
	logicalKey, commitLabel string, settleOnly bool) (*Pull, error) {
	c := d.ctx
	project, err := c.Project(ctx, actor.ID, run.Value.ProjectID, cstore.Viewer)
	if err != nil {
		return nil, err
	}
	typedChanges, err := fileChanges(changes)
	if err != nil {
		return nil, err
	}
	receipts, err := d.submissions(ctx, project.ID, run.Value.ID)
	if err != nil {
		return nil, err
	}
	pulls, err := deliveryrecords.List[cstore.PullsClass](ctx, c, "pulls", &project.ID)
	if err != nil {
		return nil, err
	}
	var history []*Pull
	for _, pull := range pulls {
		if pull.Value.LogicalKey == logicalKey {
			history = append(history, pull)
		}
	}
	// An ended batch's open pull request is never the one a later run updates; a new write waits for it.
	endedPulls, err := d.endedBatchPulls(ctx, project.ID, history, run)
	if err != nil {
		return nil, err
	}
	var existing *Pull
	finished := 0
	for _, pull := range history {
		if pull.Value.Remote.State != cstore.Open {
			finished++
		} else if existing == nil && !slices.Contains(endedPulls, pull) {
			existing = pull
		}
	}
	// Publications of the logical change an administrator settled or ended with their improvement batch.
	operations, err := deliveryrecords.List[cstore.Operation](ctx, c, "operations", &project.ID)
	if err != nil {
		return nil, err
	}
	var rewritten []*Operation
	notApplied := map[string]bool{}
	for _, operation := range operations {
		settlement, settled := operation.Value.Settlement.Get()
		intent, intended := operation.Value.Intent.Get()
		if operation.Value.Kind != cstore.Publish || !settled || !intended || intent.LogicalKey != logicalKey {
			continue
		}
		// Those that ended with their improvement batch once a person rewrote the pull request each made: that
		// pull request and its branch stay the person's.
		if settlement.Outcome == cstore.EndedWithBatch {
			rewritten = append(rewritten, operation)
		}
		// Branches of those an administrator settled as not applied, which may now carry a pull request a person
		// opened from Milo's push.
		if settlement.Outcome == cstore.NotApplied {
			notApplied[intent.Branch] = true
		}
	}
	credential, err := d.credential(ctx, project)
	if err != nil {
		return nil, err
	}
	// A new pull request never goes onto a branch an earlier one of the logical change, Milo's or such a
	// person's, is on, nor onto a branch of a publication settled as not applied while the provider lists any
	// pull request there, whoever opened it.
	taken := map[string]bool{}
	for _, pull := range history {
		taken[pull.Value.Remote.Branch] = true
	}
	for _, operation := range rewritten {
		intent, _ := operation.Value.Intent.Get()
		taken[intent.Branch] = true
	}
	branchAt := func(n int) string {
		name := logicalKey
		if n != 0 {
			name += ":" + jsjson.FormatNumber(float64(n))
		}
		return "milo/" + platform.Hash(name)[:32]
	}
	skipped := func(branch string) (bool, error) {
		if taken[branch] {
			return true, nil
		}
		if !notApplied[branch] {
			return false, nil
		}
		listed, err := c.Source.BranchPulls(ctx, project.Connection, credential, branch)
		return len(listed) > 0, err
	}
	next := finished
	for existing == nil {
		skip, err := skipped(branchAt(next))
		if err != nil {
			return nil, err
		}
		if !skip {
			break
		}
		next++
	}
	derivedBranch := branchAt(next)
	if existing != nil {
		derivedBranch = existing.Value.Remote.Branch
	}
	fixedBranch := derivedBranch
	if run.Value.PublicationBranch != nil {
		fixedBranch = *run.Value.PublicationBranch
	}
	// The draft decision a receipt of exactly these changes was admitted under. A run published before its
	// draft decision was kept settles under the decision its receipt was made with.
	candidates := []bool{proposedDraft, !proposedDraft}
	if run.Value.PublicationDraft != nil {
		candidates = []bool{*run.Value.PublicationDraft}
	}
	var admitted *bool
	for _, value := range candidates {
		print := fingerprint(run, changes, value, fixedBranch)
		if slices.ContainsFunc(receipts, func(receipt *Operation) bool { return receipt.Value.Fingerprint == print }) {
			admitted = &value
			break
		}
	}
	settling := admitted != nil
	// A new write never overtakes an earlier one of the same run whose outcome is still unknown.
	if !settling {
		allConfirmed := !slices.ContainsFunc(receipts, func(receipt *Operation) bool {
			return receipt.Value.State != cstore.OperationStateConfirmed
		})
		if err := check(!settleOnly && allConfirmed, domain.OutcomeUnknown); err != nil {
			return nil, err
		}
	}
	// Without a write of these changes that may have reached the provider nothing is fixed yet, so a stale
	// earlier choice, such as the branch of a pull request that has merged since, is derived again.
	branch, draft := derivedBranch, proposedDraft
	if settling {
		branch, draft = fixedBranch, *admitted
	}
	receiptOf := func(print string, confirmed bool) *Operation {
		for _, receipt := range receipts {
			if receipt.Value.Fingerprint == print && (!confirmed || receipt.Value.State == cstore.OperationStateConfirmed) {
				return receipt
			}
		}
		return nil
	}
	// The outcome of exactly these changes is recorded already: asking again only reads the pull request back,
	// so an unchanged diff keeps its judged tier, approvals, review request and tier label, and a head Milo or
	// another run added since is never taken as this run's checked result.
	if settling {
		recorded, err := d.recordedResult(ctx, run, receiptOf(fingerprint(run, changes, draft, branch), false))
		if err != nil {
			return nil, err
		}
		if recorded != nil {
			return d.Refresh(ctx, actor, project.ID, recorded.Value.ID)
		}
	}
	if !settling {
		if err := d.guard(ctx, actor, run.Value, draft); err != nil {
			return nil, err
		}
	}
	improvementRun := factoryloopdomain.IsImprovementRun(run.Value)
	// An improvement batch is presented as its one pull request: once a person closed or merged it, no later
	// commit of the batch is sent, to it or to a new one.
	if improvementRun && !settling {
		values := make([]cstore.PullsClass, len(history))
		for i, pull := range history {
			values[i] = *pull.Value
		}
		presented := factoryloopdomain.BatchPull(run.Value, values)
		if err := check(presented == nil || presented.Remote.State == cstore.Open, domain.Conflict); err != nil {
			return nil, err
		}
	}
	// Before Milo writes onto its open pull request's branch again, that pull request is read by its id. One a
	// person closed meanwhile is recorded so and its branch gets nothing: the write is delivered as a new pull
	// request on a branch of its own, so a person's pull request opened from that branch is never updated. An
	// improvement batch's later commit is not delivered at all then.
	if existing != nil && !settling {
		if existing, err = d.Refresh(ctx, actor, project.ID, existing.Value.ID); err != nil {
			return nil, err
		}
		if existing.Value.Remote.State != cstore.Open {
			if err := check(!improvementRun, domain.Conflict); err != nil {
				return nil, err
			}
			return d.publish(ctx, actor, run, changes, title, body, proposedDraft, logicalKey, commitLabel, settleOnly)
		}
	}
	if !settling && (len(rewritten) > 0 || len(endedPulls) > 0) {
		if err := d.awaitEndedPulls(ctx, actor, project, credential, run, rewritten, endedPulls); err != nil {
			return nil, err
		}
	}
	if run.Value.PublicationBranch == nil || *run.Value.PublicationBranch != branch ||
		run.Value.PublicationDraft == nil || *run.Value.PublicationDraft != draft {
		err := c.Store.Atomic(ctx, func(ctx context.Context) error {
			current, err := deliveryrecords.Require[cstore.RunsClass](ctx, c, "runs", run.Value.ID)
			if err != nil {
				return err
			}
			_, err = deliveryrecords.Put[cstore.RunsClass](ctx, c, "runs", current.Object.Clone().
				Set("publicationBranch", branch).Set("publicationDraft", draft), current.Value.Revision)
			return err
		})
		if err != nil {
			return nil, err
		}
	}
	if existing != nil && !settling {
		published := existing.Value.PublishedHeadSHA
		if err := check(published != nil && existing.Value.Remote.HeadSHA == *published, domain.Conflict); err != nil {
			return nil, err
		}
	}
	print := fingerprint(run, changes, draft, branch)
	key := run.Value.ID + ":" + print
	// The head the provider confirmed for this very write, when it answered before the record was lost.
	var confirmedHead *string
	if confirmed := receiptOf(print, true); confirmed != nil && confirmed.Value.Result != nil && *confirmed.Value.Result != "" {
		result, err := jsjson.Parse(*confirmed.Value.Result)
		if err != nil {
			return nil, err
		}
		if head, ok := deliveryrecords.Member(result, "headSha").(string); ok {
			confirmedHead = &head
		}
	}
	// What this write intends; a write of exactly these changes admitted earlier keeps what it intended then.
	var intentObject *jsjson.Object
	if earlier := receiptOf(print, false); earlier != nil {
		intentObject, _ = member(earlier.Object, "intent").(*jsjson.Object)
	}
	if intentObject == nil {
		var head any
		if existing != nil {
			head = nullText(existing.Value.PublishedHeadSHA)
		}
		intentObject = jsjson.Obj("logicalKey", logicalKey, "branch", branch, "head", head, "base", run.Value.SourceSHA, "changes", changes)
	}
	var intent cstore.WriteIntent
	if err := deliveryrecords.DecodeJSON(intentObject, &intent); err != nil {
		return nil, err
	}
	// Set when the read-back settles this write on a head an earlier write produced.
	unchangedHead := false
	// Set when the read-back finds this write's commit below a later head: the pull request as it is now.
	var observed *cstore.RemotePull
	reconcile := func(ctx context.Context) (*cstore.RemotePull, bool, error) {
		unchangedHead, observed = false, nil
		shown, err := c.Source.FindPull(ctx, target(project), credential, branch)
		if err != nil || shown == nil {
			return nil, false, err
		}
		// Only the pull request this write was made on counts (see OwnPull): a person's pull request on the
		// same branch is never read back into Milo's record, nor does it hide Milo's own open one.
		own, err := d.OwnPull(ctx, project, credential, Write{Kind: cstore.Publish, TargetID: run.Value.ID, Intent: &intent}, shown)
		if err != nil || !own.Mine {
			return nil, false, err
		}
		remote := own.Remote
		// A new pull request is created in the requested draft state by one write, and a finished one no longer
		// changes: a different draft state there is a person's later decision. Converting an existing open pull
		// request is a separate write that may have been lost, so a difference there stays unknown.
		if remote.Draft != draft && remote.State == cstore.Open && existing != nil {
			return nil, false, nil
		}
		source, err := c.Source.Snapshot(ctx, project.Connection, credential, run.Value.SourceSHA)
		if err != nil {
			return nil, false, err
		}
		// Only a commit holding exactly the tree the write intended (the tested base with these changes) is its
		// result; comparing some paths or the pull request's diff would take a person's later commit, such as
		// merging the moved target into the branch, for the head Milo wrote and checked.
		holds := d.holdsTree(project, credential, source, typedChanges)
		// A head Milo recorded for the pull request before this write, which the provider did not confirm as
		// this write's answer, is the result of that earlier write. The lost write settles on it only when that
		// head already holds exactly the tree the write intended, as a Git provider answers an identical
		// candidate with the unchanged head; the head keeps what was established for it and gains no proof.
		var known []string
		if own.Own != nil {
			for _, sha := range own.Own.Value.PublishedHeads {
				if sha != "" {
					known = append(known, sha)
				}
			}
			if head := own.Own.Value.PublishedHeadSHA; head != nil && *head != "" {
				known = append(known, *head)
			}
		}
		if (confirmedHead == nil || remote.HeadSHA != *confirmedHead) && slices.Contains(known, remote.HeadSHA) {
			held, err := holds(ctx, remote.HeadSHA)
			if err != nil || !held {
				return nil, false, err
			}
			unchangedHead = true
			return remote, true, nil
		}
		held, err := holds(ctx, remote.HeadSHA)
		if err != nil {
			return nil, false, err
		}
		if held {
			return remote, true, nil
		}
		// A person may have committed on top of the write before it was read back. Its own commit is then one of
		// the pull request's commits after the tested base and the heads Milo recorded, written onto the head the
		// write was made onto; the pull request as this write left it ends there, and the commits above it stay
		// the person's.
		written, err := d.writtenBelow(ctx, project, credential, remote, append(known, run.Value.SourceSHA), intent.Head, intent.Base, holds)
		if err != nil || written == "" {
			return nil, false, err
		}
		observed = remote
		left := *remote
		left.HeadSHA = written
		return &left, true, nil
	}
	remote, err := projectshandler.Perform(ctx, d.actions, projectshandler.Write[*cstore.RemotePull]{
		Actor:       actor,
		ProjectID:   project.ID,
		Kind:        cstore.Publish,
		Key:         key,
		TargetID:    run.Value.ID,
		Fingerprint: print,
		Intent:      intentObject,
		// A call that set out to read an earlier receipt back stays a read, whatever happened to that receipt
		// since: none of the checks above ran for a new write.
		ReadOnly: settling,
		Guard: func(ctx context.Context) error {
			if err := d.guard(ctx, actor, run.Value, draft); err != nil {
				return err
			}
			if err := d.assertSettled(ctx, project.ID, logicalKey, cstore.Publish, key); err != nil {
				return err
			}
			// One logical change has at most one open pull request: a write that would leave another one open
			// beside the pull request it updates or opens is refused before it is sent.
			current, err := deliveryrecords.List[cstore.PullsClass](ctx, c, "pulls", &project.ID)
			if err != nil {
				return err
			}
			return check(!slices.ContainsFunc(current, func(pull *Pull) bool {
				return pull.Value.LogicalKey == logicalKey && pull.Value.Remote.State == cstore.Open &&
					(existing == nil || pull.Value.ID != existing.Value.ID)
			}), domain.Conflict)
		},
		Mutate: func(ctx context.Context, authorize func(ctx context.Context) error) (*cstore.RemotePull, error) {
			redacted, err := c.Store.Redact(ctx, project.ID, body)
			if err != nil {
				return nil, err
			}
			taskID := run.Value.ID
			if commitLabel != "" {
				taskID += " " + commitLabel
			}
			input := sourceport.PublishInput{TaskID: taskID, Branch: branch, BaseSHA: run.Value.SourceSHA,
				Changes: typedChanges, Title: title, Body: redacted, Draft: draft}
			if existing != nil {
				input.ExpectedHead = existing.Value.PublishedHeadSHA
				input.ExpectedPull = &existing.Value.Remote.RemoteID
			}
			return c.Source.Publish(ctx, project.Connection, credential, input, authorize)
		},
		Reconcile: reconcile,
		Result:    func(remote *cstore.RemotePull) any { return jsonObject(remote) },
	})
	if err != nil {
		return nil, err
	}
	if unchangedHead {
		return d.settledOnUnchanged(ctx, actor, project.ID, run, logicalKey, remote, draft)
	}
	// remote is the pull request as this write left it; a person's later commit read back above it stays the
	// pull request's current head, which Milo neither published nor checked.
	now := remote
	if observed != nil {
		now = observed
	}
	// Development checks count for the published head only when the run's own evidence proves these changes.
	verified := !draft && run.Value.Kind == cstore.RunKindChange && reviewdomain.BusinessVerificationPassed(jsjson.MustStringify(run.Object))
	recordedMerge := false
	var ended []*Run
	var stored *Pull
	err = c.Store.Atomic(ctx, func(ctx context.Context) error {
		ended = nil
		if _, err := c.Project(ctx, actor.ID, project.ID, cstore.Viewer); err != nil {
			return err
		}
		pulls, err := deliveryrecords.List[cstore.PullsClass](ctx, c, "pulls", &project.ID)
		if err != nil {
			return err
		}
		var current *Pull
		for _, pull := range pulls {
			if pull.Value.LogicalKey == logicalKey && pull.Value.Remote.RemoteID == remote.RemoteID {
				current = pull
				break
			}
		}
		recordedMerge = now.State == cstore.RemotePullStateMerged && (current == nil || current.Value.Remote.State != cstore.RemotePullStateMerged)
		if err := check(!slices.ContainsFunc(pulls, func(pull *Pull) bool {
			return pull.Value.LogicalKey == logicalKey && pull.Value.Remote.State == cstore.Open && pull.Value.Remote.RemoteID != remote.RemoteID
		}), domain.Conflict); err != nil {
			return err
		}
		var next *jsjson.Object
		var expected float64
		var heads []string
		if current != nil {
			next, expected = current.Object.Clone(), current.Value.Revision
			heads = current.Value.PublishedHeads
			if heads == nil && current.Value.PublishedHeadSHA != nil && *current.Value.PublishedHeadSHA != "" {
				heads = []string{*current.Value.PublishedHeadSHA}
			}
		} else {
			entity, err := c.Entity(project.ID, "")
			if err != nil {
				return err
			}
			next = entity.Object()
		}
		var tested, proved any
		if verified {
			tested = remote.HeadSHA
		}
		if run.Value.Kind == cstore.RunKindChange {
			// The run's scenario results were produced for exactly this published change.
			proved = remote.HeadSHA
		}
		mergeState := cstore.NotRequested
		if now.State == cstore.RemotePullStateMerged {
			mergeState = cstore.PullMergeStateMerged
		}
		next.Set("runId", run.Value.ID).Set("logicalKey", logicalKey).Set("remote", jsonObject(now)).
			Set("testedHeadSha", tested).Set("publishedHeadSha", remote.HeadSHA).
			Set("publishedHeads", deliveryrecords.StringValues(deliveryrecords.Unique(append(slices.Clone(heads), remote.HeadSHA)))).
			Set("developmentPassed", verified && now.HeadSHA == remote.HeadSHA).
			Set("provedHeadSha", proved).
			// A new head needs its own reviewer request and approval count.
			Set("reviewRequest", nil).Set("approvals", nil).
			// A new diff is reviewed again; the human floor stays while the pull request is open.
			Set("tierJudgment", nil).Set("tierBasis", nil).
			Set("tierFloor", orNullMember(objectOf(current), "tierFloor")).
			Set("tierLabel", orNullMember(objectOf(current), "tierLabel")).
			Set("tierComment", orNullMember(objectOf(current), "tierComment")).
			Set("mergeState", string(mergeState)).Set("mergeReasons", []any{}).Set("updatedAt", d.now())
		if stored, err = deliveryrecords.Put[cstore.PullsClass](ctx, c, "pulls", next, expected); err != nil {
			return err
		}
		latest, err := deliveryrecords.Require[cstore.RunsClass](ctx, c, "runs", run.Value.ID)
		if err != nil {
			return err
		}
		if err := d.recordDelivered(ctx, latest, stored.Value.ID, draft, &ended, nil); err != nil {
			return err
		}
		return c.Store.Audit(ctx, project.ID, actor.ID, "publication.recorded", stored.Value.ID, d.now())
	})
	if err != nil {
		return nil, err
	}
	d.observeEnds(ended)
	if recordedMerge {
		d.merged(ctx, stored, true)
	}
	// The new diff has no review tier yet, so the tier label of the previous one must not stay on it.
	d.releaseTierLabel(ctx, actor, stored)
	return deliveryrecords.Require[cstore.PullsClass](ctx, c, "pulls", stored.Value.ID)
}

// writtenBelow is the commit a lost write made onto head (nil for a new branch, which is written onto base)
// below the current head of remote, as a read-back settles it: the single commit Below establishes as the
// write's own. Empty otherwise, so a commit is never guessed.
func (d *Delivery) writtenBelow(ctx context.Context, project *cstore.Project, credential sourceport.Credential, remote *cstore.RemotePull,
	below []string, head *string, base string, holds holds) (string, error) {
	shown, err := d.Below(ctx, project, credential, remote, below, head, base, holds)
	if err != nil || shown.Shows != ShowsCommit {
		return "", err
	}
	return shown.SHA, nil
}

// BelowResult is what a pull request's commits above the heads Milo recorded show of a lost write; see
// Delivery.Below. With commit, SHA is the single commit that is the write's own.
type BelowResult struct {
	Shows Shows
	SHA   string
}

// Below is what the commits of remote above below (the tested base and the heads Milo recorded), as the
// provider lists them, show of a lost write made onto head (nil for a new branch, written onto base) whose
// exact tree holds recognises. Only a commit written onto the head the write was made onto can be the write's
// own: its first parent is that head, or Milo's own merge of the write's base into that head, as CodeCommit
// writes onto a branch that lacks the base — as far as the provider names parents. So a person's commits
// stacked above it, or a person's commit that returns to the same tree, are never taken for it, however many
// there are. A complete list is read whole, every such commit by its tree, so only the provider's own listing
// limit leaves the write's commit unread.
//
//   - commit: the list is complete and exactly one of them holds the tree.
//   - none: the list is complete and none of them holds the tree.
//   - unidentified: the list is complete and more than one of them holds the tree, so the write's own cannot be
//     singled out.
//   - unreached: the provider listed the commits only in part, its listing limit cutting them short, so the
//     write's own may lie past what it listed; no tree is read.
//   - unreadable: the pull request moved while it was read.
func (d *Delivery) Below(ctx context.Context, project *cstore.Project, credential sourceport.Credential, remote *cstore.RemotePull,
	below []string, head *string, base string, holds holds) (BelowResult, error) {
	state, err := d.ctx.Source.ReviewState(ctx, project.Connection, credential, remote, below)
	if err != nil {
		return BelowResult{}, err
	}
	if state.HeadSHA != remote.HeadSHA {
		return BelowResult{Shows: ShowsUnreadable}, nil
	}
	if !state.Complete {
		return BelowResult{Shows: ShowsUnreached}, nil
	}
	// The commits by sha, each at its first place with its last listing, as a Map keeps them.
	var order []string
	listed := map[string]sourceport.PullCommit{}
	for _, commit := range state.Commits {
		if _, ok := listed[commit.SHA]; !ok {
			order = append(order, commit.SHA)
		}
		listed[commit.SHA] = commit
	}
	onto := base
	if head != nil {
		onto = *head
	}
	baseMerge := func(sha string) bool {
		commit, ok := listed[sha]
		parents := commit.Parents
		return ok && parents != nil && len(parents) == 2 && slices.Contains(parents, onto) && slices.Contains(parents, base)
	}
	found := ""
	for _, sha := range order {
		commit := listed[sha]
		if sha == remote.HeadSHA || slices.Contains(below, sha) {
			continue
		}
		if commit.Parents != nil && !(len(commit.Parents) > 0 && (commit.Parents[0] == onto || (commit.Parents[0] != "" && baseMerge(commit.Parents[0])))) {
			continue
		}
		held, err := holds(ctx, sha)
		if err != nil {
			return BelowResult{}, err
		}
		if !held {
			continue
		}
		if found != "" {
			return BelowResult{Shows: ShowsUnidentified}, nil
		}
		found = sha
	}
	if found != "" {
		return BelowResult{Shows: ShowsCommit, SHA: found}, nil
	}
	return BelowResult{Shows: ShowsNone}, nil
}
