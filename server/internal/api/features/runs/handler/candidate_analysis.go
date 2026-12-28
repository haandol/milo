package runshandler

import (
	"context"
	"slices"

	requestsdomain "github.com/haandol/milo/server/internal/api/features/requests/domain"
	requestshandler "github.com/haandol/milo/server/internal/api/features/requests/handler"
	runsdomain "github.com/haandol/milo/server/internal/api/features/runs/domain"
	ticketshandler "github.com/haandol/milo/server/internal/api/features/tickets/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/improvement"
	"github.com/haandol/milo/server/internal/domain/ticket"
	"github.com/haandol/milo/server/internal/domain/workscope"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The uncertainties an analysis records of what the control service could not confirm. A ticket request's
// review takes the ones that are Milo's own causes (see ticket.MiloCause) as no question for the requester.
const (
	fixedInputsChanged     = ticket.FixedInputsChanged
	evidenceUnverified     = ticket.EvidenceUnverified
	importanceUnknown      = ticket.ImportanceUnknown
	contractUnevidenced    = ticket.ContractUnevidenced
	affectedPathUnverified = ticket.AffectedPathUnverified
	requiredScenariosLost  = "이전 반복의 필수 업무 시나리오·입력·기대 결과·검사를 보존해야 합니다."
)

// requestStates are the states an analysed request takes by the analysis's kind; any other kind needs a
// decision.
var requestStates = map[string]cstore.WorkRequestState{"bug": cstore.Ready, "no_change": cstore.WorkRequestStateNoChange,
	"clarification": cstore.NeedsClarification}

// acceptAnalysis records an analysis candidate on its fixed request revision and answers the request's id. The
// candidate's classification is a claim the control service checks against the fixed source, baseline,
// business model and request text:
//
//   - A declared contract change is never a repair or "no change": bug and no_change with contractChanges
//     become contract_change, as do bug and no_change whose scope cites a rule, step, handoff or example only
//     the request states.
//   - bug additionally needs accepted contract evidence and a discrepancy whose expected result is a scenario
//     outcome and whose actual behavior is quoted from an affected file; bug and no_change need every affected
//     path in the fixed source.
//   - A scenario a discrepancy restores, or one on a rule or handoff only the request states, is changed
//     behavior: marking it as preserved is an uncertainty.
//   - A request that also needs repositories outside the connected project becomes a question about how the
//     work is divided, for each of them.
//   - Changed fixed inputs, unverifiable evidence, unknown importance, scope problems and dropped required
//     scenarios become named uncertainties; any uncertainty demotes the result to clarification, which always
//     carries at least one question.
//   - The analysis of a ticket request is its ticket's review. For a content without a review record the
//     control service decides the verdict and records it: an intent or goal the ticket does not state becomes a
//     question, and any question fails the review. Milo's own causes (see ticket.MiloCause) are no question:
//     a review, or an analysis of a passed content, that leaves only them open is refused with
//     domain.ModelOutputRejected naming them, nothing is recorded and it is tried again within the request's
//     limits; beside a question the requester answers, they stay in the analysis but not in the verdict. A review report that is missing or contradicts itself is
//     refused with domain.ModelOutputRejected and nothing is recorded. A content reviewed already keeps its record, a
//     pass fixing the scenarios this analysis must keep and a failure its questions. A pass releases the hold
//     that taking Milo's ticket review label off put on the ticket's earlier revisions.
//
// The request then becomes ready (bug), no_change, needs_clarification or needs_decision, and ready when its
// decisions are already approved for this analysis; a valid split makes it the parent of its subtasks. A
// request cancelled or a run whose cancellation was requested while the analysis ran is refused with
// cancelled and keeps its state. The writes are the caller's transaction's.
func (r *CandidateResults) acceptAnalysis(ctx context.Context, run *entry[cstore.RunsClass], candidate *jsjson.Object,
	snapshot rt.RuntimeSnapshot) (string, error) {
	c := r.ctx
	if err := check(run.value.RequestID != nil && *run.value.RequestID != "" && run.value.BaselineID != nil && *run.value.BaselineID != "",
		domain.NotReady); err != nil {
		return "", err
	}
	request, err := requireEntry[cstore.WorkRequest](ctx, c, "requests", *run.value.RequestID)
	if err != nil {
		return "", err
	}
	// A ticket closed while the analysis ran stays closed; the result is not recorded.
	if err := check(request.value.State != cstore.WorkRequestStateCancelled && !run.value.CancelRequested, domain.Cancelled); err != nil {
		return "", err
	}
	project, err := requireEntry[cstore.Project](ctx, c, "projects", run.value.ProjectID)
	if err != nil {
		return "", err
	}
	base, err := requireEntry[cstore.Baseline](ctx, c, "baselines", *run.value.BaselineID)
	if err != nil {
		return "", err
	}
	var ontology *entry[cstore.Ontology]
	if project.value.OntologyEnabled && run.value.OntologyID != nil && *run.value.OntologyID != "" {
		if ontology, err = getEntry[cstore.Ontology](ctx, c, "ontologies", *run.value.OntologyID); err != nil {
			return "", err
		}
	}
	// What the analysis reports for a ticket's review goes to the review record, never into the analysis.
	claimed, _ := member(candidate, "analysis").(*jsjson.Object)
	reported, _ := typed[*rt.TicketReviewOutput](member(claimed, "ticketReview"))
	analysis := claimed.Clone()
	analysis.Delete("ticketReview")
	var ontologyRevision any
	if ontology != nil {
		ontologyRevision = ontology.value.Revision
	}
	analysis.Set("uncertainties", nil).Set("baselineId", *run.value.BaselineID).Set("sourceSha", run.value.SourceSHA).
		Set("ontologyId", member(run.object, "ontologyId")).Set("requestRevision", request.value.Revision).
		Set("baselineRevision", base.value.Revision).Set("ontologyRevision", ontologyRevision).
		Set("requestSourceRevision", field(request.object, "source", "revision"))
	uncertainties := []string{}
	for _, item := range items(member(claimed, "uncertainties")) {
		uncertainties = append(uncertainties, textOf(item))
	}
	kind := func() string { return textOf(member(analysis, "kind")) }
	repairOrNone := func() bool { return kind() == "bug" || kind() == "no_change" }
	if jsjson.Truthy(member(analysis, "contractChanges")) && repairOrNone() {
		analysis.Set("kind", "contract_change")
	}
	current, err := r.fixedInputsCurrent(ctx, run, request, project, base, ontology, snapshot)
	if err != nil {
		return "", err
	}
	if !current {
		uncertainties = append(uncertainties, fixedInputsChanged)
	}
	evidence, _ := typed[[]cstore.Evidence](member(analysis, "evidence"))
	if !workscope.ValidEvidence(evidence, snapshot) {
		uncertainties = append(uncertainties, evidenceUnverified)
	}
	if member(analysis, "importance") == "unknown" {
		uncertainties = append(uncertainties, importanceUnknown)
	}
	scope, _ := typed[*cstore.WorkScope](member(analysis, "workScope"))
	var adopted *cstore.Ontology
	if ontology != nil {
		adopted = ontology.value
	}
	var affectedPaths []string
	for _, path := range items(member(analysis, "affectedPaths")) {
		affectedPaths = append(affectedPaths, textOf(path))
	}
	statementOf := request.object
	if snapshot, ok := member(run.object, "requestSnapshot").(*jsjson.Object); ok {
		statementOf = snapshot
	}
	statement := requestsdomain.RequestStatement(textOf(member(statementOf, "title")), textOf(member(statementOf, "body")))
	uncertainties = append(uncertainties, workscope.Problems(scope, workscope.Context{
		Snapshot: snapshot, BaselineID: *run.value.BaselineID, OntologyEnabled: project.value.OntologyEnabled, Ontology: adopted,
		AffectedPaths: affectedPaths, Importance: cstore.Importance(textOf(member(analysis, "importance"))),
		Checks: run.value.Profile.Checks, Statement: &statement,
	})...)
	// A rule that only the request states has no implemented contract yet; it needs a confirmed decision.
	if len(workscope.StatedElementIDs(scope)) > 0 && repairOrNone() {
		analysis.Set("kind", "contract_change").Set("contractChanges", true)
	}
	if kind() == "bug" && !workscope.HasAcceptedContractEvidence(evidence, snapshot) {
		uncertainties = append(uncertainties, contractUnevidenced)
	}
	typedAnalysis := func() cstore.Analysis {
		analysis.Set("uncertainties", stringList(uncertainties))
		value, _ := typed[cstore.Analysis](analysis)
		return value
	}
	if kind() == "bug" {
		uncertainties = append(uncertainties, workscope.BugDiscrepancyProblems(typedAnalysis(), snapshot)...)
	}
	// The behavior a bug fix restores or a contract change creates is changed behavior, whatever the model marked.
	uncertainties = append(uncertainties, workscope.PreservedChangeProblems(typedAnalysis())...)
	if kind() != "feature" && kind() != "contract_change" {
		for _, path := range affectedPaths {
			if !slices.ContainsFunc(snapshot.Files, func(file rt.RuntimeSnapshotFile) bool { return file.Path == path }) {
				uncertainties = append(uncertainties, affectedPathUnverified+path)
			}
		}
	}
	for _, repository := range items(member(analysis, "otherRepositories")) {
		uncertainties = append(uncertainties, runsdomain.OtherRepositoryQuestion(textOf(repository)))
	}
	// A ticket request's analysis is its ticket's review. A content with no record yet is reviewed now: a report
	// that is missing or contradicts itself is a malformed answer, refused with nothing recorded and tried again;
	// the intent and goal a readable report says the ticket lacks become questions. One reviewed already keeps its
	// record: a pass fixes the success conditions this analysis must keep, a failure keeps its questions.
	needsReview := ticketshandler.NeedsTicketReview(c, request.value)
	var recorded *cstore.TicketReview
	if needsReview {
		if recorded, err = ticketshandler.TicketReviewOf(ctx, c, request.value); err != nil {
			return "", err
		}
	}
	if needsReview && recorded == nil && !ticket.ReportReadable(reported) {
		return "", &domain.ModelOutputRejected{}
	}
	var scenarios []cstore.BusinessScenario
	if scope != nil {
		scenarios = scope.Scenarios
	}
	reviewing := needsReview && recorded == nil
	var reviewedItems cstore.TicketReviewItems
	var missing []cstore.TicketReviewRequiredItem
	switch {
	case reviewing:
		reviewedItems, missing = ticket.ReviewItems(reported)
		for _, key := range missing {
			uncertainties = append(uncertainties, ticket.MissingQuestions[key])
		}
	case recorded != nil && recorded.Status == cstore.TicketTicketReviewStatusPassed:
		redact, err := c.Store.Redactor(ctx, request.value.ProjectID)
		if err != nil {
			return "", err
		}
		shown := ticketshandler.RedactedReview(redact, ticket.PayloadRecord{Items: recorded.Items, Scenarios: ticket.ReviewScenarios(scenarios),
			Missing: []cstore.TicketReviewRequiredItem{}, Questions: []string{}})
		if !ticket.ScenariosKept(recorded.Scenarios, shown.Scenarios) {
			uncertainties = append(uncertainties, runsdomain.FixedScenariosChanged)
		}
	case recorded != nil:
		uncertainties = append(uncertainties, recorded.Questions...)
	}
	uncertainties = unique(uncertainties)
	if !improvement.ScenariosPreserved(run.value.RequiredScenarios, scenarios) {
		uncertainties = append(uncertainties, requiredScenariosLost)
	}
	if len(uncertainties) > 0 {
		analysis.Set("kind", string(cstore.Clarification))
	}
	if kind() == string(cstore.Clarification) && len(uncertainties) == 0 {
		uncertainties = append(uncertainties, runsdomain.UnstatedQuestion)
	}
	// What only Milo can resolve is never the requester's verdict: a ticket request's analysis that leaves nothing
	// else open records nothing and is tried again.
	asked := uncertainties
	if needsReview {
		var causes []string
		asked, causes = ticket.SplitCauses(uncertainties)
		if len(causes) > 0 && len(asked) == 0 {
			return "", &domain.ModelOutputRejected{Unverified: causes}
		}
	}
	analysis.Set("uncertainties", stringList(uncertainties))
	// The verdict is the control service's, drawn from the accepted analysis; a failure's questions are answered
	// by editing the ticket.
	if reviewing {
		status, questions := ticket.Verdict(missing, cstore.RequestKind(kind()), asked)
		if _, err := ticketshandler.RecordTicketReview(ctx, c, request.value, run.value.ID, ticket.Shown{Status: status, Items: reviewedItems,
			Scenarios: ticket.ReviewScenarios(scenarios), Missing: missing, Questions: questions}); err != nil {
			return "", err
		}
		// A pass after a person took Milo's label off continues the same logical request from this revision: the
		// earlier revisions it replaced no longer wait for it. A failure keeps them waiting until an edit passes.
		if status == cstore.TicketTicketReviewStatusPassed {
			if err := ticketshandler.ReleaseReviewHold(ctx, c, request.value, run.value.ActorID); err != nil {
				return "", err
			}
		}
	}
	state, ok := requestStates[kind()]
	if !ok {
		state = cstore.NeedsDecision
	}
	analyzed, err := putEntry[cstore.WorkRequest](ctx, c, "requests", request.object.Clone().Set("analysis", analysis).
		Set("state", string(state)).Set("updatedAt", c.Now()), request.value.Revision)
	if err != nil {
		return "", err
	}
	settled := analyzed
	if analyzed.value.State == cstore.NeedsDecision {
		ready, err := r.approvals.RequestDecisionsReady(ctx, analyzed.value, analyzed.object)
		if err != nil {
			return "", err
		}
		if ready {
			if settled, err = putEntry[cstore.WorkRequest](ctx, c, "requests", analyzed.object.Clone().Set("state", string(cstore.Ready)),
				analyzed.value.Revision); err != nil {
				return "", err
			}
		}
	}
	// A valid split turns the request into the parent of its subtasks, which carry the work from here on.
	final, _ := typed[cstore.Analysis](analysis)
	split, err := requestshandler.Decompose(ctx, c, requestshandler.Request{Value: settled.value, Object: settled.object}, &final)
	if err != nil {
		return "", err
	}
	if split {
		if _, err := c.Store.Put(ctx, "requests", jsjson.MustStringify(settled.object.Clone().Set("state", string(cstore.Split)).
			Set("updatedAt", c.Now())), int64(settled.value.Revision)); err != nil {
			return "", err
		}
	}
	return request.value.ID, nil
}

// fixedInputsCurrent reports whether what an analysis was fixed on is still current: the request and baseline
// of the run's project, the project's adopted baseline at the run's source version, a complete snapshot of that
// version, the run's basis, and the ontology the project's setting gives the baseline. Each is read only once
// the ones before it hold.
func (r *CandidateResults) fixedInputsCurrent(ctx context.Context, run *entry[cstore.RunsClass], request *entry[cstore.WorkRequest],
	project *entry[cstore.Project], base *entry[cstore.Baseline], ontology *entry[cstore.Ontology], snapshot rt.RuntimeSnapshot) (bool, error) {
	if request.value.ProjectID != run.value.ProjectID || !js.StrictEqual(member(project.object, "baselineId"), base.value.ID) ||
		base.value.ProjectID != run.value.ProjectID || base.value.Status != cstore.BaselineStatusAdopted ||
		!js.StrictEqual(member(base.object, "adoptedSha"), run.value.SourceSHA) || snapshot.SHA != run.value.SourceSHA || !snapshot.Complete {
		return false, nil
	}
	basis, err := r.ctx.Basis(ctx, project.value, request.object)
	if err != nil {
		return false, err
	}
	if run.value.Basis != basis {
		return false, nil
	}
	if project.value.OntologyEnabled {
		if !js.StrictEqual(member(base.object, "ontologyId"), member(run.object, "ontologyId")) {
			return false, nil
		}
	} else if member(run.object, "ontologyId") != nil {
		return false, nil
	}
	return ontology == nil || ontology.value.ProjectID == run.value.ProjectID, nil
}

// acceptDecision records a decision run's answer as a proposed decision of its request and answers its id.
// The run's actor must still own the request's work on an active project; the request must be the project's
// and not cancelled (not_ready); the run's basis, adopted baseline and source version must still be the
// request's analysis's, and the run not stopped (conflict). The decision's scope becomes its contract (see
// requestshandler.DecisionContract): one decision per owner path of the request, which keeps every criterion it
// recorded; a new owner or branch owns no baselined path; owners asking the same question at the same boundary
// are one path or one's branch. Prerequisites are distinct decisions of the project that form no cycle, and
// adoption references are fingerprinted, earlier ones kept. A decision whose fields stay the same is kept as it
// is; a changed one is proposed again, invalidating its dependents, and the request waits for a decision. A
// redraft is recorded on the returned decision it was admitted for, which keeps the opinion it was returned with
// and is proposed again even when nothing else changed; a decision approved, revised or returned again since then
// is not overwritten (conflict). The writes are the caller's transaction's.
func (r *CandidateResults) acceptDecision(ctx context.Context, run *entry[cstore.RunsClass], candidate *jsjson.Object,
	project *cstore.Project) (string, error) {
	c := r.ctx
	if err := check(run.value.RequestID != nil && *run.value.RequestID != "", domain.NotReady); err != nil {
		return "", err
	}
	request, err := requireEntry[cstore.WorkRequest](ctx, c, "requests", *run.value.RequestID)
	if err != nil {
		return "", err
	}
	actor, err := c.User(ctx, run.value.ActorID)
	if err != nil {
		return "", err
	}
	if _, err := c.OwnRequest(ctx, actor.ID, request.value); err != nil {
		return "", err
	}
	if err := c.Active(project); err != nil {
		return "", err
	}
	var base *entry[cstore.Baseline]
	if project.BaselineID != nil && *project.BaselineID != "" {
		if base, err = getEntry[cstore.Baseline](ctx, c, "baselines", *project.BaselineID); err != nil {
			return "", err
		}
	}
	if err := check(request.value.ProjectID == project.ID && request.value.State != cstore.WorkRequestStateCancelled, domain.NotReady); err != nil {
		return "", err
	}
	basis, err := c.Basis(ctx, project, request.object)
	if err != nil {
		return "", err
	}
	analysis := member(request.object, "analysis")
	if err := check(run.value.Basis == basis && base != nil && base.value.Status == cstore.BaselineStatusAdopted &&
		js.StrictEqual(member(run.object, "baselineId"), base.value.ID) && js.StrictEqual(member(base.object, "adoptedSha"), run.value.SourceSHA) &&
		js.StrictEqual(field(analysis, "baselineId"), base.value.ID) && js.StrictEqual(field(analysis, "sourceSha"), run.value.SourceSHA) &&
		!run.value.CancelRequested, domain.Conflict); err != nil {
		return "", err
	}
	contract, err := requestshandler.DecisionContract(request.object, member(candidate, "scope"))
	if err != nil {
		return "", err
	}
	stored, err := c.Store.List(ctx, "decisions", &project.ID)
	if err != nil {
		return "", err
	}
	var owners []*entry[cstore.Decision]
	var returned *entry[cstore.Decision]
	for _, raw := range stored {
		decision, err := parseEntry[cstore.Decision]("decisions", raw)
		if err != nil {
			return "", err
		}
		if run.value.Redraft != nil && decision.value.ID == run.value.Redraft.DecisionID {
			// The opinion may ask for another owner, so the returned decision itself never conflicts with its redraft.
			returned = decision
		} else if jsjson.Truthy(member(decision.object, "scope")) {
			owners = append(owners, decision)
		}
	}
	owner := contract.Scope.Owner
	var matches []*entry[cstore.Decision]
	for _, item := range owners {
		if item.value.RequestID == request.value.ID && item.value.Scope.Owner.Path == owner.Path {
			matches = append(matches, item)
		}
	}
	if run.value.Redraft != nil {
		if err := check(returned != nil && requestshandler.Redrafts(run.value, returned.value) && len(matches) == 0,
			domain.Conflict); err != nil {
			return "", err
		}
		matches = append(matches, returned)
	}
	if err := check(len(matches) <= 1, domain.Conflict); err != nil {
		return "", err
	}
	var existing *entry[cstore.Decision]
	if len(matches) == 1 {
		existing = matches[0]
		if err := requestshandler.AssertPreservedDecisionCriteria(requestshandler.Decision{Value: existing.value, Object: existing.object},
			contract); err != nil {
			return "", err
		}
	}
	if owner.Mode == cstore.New || owner.Mode == cstore.Branch {
		if err := check(!slices.ContainsFunc(base.value.Coverage, func(entry cstore.Coverage) bool { return entry.Path == owner.Path }),
			domain.Conflict); err != nil {
			return "", err
		}
	}
	for _, other := range owners {
		previous := other.value.Scope.Owner
		sameQuestion := previous.Question == owner.Question && previous.Boundary == owner.Boundary
		if previous.Path == owner.Path {
			if err := check(sameQuestion, domain.Conflict); err != nil {
				return "", err
			}
		} else if sameQuestion {
			branches := owner.Mode == cstore.Branch && owner.Rationale != nil && *owner.Rationale != "" &&
				(sameText(owner.BranchOf, &previous.Path) || (previous.Mode == cstore.Branch && sameText(owner.BranchOf, previous.BranchOf)))
			if err := check(branches || (previous.Mode == cstore.Branch && sameText(previous.BranchOf, &owner.Path)), domain.Conflict); err != nil {
				return "", err
			}
		}
	}
	prerequisites := []string{}
	for _, id := range items(member(candidate, "prerequisites")) {
		prerequisites = append(prerequisites, textOf(id))
	}
	if err := check(len(unique(prerequisites)) == len(prerequisites), domain.InvalidInput); err != nil {
		return "", err
	}
	id := ""
	if existing != nil {
		id = existing.value.ID
	} else {
		entity, err := c.Entity(run.value.ProjectID, "")
		if err != nil {
			return "", err
		}
		id = entity.ID
	}
	if err := r.approvals.AssertAcyclicDecision(ctx, project.ID, id, prerequisites); err != nil {
		return "", err
	}
	for _, depID := range prerequisites {
		dep, err := requireEntry[cstore.Decision](ctx, c, "decisions", depID)
		if err != nil {
			return "", err
		}
		if err := check(dep.value.ProjectID == project.ID, domain.InvalidInput); err != nil {
			return "", err
		}
	}
	adoptions := newOrderedValues()
	if existing != nil {
		for _, ref := range items(member(existing.object, "adoptionPrerequisites")) {
			adoptions.set(textOf(field(ref, "kind"))+":"+textOf(field(ref, "id")), ref)
		}
	}
	var refs []requestshandler.AdoptionReference
	for _, ref := range items(member(candidate, "adoptionPrerequisites")) {
		revision, _ := field(ref, "revision").(float64)
		refs = append(refs, requestshandler.AdoptionReference{Kind: cstore.DecisionAdoptionPrerequisiteKind(textOf(field(ref, "kind"))),
			ID: textOf(field(ref, "id")), Revision: revision, Impact: textOf(field(ref, "impact"))})
	}
	fingerprinted, err := requestshandler.DecisionAdoptions(ctx, c, project.ID, refs)
	if err != nil {
		return "", err
	}
	for _, ref := range fingerprinted {
		adoptions.set(string(ref.Kind)+":"+ref.ID, requestshandler.AdoptionPrerequisiteObject(ref))
	}
	body, err := requestshandler.PreserveDecisionCriteria(textOf(member(candidate, "body")), contract)
	if err != nil {
		return "", err
	}
	recorded := contract.Recorded()
	fields := jsjson.Obj("requestId", request.value.ID, "title", member(candidate, "title"), "body", body,
		"verification", member(candidate, "verification"), "prerequisites", stringList(prerequisites), "basis", run.value.Basis)
	for _, key := range recorded.Keys() {
		value, _ := recorded.Get(key)
		fields.Set(key, value)
	}
	fields.Set("adoptionPrerequisites", adoptions.values)
	if existing != nil && returned == nil && !slices.ContainsFunc(fields.Keys(), func(key string) bool {
		value, _ := fields.Get(key)
		return platform.Hash(value) != platform.Hash(orNull(member(existing.object, key)))
	}) {
		return existing.value.ID, nil
	}
	var start *jsjson.Object
	expected := 0.0
	if existing != nil {
		start, expected = existing.object.Clone(), existing.value.Revision
	} else {
		entity, err := c.Entity(run.value.ProjectID, id)
		if err != nil {
			return "", err
		}
		start = entity.Object()
	}
	for _, key := range fields.Keys() {
		value, _ := fields.Get(key)
		start.Set(key, value)
	}
	decision, err := putEntry[cstore.Decision](ctx, c, "decisions", start.Set("status", string(cstore.DecisionStatusProposed)).
		Set("approvedBy", nil).Set("approvedPrerequisites", []any{}).Set("updatedAt", c.Now()), expected)
	if err != nil {
		return "", err
	}
	if existing != nil {
		if err := r.approvals.InvalidateDependents(ctx, project.ID, id, run.value.ID); err != nil {
			return "", err
		}
	}
	current, err := requireEntry[cstore.WorkRequest](ctx, c, "requests", request.value.ID)
	if err != nil {
		return "", err
	}
	if _, err := c.Store.Put(ctx, "requests", jsjson.MustStringify(current.object.Clone().
		Set("decisionIds", stringList(unique(append(slices.Clone(current.value.DecisionIDS), decision.value.ID)))).
		Set("state", string(cstore.NeedsDecision)).Set("updatedAt", c.Now())), int64(current.value.Revision)); err != nil {
		return "", err
	}
	return decision.value.ID, nil
}

// sameText reports whether two optional texts are equal as JavaScript's === judges them.
func sameText(a, b *string) bool {
	if a == nil || b == nil {
		return a == nil && b == nil
	}
	return *a == *b
}

// orderedValues is a JavaScript Map of JSON values by key: setting a key again keeps its place.
type orderedValues struct {
	index  map[string]int
	values []any
}

func newOrderedValues() *orderedValues {
	return &orderedValues{index: map[string]int{}, values: []any{}}
}

func (m *orderedValues) set(key string, value any) {
	if at, ok := m.index[key]; ok {
		m.values[at] = value
		return
	}
	m.index[key] = len(m.values)
	m.values = append(m.values, value)
}
