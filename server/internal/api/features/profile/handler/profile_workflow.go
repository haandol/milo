package profilehandler

import (
	"context"
	"encoding/json"
	"slices"

	profiledomain "github.com/haandol/milo/server/internal/api/features/profile/domain"
	"github.com/haandol/milo/server/internal/api/platform"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/workscope"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// recordFields are the fields a stored profile has of its own, which a new candidate gets anew.
var recordFields = []string{"id", "projectId", "revision", "createdAt", "updatedAt", "validated", "compatible", "evolutionId"}

// ProfileContent is a stored profile's content, in its key order, without the record fields a new candidate
// gets of its own: identity, revision, times, validation and the evolution that produced it.
func ProfileContent(profile *jsjson.Object) *jsjson.Object {
	content := profile.Clone()
	for _, key := range recordFields {
		content.Delete(key)
	}
	return content
}

// ExtensionsRefusedReason is why a profile that references extensions is refused: this installation has no
// path to register an extension and check it, so a reference could only ever name an extension's own claim.
const ExtensionsRefusedReason = "이 설치에는 확장을 등록하는 경로가 없어 확장을 참조하는 프로파일을 받지 않습니다."

// ExtensionsRefused is the refusal of a profile, candidate or activation that references extensions: a
// not_ready failure (it wraps one, so domain.Safe answers it) whose text people read is
// ExtensionsRefusedReason, the reason a repository definition's record shows for the same refusal, so every
// path names the extension reference as the reason instead of a generic one.
type ExtensionsRefused struct{}

func (ExtensionsRefused) Error() string { return ExtensionsRefusedReason }

// Unwrap is the not_ready failure the refusal is.
func (ExtensionsRefused) Unwrap() error { return domain.NewError(domain.NotReady) }

// AssertNoExtensions refuses a profile, candidate or activation that references extensions with
// ExtensionsRefused: until a registration path exists, no extension can be checked, so none is used.
func AssertNoExtensions(extensions []string) error {
	if len(extensions) > 0 {
		return ExtensionsRefused{}
	}
	return nil
}

// AssertCandidateContent is the content check every profile candidate (a jsjson value) passes wherever it is
// made — an administrator's revision, a repository definition, a review or improvement bundle: it holds no
// secret-shaped text and none of the project's stored secrets, and instructions it treats as a template parse
// as one. Anything else is invalid_input.
func AssertCandidateContent(ctx context.Context, c *platform.Context, projectID string, candidate *jsjson.Object) error {
	if profiledomain.SecretShaped(string(jsjson.MustStringify(candidate))) {
		return domain.NewError(domain.InvalidInput)
	}
	if err := platform.AssertNoProjectSecret(ctx, c.Store, projectID, candidate); err != nil {
		return err
	}
	template, _ := candidate.Get("instructionsTemplate")
	if jsjson.Truthy(template) {
		instructions, _ := candidate.String("harnessInstructions")
		if profiledomain.TemplateProblem(instructions) != "" {
			return domain.NewError(domain.InvalidInput)
		}
	}
	return nil
}

func fail(code domain.Code) error { return domain.NewError(code) }

func invariant(condition bool, code domain.Code) error {
	if condition {
		return nil
	}
	return fail(code)
}

// stored is a record of kind decoded into its contract type, nil when there is none.
func stored[T any](ctx context.Context, s platform.StateStore, kind store.Kind, id string) (*T, error) {
	raw, err := s.Get(ctx, kind, id)
	if err != nil || raw == nil {
		return nil, err
	}
	return decoded[T](kind, raw)
}

// required is a record of kind decoded into its contract type; a missing one is not_found.
func required[T any](ctx context.Context, s platform.StateStore, kind store.Kind, id string) (*T, error) {
	raw, err := s.Require(ctx, kind, id)
	if err != nil {
		return nil, err
	}
	return decoded[T](kind, raw)
}

func decoded[T any](kind store.Kind, raw json.RawMessage) (*T, error) {
	var value T
	if err := cstore.Decode(string(kind), raw, &value); err != nil {
		return nil, err
	}
	return &value, nil
}

func textOf(value *string) string {
	if value == nil {
		return ""
	}
	return *value
}

// StaleWorkflowReferences reports whether a workflow's evidence references no longer hold for the project as
// it stands: its baseline is not the project's adopted baseline at the recorded revision, or the default
// branch is no longer at that baseline's source. Unlike a race, this lasts until a revision with current
// references is made.
func StaleWorkflowReferences(ctx context.Context, c *platform.Context, project *cstore.Project, workflow *rt.Workflow, branchSHA string) (bool, error) {
	if workflow == nil || workflow.References == nil {
		return false, nil
	}
	reference := workflow.References.Baseline
	if textOf(project.BaselineID) != reference.ID || branchSHA != reference.SourceSHA {
		return true, nil
	}
	baseline, err := stored[cstore.Baseline](ctx, c.Store, "baselines", reference.ID)
	if err != nil {
		return false, err
	}
	return baseline == nil || baseline.Status != cstore.BaselineStatusAdopted || textOf(baseline.AdoptedBy) == "" ||
		int64(baseline.Revision) != reference.Revision || textOf(baseline.AdoptedSHA) != reference.SourceSHA, nil
}

// WorkflowSource resolves the immutable source evidence a workflow's references cite without changing
// canonical state: the snapshot of the referenced baseline's source, read while the project stays at the
// revision observed, the provider reads it and its branch stays at that source; nil for a workflow without
// references. Provider reads stay outside transactions.
func WorkflowSource(ctx context.Context, c *platform.Context, actorID string, project *cstore.Project, workflow *rt.Workflow) (*rt.RuntimeSnapshot, error) {
	if workflow == nil || workflow.References == nil {
		return nil, nil
	}
	references := workflow.References
	if !slices.Contains(platform.ActiveSourceProviders, project.Connection.Provider) {
		return nil, fail(domain.NotReady)
	}
	if _, err := assertBaseline(ctx, c, project, references.Baseline); err != nil {
		return nil, err
	}
	secret, err := c.Store.Secret(ctx, project.ID, project.Connection.CredentialID)
	if err != nil {
		return nil, err
	}
	credential := platform.SourceCredential(secret)
	unchanged := func() error {
		current, err := c.Project(ctx, actorID, project.ID, cstore.Admin)
		if err != nil {
			return err
		}
		return invariant(current.Revision == project.Revision, domain.Conflict)
	}
	assertSource := func() error {
		if err := unchanged(); err != nil {
			return err
		}
		if c.Source == nil {
			return fail(domain.NotReady)
		}
		source, err := c.Source.Probe(ctx, sourceport.Target{SourceConnection: project.Connection}, credential)
		if err != nil {
			return err
		}
		if source.Capabilities.Read == nil || !*source.Capabilities.Read {
			return fail(domain.NotReady)
		}
		return invariant(source.RepositoryID == project.Connection.RepositoryID &&
			source.BranchSHA == references.Baseline.SourceSHA, domain.Conflict)
	}
	if err := assertSource(); err != nil {
		return nil, err
	}
	if err := unchanged(); err != nil {
		return nil, err
	}
	snapshot, err := c.Source.Snapshot(ctx, project.Connection, credential, references.Baseline.SourceSHA)
	if err != nil {
		return nil, err
	}
	if !snapshot.Complete || snapshot.SHA != references.Baseline.SourceSHA {
		return nil, fail(domain.NotReady)
	}
	if err := assertSource(); err != nil {
		return nil, err
	}
	return snapshot, nil
}

// assertBaseline is the baseline a workflow references, while it is the project's adopted baseline at the
// referenced revision and source.
func assertBaseline(ctx context.Context, c *platform.Context, project *cstore.Project, reference rt.WorkflowReferencesBaseline) (*cstore.Baseline, error) {
	if textOf(project.BaselineID) != reference.ID {
		return nil, fail(domain.Conflict)
	}
	baseline, err := required[cstore.Baseline](ctx, c.Store, "baselines", reference.ID)
	if err != nil {
		return nil, err
	}
	if baseline.ProjectID != project.ID {
		return nil, fail(domain.NotFound)
	}
	if baseline.Status != cstore.BaselineStatusAdopted || textOf(baseline.AdoptedBy) == "" {
		return nil, fail(domain.NotReady)
	}
	if int64(baseline.Revision) != reference.Revision || textOf(baseline.AdoptedSHA) != reference.SourceSHA {
		return nil, fail(domain.Conflict)
	}
	return baseline, nil
}

// UnassignedBoundaries are the business boundaries of a request's fixed work scope that no workflow step of
// the stage is declared responsible for. When the stage's steps declare boundaries, every boundary the scope
// covers needs such a step; otherwise a step reviewed for one boundary would carry out the work of another.
// Steps that declare no boundary are not boundary-specific, so a stage whose steps declare none leaves no
// boundary unassigned.
func UnassignedBoundaries(workflow *rt.Workflow, stage domain.Stage, scope *cstore.WorkScope) []string {
	declared := map[string]bool{}
	for _, step := range workflow.Steps {
		if step.Stage == stage {
			for _, id := range step.ContextIDS {
				declared[id] = true
			}
		}
	}
	unassigned := []string{}
	if len(declared) == 0 || scope == nil {
		return unassigned
	}
	for _, context := range scope.Contexts {
		if !declared[context.ID] {
			unassigned = append(unassigned, context.ID)
		}
	}
	return unassigned
}

// DecisionApprovals is the projects feature's decision approval rule the workflow check reads: the approved
// decisions with the ids frozen with every prerequisite they rest on (with their adoptions required), or the
// failure of one that is not approved or no longer holds. It runs in the caller's transaction.
type DecisionApprovals interface {
	ApprovedDecisions(ctx context.Context, projectID string, ids []string, requireAdoptions bool) ([]cstore.FrozenDecision, error)
}

// AssertWorkflowCompatible rechecks a workflow's exact selected evidence inside the selection transaction:
// the referenced baseline is the project's adopted one at its revision and source and snapshot is that
// source; every referenced decision record is covered by the baseline and accepted; a referenced model is the
// baseline's adopted model at its revision, without uncertainties, its referenced contexts and rules resolved,
// stated or inferred and cited by valid evidence, each step's rules within its contexts and its decision
// records realizing its contracts; and every referenced decision is approved at its revision and digest and
// still rests on the current basis. Candidates cannot adopt models or approve decisions: a reference that does
// not hold fails (not_ready when the evidence is missing, conflict when it moved).
func AssertWorkflowCompatible(ctx context.Context, c *platform.Context, approvals DecisionApprovals, project *cstore.Project,
	workflow *rt.Workflow, snapshot *rt.RuntimeSnapshot) error {
	if workflow == nil || workflow.References == nil {
		return nil
	}
	references := workflow.References
	baseline, err := assertBaseline(ctx, c, project, references.Baseline)
	if err != nil {
		return err
	}
	if snapshot == nil || !snapshot.Complete || snapshot.SHA != textOf(baseline.AdoptedSHA) {
		return fail(domain.NotReady)
	}
	for _, evidence := range references.Adrs {
		covered := false
		for _, entry := range baseline.Coverage {
			covered = covered || (entry.Path == evidence.Path && entry.Digest != nil && *entry.Digest == evidence.Digest && entry.Status != cstore.CoverageStatusUnknown)
		}
		if !covered || !workscope.HasAcceptedContractEvidence([]rt.Evidence{evidence}, *snapshot) {
			return fail(domain.NotReady)
		}
	}
	if references.Ontology != nil {
		if err := assertModelReferences(ctx, c, project, baseline, workflow, *snapshot); err != nil {
			return err
		}
	}
	ids := make([]string, len(references.Decisions))
	for i, entry := range references.Decisions {
		ids[i] = entry.ID
	}
	approved, err := approvals.ApprovedDecisions(ctx, project.ID, ids, true)
	if err != nil {
		return err
	}
	for _, reference := range references.Decisions {
		found := false
		for _, entry := range approved {
			found = found || (entry.ID == reference.ID && int64(entry.Revision) == reference.Revision && entry.Digest == reference.Digest)
		}
		if !found {
			return fail(domain.Conflict)
		}
	}
	for _, reference := range approved {
		decision, err := required[cstore.Decision](ctx, c.Store, "decisions", reference.ID)
		if err != nil {
			return err
		}
		raw, err := c.Store.Require(ctx, "requests", decision.RequestID)
		if err != nil {
			return err
		}
		request, err := decoded[cstore.WorkRequest]("requests", raw)
		if err != nil {
			return err
		}
		if request.ProjectID != project.ID {
			return fail(domain.NotFound)
		}
		if textOf(decision.ApprovedBy) == "" || request.State == cstore.WorkRequestStateCancelled {
			return fail(domain.NotReady)
		}
		object, err := storedObject(raw)
		if err != nil {
			return err
		}
		basis, err := c.Basis(ctx, project, object)
		if err != nil {
			return err
		}
		if decision.Basis != basis {
			return fail(domain.Conflict)
		}
	}
	return nil
}

// assertModelReferences checks the business model a workflow references (see AssertWorkflowCompatible).
func assertModelReferences(ctx context.Context, c *platform.Context, project *cstore.Project, baseline *cstore.Baseline,
	workflow *rt.Workflow, snapshot rt.RuntimeSnapshot) error {
	references := workflow.References
	if !project.OntologyEnabled {
		return fail(domain.NotReady)
	}
	if textOf(baseline.OntologyID) != references.Ontology.ID {
		return fail(domain.Conflict)
	}
	ontology, err := required[cstore.Ontology](ctx, c.Store, "ontologies", references.Ontology.ID)
	if err != nil {
		return err
	}
	if ontology.ProjectID != project.ID {
		return fail(domain.NotFound)
	}
	if ontology.Status != cstore.OntologyStatusAdopted || textOf(ontology.AdoptedBy) == "" || len(ontology.Uncertainties) != 0 {
		return fail(domain.NotReady)
	}
	if int64(ontology.Revision) != references.Ontology.Revision || ontology.BaselineID != baseline.ID ||
		ontology.SourceSHA != textOf(baseline.AdoptedSHA) {
		return fail(domain.Conflict)
	}
	if len(references.ContextIDS) == 0 && len(references.RuleIDS) == 0 {
		return nil
	}
	model := ontology.BusinessModel
	if model == nil || len(workscope.UnresolvedBusinessContracts(*model, references.ContextIDS)) != 0 {
		return fail(domain.NotReady)
	}
	contexts := map[string]cstore.BoundedContext{}
	for _, entry := range model.Contexts {
		contexts[entry.ID] = entry
	}
	rules := map[string]cstore.BusinessRule{}
	for _, entry := range model.Rules {
		rules[entry.ID] = entry
	}
	if len(contexts) != len(model.Contexts) || len(rules) != len(model.Rules) {
		return fail(domain.NotReady)
	}
	contextOf := func(id string) string {
		if rule, ok := rules[id]; ok {
			return rule.ContextID
		}
		return ""
	}
	for _, id := range references.ContextIDS {
		if _, ok := contexts[id]; !ok {
			return fail(domain.NotReady)
		}
	}
	for _, id := range references.RuleIDS {
		if !slices.Contains(references.ContextIDS, contextOf(id)) {
			return fail(domain.NotReady)
		}
	}
	for _, step := range workflow.Steps {
		for _, id := range step.RuleIDS {
			if !slices.Contains(step.ContextIDS, contextOf(id)) {
				return fail(domain.NotReady)
			}
		}
		if len(step.ContextIDS) == 0 || len(step.AdrPaths) == 0 {
			continue
		}
		// The rules, steps and handoffs the step works: its rules, or every one of its contexts.
		var realizations [][]cstore.Evidence
		take := func(id, contextID string, evidence []cstore.Evidence) {
			if len(step.RuleIDS) > 0 && slices.Contains(step.RuleIDS, id) ||
				len(step.RuleIDS) == 0 && slices.Contains(step.ContextIDS, contextID) {
				realizations = append(realizations, evidence)
			}
		}
		for _, entry := range model.Rules {
			take(entry.ID, entry.ContextID, entry.Realizations)
		}
		for _, entry := range model.Steps {
			take(entry.ID, entry.ContextID, entry.Realizations)
		}
		for _, entry := range model.Handoffs {
			take(entry.ID, entry.ContextID, entry.Realizations)
		}
		for _, path := range step.AdrPaths {
			realized := false
			for _, evidence := range realizations {
				for _, item := range evidence {
					realized = realized || item.Path == path
				}
			}
			if !realized {
				return fail(domain.NotReady)
			}
		}
	}
	stated := func(verdict cstore.SourceVerdict, evidence []cstore.Evidence) bool {
		return (verdict == cstore.Stated || verdict == cstore.Inferred) && workscope.ValidEvidence(evidence, snapshot)
	}
	for _, id := range references.ContextIDS {
		if entry := contexts[id]; !stated(entry.SourceVerdict, entry.Evidence) {
			return fail(domain.NotReady)
		}
	}
	for _, id := range references.RuleIDS {
		if entry := rules[id]; !stated(entry.SourceVerdict, entry.Evidence) {
			return fail(domain.NotReady)
		}
	}
	for _, id := range references.RuleIDS {
		for _, evidence := range rules[id].Realizations {
			if !workscope.HasAcceptedContractEvidence([]cstore.Evidence{evidence}, snapshot) {
				return fail(domain.NotReady)
			}
		}
	}
	return nil
}
