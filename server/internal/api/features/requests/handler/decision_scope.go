package requestshandler

import (
	"context"
	"encoding/json"
	"slices"
	"strings"

	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/workscope"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// canonical orders a JSON value so selection order carries no meaning: an object's keys by the root collation
// and a list's elements by the root collation of their JSON, both stably. Exact text and citation bytes stay.
func canonical(value any) any {
	switch v := value.(type) {
	case []any:
		items := make([]any, len(v))
		texts := make([]string, len(v))
		for i, item := range v {
			items[i] = canonical(item)
			texts[i] = string(jsjson.MustStringify(orNull(items[i])))
		}
		order := make([]int, len(items))
		for i := range order {
			order[i] = i
		}
		slices.SortStableFunc(order, func(a, b int) int { return js.LocaleCompare(texts[a], texts[b]) })
		sorted := make([]any, len(items))
		for i, at := range order {
			sorted[i] = items[at]
		}
		return sorted
	case *jsjson.Object:
		if v == nil {
			return nil
		}
		keys := v.Keys()
		slices.SortStableFunc(keys, js.LocaleCompare)
		object := jsjson.NewObject()
		for _, key := range keys {
			item, _ := v.Get(key)
			object.Set(key, canonical(item))
		}
		return object
	}
	return value
}

// same reports whether two JSON values are equal once selection order is ignored.
func same(left, right any) bool {
	return platform.Hash(orNull(canonical(left))) == platform.Hash(orNull(canonical(right)))
}

// The JSON of the decision contract's parts in the key order the TypeScript server's schemas give them.

func evidenceObject(item cstore.Evidence) *jsjson.Object {
	return jsjson.Obj("path", item.Path, "digest", item.Digest, "quote", item.Quote)
}

func evidenceList(items []cstore.Evidence) []any {
	out := make([]any, len(items))
	for i, item := range items {
		out[i] = evidenceObject(item)
	}
	return out
}

func scenarioObject(item cstore.BusinessScenario) *jsjson.Object {
	object := jsjson.Obj("id", item.ID, "source", string(item.Source), "criterion", item.Criterion, "input", item.Input,
		"expectedOutcome", item.ExpectedOutcome)
	if item.Behavior != nil {
		object.Set("behavior", string(*item.Behavior))
	}
	verification := item.Verification
	return object.Set("ruleIds", stringValues(item.RuleIDS)).Set("handoffIds", stringValues(item.HandoffIDS)).
		Set("checkRefs", stringValues(item.CheckRefs)).Set("evidence", evidenceList(item.Evidence)).
		Set("verification", jsjson.Obj("source", string(verification.Source), "kind", string(verification.Kind),
			"detail", verification.Detail, "evidence", evidenceList(verification.Evidence)))
}

func scenarioList(items []cstore.BusinessScenario) []any {
	out := make([]any, len(items))
	for i, item := range items {
		out[i] = scenarioObject(item)
	}
	return out
}

func scopeObject(scope cstore.DecisionScope) *jsjson.Object {
	owner := scope.Owner
	return jsjson.Obj("contextIds", stringValues(scope.ContextIDS), "ruleIds", stringValues(scope.RuleIDS),
		"handoffIds", stringValues(scope.HandoffIDS), "scenarioIds", stringValues(scope.ScenarioIDS),
		"owner", jsjson.Obj("path", owner.Path, "question", owner.Question, "boundary", owner.Boundary,
			"mode", string(owner.Mode), "rationale", str(owner.Rationale), "branchOf", str(owner.BranchOf)))
}

// AdoptionReference is a decision's reference to a business model or profile its work needs adopted, before
// the controller fingerprints it.
type AdoptionReference struct {
	Kind     cstore.DecisionAdoptionPrerequisiteKind
	ID       string
	Revision float64
	Impact   string
}

func referenceObject(ref AdoptionReference) *jsjson.Object {
	return jsjson.Obj("kind", string(ref.Kind), "id", ref.ID, "revision", ref.Revision, "impact", ref.Impact)
}

// AdoptionPrerequisiteObject is an adoption prerequisite as a decision records it: kind, id, revision, impact,
// digest.
func AdoptionPrerequisiteObject(prerequisite cstore.DecisionAdoptionPrerequisite) *jsjson.Object {
	return referenceObject(AdoptionReference{Kind: prerequisite.Kind, ID: prerequisite.ID, Revision: prerequisite.Revision,
		Impact: prerequisite.Impact}).Set("digest", prerequisite.Digest)
}

// statementEvidence reports whether evidence cites the request statement.
func statementEvidence(evidence []cstore.Evidence) bool {
	return slices.ContainsFunc(evidence, func(item cstore.Evidence) bool { return item.Path == domain.RequestStatementPath })
}

// pendingStatementUnit reports whether a work unit may lack a realizing contract: every element it owns is a
// request statement awaiting this decision.
func pendingStatementUnit(scope *cstore.WorkScope, unit cstore.WorkUnit) bool {
	type owned struct {
		realizations, evidence []cstore.Evidence
	}
	var items []owned
	for _, item := range scope.Rules {
		if contains(unit.RuleIDS, item.ID) {
			items = append(items, owned{item.Realizations, item.Evidence})
		}
	}
	for _, item := range scope.Steps {
		if contains(unit.StepIDS, item.ID) {
			items = append(items, owned{item.Realizations, item.Evidence})
		}
	}
	for _, item := range scope.Handoffs {
		if contains(unit.HandoffIDS, item.ID) && item.ContextID == unit.ContextID {
			items = append(items, owned{item.Realizations, item.Evidence})
		}
	}
	for _, item := range items {
		if len(item.realizations) > 0 || !statementEvidence(item.evidence) {
			return false
		}
	}
	return len(items) > 0
}

// DecisionWorkScope is the analysed work scope a request's decisions rest on, with that scope as the request
// stores it. Only a controller-validated analysis supplies it: a feature or contract change without questions,
// of known importance, recorded with its baseline revision for the request's current source revision, whose
// complete scope names contexts, rules, steps, work units and scenarios, has no unknown coverage, no
// unconfirmed or conflicting element and no element without evidence, and whose every work unit has a
// realizing contract or owns only request statements awaiting the decision. Anything else, a historical record
// included, is not_ready.
func DecisionWorkScope(request *jsjson.Object) (*cstore.WorkScope, *jsjson.Object, error) {
	analysis, ok := request.Object("analysis")
	if !ok {
		return nil, nil, fail(domain.NotReady)
	}
	kind, _ := analysis.String("kind")
	importance, _ := analysis.String("importance")
	uncertainties, _ := analysis.Get("uncertainties")
	questions, isList := uncertainties.([]any)
	source, _ := request.Object("source")
	if (kind != "feature" && kind != "contract_change") || !isList || len(questions) > 0 || importance == "unknown" ||
		!analysis.Has("baselineRevision") || source == nil ||
		!js.StrictEqual(member(analysis, "requestSourceRevision"), member(source, "revision")) {
		return nil, nil, fail(domain.NotReady)
	}
	raw, ok := analysis.Object("workScope")
	if !ok {
		return nil, nil, fail(domain.NotReady)
	}
	encoded := jsjson.MustStringify(raw)
	var scope cstore.WorkScope
	if runtime.Validate("workScope", encoded) != nil || json.Unmarshal(encoded, &scope) != nil {
		return nil, nil, fail(domain.NotReady)
	}
	complete := len(scope.Contexts) > 0 && len(scope.Rules) > 0 && len(scope.Steps) > 0 && len(scope.WorkUnits) > 0 &&
		len(scope.Scenarios) > 0 && len(scope.Uncertainties) == 0
	for _, status := range []cstore.SStatus{scope.Coverage.Contexts.Status, scope.Coverage.Rules.Status,
		scope.Coverage.Flows.Status, scope.Coverage.Handoffs.Status} {
		complete = complete && status != cstore.SStatusUnknown
	}
	confirmed := func(verdict cstore.SourceVerdict, evidence []cstore.Evidence) {
		complete = complete && verdict != cstore.SourceVerdictUnconfirmed && verdict != cstore.Conflicting && len(evidence) > 0
	}
	for _, item := range scope.Contexts {
		confirmed(item.SourceVerdict, item.Evidence)
	}
	for _, item := range scope.Rules {
		confirmed(item.SourceVerdict, item.Evidence)
	}
	for _, item := range scope.Steps {
		confirmed(item.SourceVerdict, item.Evidence)
	}
	for _, item := range scope.Handoffs {
		confirmed(item.SourceVerdict, item.Evidence)
	}
	for _, item := range scope.WorkUnits {
		confirmed(item.SourceVerdict, item.Evidence)
		complete = complete && (len(item.Realizations) > 0 || pendingStatementUnit(&scope, item))
	}
	if !complete {
		return nil, nil, fail(domain.NotReady)
	}
	return &scope, raw, nil
}

// objects are the objects of a JSON list that keep reports true for; ok is false when value is not a list of
// objects.
func objects(value any, keep func(*jsjson.Object) bool) ([]any, bool) {
	list, ok := value.([]any)
	if !ok {
		return nil, false
	}
	out := []any{}
	for _, item := range list {
		object, ok := item.(*jsjson.Object)
		if !ok || object == nil {
			return nil, false
		}
		if keep(object) {
			out = append(out, object)
		}
	}
	return out, true
}

// stringMember is an object's string member, "" when it is not a string.
func stringMember(object *jsjson.Object, key string) string {
	value, _ := object.String(key)
	return value
}

// RelevantDecisionBasis is the part of a request's analysed scope its decisions and work rest on, with the
// adopted model's relevant meaning, as a JSON value in canonical order; nil when the scope cannot be resolved.
// It pins the relevant meaning as well as its citations, and the split the analysis proposed, so a
// re-analysis that only splits the request changes what its decisions and work rest on. A source-based scope
// rests on the analysis alone. An ontology-based scope needs the project's adopted, complete model of the
// analysed baseline and source; its contexts, rules, steps and handoffs of the selected contexts (a handoff
// also when it starts or ends at a selected step), the terms of those contexts and the relations of those
// terms join the analysis. request and ontology are records as stored (ontology nil when there is none). It is
// the platform.DecisionBasis rule.
func RelevantDecisionBasis(request, ontology *jsjson.Object) any {
	scope, raw, err := DecisionWorkScope(request)
	if err != nil {
		return nil
	}
	analysis, _ := request.Object("analysis")
	analysisBasis := jsjson.NewObject()
	for _, key := range []string{"kind", "contractChanges", "baselineId", "sourceSha", "requestSourceRevision",
		"affectedPaths", "importance", "evidence"} {
		analysisBasis.Set(key, member(analysis, key))
	}
	analysisBasis.Set("scope", raw).Set("split", orNull(member(analysis, "subtasks")))
	if scope.Basis == cstore.Source {
		return canonical(jsjson.Obj("analysis", analysisBasis, "ontology", nil))
	}
	if ontology == nil {
		return nil
	}
	model, ok := ontology.Object("businessModel")
	if !ok {
		return nil
	}
	uncertainties, _ := ontology.Get("uncertainties")
	questions, isList := uncertainties.([]any)
	coverage, _ := model.Object("coverage")
	unknown := false
	for _, entry := range js.ObjectValues(coverage) {
		if object, ok := entry.(*jsjson.Object); ok {
			status, _ := object.String("status")
			unknown = unknown || status == "unknown"
		}
	}
	if !js.StrictEqual(member(ontology, "projectId"), member(request, "projectId")) ||
		!js.StrictEqual(member(ontology, "baselineId"), member(analysis, "baselineId")) ||
		!js.StrictEqual(member(ontology, "sourceSha"), member(analysis, "sourceSha")) ||
		stringMember(ontology, "status") != "adopted" || !jsjson.Truthy(member(ontology, "adoptedBy")) ||
		!isList || len(questions) > 0 || unknown {
		return nil
	}
	contexts, steps := newOrderedSet(), newOrderedSet()
	for _, item := range scope.Contexts {
		contexts.add(item.ID)
	}
	for _, item := range scope.Steps {
		steps.add(item.ID)
	}
	in := func(set *orderedSet, key string) func(*jsjson.Object) bool {
		return func(item *jsjson.Object) bool { return set.has(stringMember(item, key)) }
	}
	concepts, ok1 := objects(member(ontology, "concepts"), func(item *jsjson.Object) bool {
		id, isString := item.String("contextId")
		if !isString && orNull(member(item, "contextId")) == nil {
			id, isString = "", true
		}
		return isString && contexts.has(id)
	})
	conceptIDs := newOrderedSet()
	for _, item := range concepts {
		if id, ok := item.(*jsjson.Object).String("id"); ok {
			conceptIDs.add(id)
		}
	}
	modelContexts, ok2 := objects(member(model, "contexts"), in(contexts, "id"))
	rules, ok3 := objects(member(model, "rules"), in(contexts, "contextId"))
	modelSteps, ok4 := objects(member(model, "steps"), in(contexts, "contextId"))
	handoffs, ok5 := objects(member(model, "handoffs"), func(item *jsjson.Object) bool {
		return contexts.has(stringMember(item, "contextId")) || steps.has(stringMember(item, "fromStepId")) ||
			steps.has(stringMember(item, "toStepId"))
	})
	relations, ok6 := objects(member(ontology, "relations"), func(item *jsjson.Object) bool {
		return conceptIDs.has(stringMember(item, "from")) || conceptIDs.has(stringMember(item, "to"))
	})
	if !ok1 || !ok2 || !ok3 || !ok4 || !ok5 || !ok6 {
		return nil
	}
	return canonical(jsjson.Obj("analysis", analysisBasis, "ontology", jsjson.Obj("contexts", modelContexts,
		"rules", rules, "steps", modelSteps, "handoffs", handoffs, "concepts", concepts, "relations", relations)))
}

var _ platform.DecisionBasis = RelevantDecisionBasis

// Contract is what a decision's validated scope makes binding: the scope with its identifiers sorted, the
// original request, the analysed scenarios it must satisfy, the contracts that own its rules, steps and
// handoffs, and the business boundaries only the request proposes (shown in the decision's body only).
type Contract struct {
	Scope             cstore.DecisionScope
	OriginalRequest   *jsjson.Object
	RequiredScenarios []cstore.BusinessScenario
	OwningContracts   []cstore.Evidence
	ProposedContexts  []cstore.BoundedContext
}

// ScopeObject is the contract's scope as a decision records it.
func (c *Contract) ScopeObject() *jsjson.Object { return scopeObject(c.Scope) }

// RequiredScenariosValue are the contract's required scenarios as a decision records them.
func (c *Contract) RequiredScenariosValue() []any { return scenarioList(c.RequiredScenarios) }

// OwningContractsValue are the contract's owning contracts as a decision records them.
func (c *Contract) OwningContractsValue() []any { return evidenceList(c.OwningContracts) }

// Recorded is the part of the contract a decision records: scope, originalRequest, requiredScenarios and
// owningContracts. The proposed boundaries are only shown in its body, from which a later revision recomputes
// them.
func (c *Contract) Recorded() *jsjson.Object {
	return jsjson.Obj("scope", c.ScopeObject(), "originalRequest", c.OriginalRequest,
		"requiredScenarios", c.RequiredScenariosValue(), "owningContracts", c.OwningContractsValue())
}

// DecisionContract is the contract a decision scope makes of the request's analysed scope (see
// DecisionWorkScope, not_ready otherwise). An existing owner (reuse or amend) must own an analysed work unit
// and is no branch; a new owner or branch states its rationale, is no analysed owner, and a branch branches
// from one. An existing owner or a branch takes the whole responsibility of the owner's units; a new owner the
// rules it names, which the analysis must have. The scope must then name exactly, each once, the contexts of
// those rules and of the handoffs from or to their steps, those rules, those handoffs and every scenario of
// them, of which there is at least one. A scope that breaks this, or is not a decision scope, is
// invalid_input.
func DecisionContract(request *jsjson.Object, rawScope any) (*Contract, error) {
	if _, ok := rawScope.(jsjson.Undefined); ok {
		return nil, fail(domain.InvalidInput)
	}
	encoded := jsjson.MustStringify(rawScope)
	var scope cstore.DecisionScope
	if runtime.Validate("decisionScope", encoded) != nil || json.Unmarshal(encoded, &scope) != nil {
		return nil, fail(domain.InvalidInput)
	}
	work, _, err := DecisionWorkScope(request)
	if err != nil {
		return nil, err
	}
	owner := scope.Owner
	existing := owner.Mode == cstore.Reuse || owner.Mode == cstore.Amend
	ownerPath := &owner.Path
	if owner.Mode == cstore.Branch {
		ownerPath = owner.BranchOf
	}
	var units []cstore.WorkUnit
	allOwners := newOrderedSet()
	for _, unit := range work.WorkUnits {
		owns := false
		for _, item := range unit.Realizations {
			allOwners.add(item.Path)
			owns = owns || (ownerPath != nil && item.Path == *ownerPath)
		}
		if owns {
			units = append(units, unit)
		}
	}
	var valid bool
	if existing {
		valid = allOwners.has(owner.Path) && owner.BranchOf == nil
	} else {
		valid = owner.Rationale != nil && jsjson.Trim(*owner.Rationale) != "" && !allOwners.has(owner.Path)
		if owner.Mode == cstore.Branch {
			valid = valid && owner.BranchOf != nil && allOwners.has(*owner.BranchOf)
		} else {
			valid = valid && owner.BranchOf == nil
		}
	}
	if !valid {
		return nil, fail(domain.InvalidInput)
	}
	ruleIDs := scope.RuleIDS
	if existing || owner.Mode == cstore.Branch {
		set := newOrderedSet()
		for _, unit := range units {
			for _, id := range unit.RuleIDS {
				set.add(id)
			}
		}
		ruleIDs = set.order
	}
	analysed := newOrderedSet()
	for _, rule := range work.Rules {
		analysed.add(rule.ID)
	}
	if len(ruleIDs) == 0 || slices.ContainsFunc(ruleIDs, func(id string) bool { return !analysed.has(id) }) {
		return nil, fail(domain.InvalidInput)
	}
	var rules []cstore.BusinessRule
	stepIDs := newOrderedSet()
	for _, rule := range work.Rules {
		if contains(ruleIDs, rule.ID) {
			rules = append(rules, rule)
			for _, id := range rule.StepIDS {
				stepIDs.add(id)
			}
		}
	}
	var handoffs []cstore.BusinessHandoff
	handoffIDs := []string{}
	for _, handoff := range work.Handoffs {
		if stepIDs.has(handoff.FromStepID) || stepIDs.has(handoff.ToStepID) {
			handoffs = append(handoffs, handoff)
			handoffIDs = append(handoffIDs, handoff.ID)
		}
	}
	contextIDs := newOrderedSet()
	for _, rule := range rules {
		contextIDs.add(rule.ContextID)
	}
	for _, handoff := range handoffs {
		for _, step := range work.Steps {
			if step.ID == handoff.FromStepID || step.ID == handoff.ToStepID {
				contextIDs.add(step.ContextID)
			}
		}
	}
	scenarios := []cstore.BusinessScenario{}
	scenarioIDs := []string{}
	for _, scenario := range work.Scenarios {
		if slices.ContainsFunc(scenario.RuleIDS, func(id string) bool { return contains(ruleIDs, id) }) ||
			slices.ContainsFunc(scenario.HandoffIDS, func(id string) bool { return contains(handoffIDs, id) }) {
			scenarios = append(scenarios, scenario)
			scenarioIDs = append(scenarioIDs, scenario.ID)
		}
	}
	for _, pair := range [][2][]string{{scope.ContextIDS, contextIDs.order}, {scope.RuleIDS, ruleIDs},
		{scope.HandoffIDS, handoffIDs}, {scope.ScenarioIDS, scenarioIDs}} {
		if !uniqueStrings(pair[0]) || !same(stringValues(pair[0]), stringValues(pair[1])) {
			return nil, fail(domain.InvalidInput)
		}
	}
	for _, ids := range [][]string{scope.ContextIDS, scope.RuleIDS, scope.HandoffIDS, scope.ScenarioIDS} {
		js.SortUTF16(ids)
	}
	if len(scenarios) == 0 {
		return nil, fail(domain.InvalidInput)
	}
	// A boundary only the request proposes is shown in full, so confirming this revision confirms it too.
	proposed := newOrderedSet(workscope.ProposedContextIDs(work)...)
	proposedContexts := []cstore.BoundedContext{}
	for _, context := range work.Contexts {
		if proposed.has(context.ID) && contextIDs.has(context.ID) {
			proposedContexts = append(proposedContexts, context)
		}
	}
	var owning []cstore.Evidence
	for _, rule := range rules {
		owning = append(owning, rule.Realizations...)
	}
	for _, step := range work.Steps {
		if stepIDs.has(step.ID) {
			owning = append(owning, step.Realizations...)
		}
	}
	for _, handoff := range handoffs {
		owning = append(owning, handoff.Realizations...)
	}
	references := []cstore.Evidence{}
	for _, item := range owning {
		if !contains(references, item) {
			references = append(references, item)
		}
	}
	return &Contract{
		Scope: scope,
		OriginalRequest: jsjson.Obj("title", member(request, "title"), "body", member(request, "body"),
			"source", member(request, "source")),
		RequiredScenarios: scenarios,
		OwningContracts:   references,
		ProposedContexts:  proposedContexts,
	}, nil
}

// AssertPreservedDecisionCriteria refuses a contract that silently discards criteria the decision already
// recorded: another original request is a conflict; a decision without required scenarios, or a required
// scenario the contract lacks, states differently or covers fewer rules, handoffs or checks of, is
// not_ready. Re-analysis may add obligations.
func AssertPreservedDecisionCriteria(previous Decision, contract *Contract) error {
	if !same(member(previous.Object, "originalRequest"), contract.OriginalRequest) {
		return fail(domain.Conflict)
	}
	if len(previous.Value.RequiredScenarios) == 0 {
		return fail(domain.NotReady)
	}
	subset := func(required, current []string) bool {
		return !slices.ContainsFunc(required, func(id string) bool { return !contains(current, id) })
	}
	for _, required := range previous.Value.RequiredScenarios {
		index := slices.IndexFunc(contract.RequiredScenarios, func(item cstore.BusinessScenario) bool { return item.ID == required.ID })
		if index < 0 {
			return fail(domain.NotReady)
		}
		current := contract.RequiredScenarios[index]
		if current.Criterion != required.Criterion || current.Input != required.Input ||
			current.ExpectedOutcome != required.ExpectedOutcome || !subset(required.RuleIDS, current.RuleIDS) ||
			!subset(required.HandoffIDS, current.HandoffIDS) || !subset(required.CheckRefs, current.CheckRefs) {
			return fail(domain.NotReady)
		}
	}
	return nil
}

// contractMarker separates a decision's prose from the required contract Milo appends to it.
const contractMarker = "\n\n<!-- milo:required-contract -->\n"

// PreserveDecisionCriteria is a decision body that keeps the original request and the analysis's mandatory
// observation criteria: the body followed by the marker and the required contract (the original request, the
// proposed business boundaries with their request statements, and each required scenario). A body that
// already carries the marker is kept when what follows it is exactly that contract and is invalid_input
// otherwise, so supplemental prose cannot erase it.
func PreserveDecisionCriteria(body string, contract *Contract) (string, error) {
	title, _ := contract.OriginalRequest.String("title")
	requestBody, _ := contract.OriginalRequest.String("body")
	sections := []string{"## Original request", title, requestBody}
	if len(contract.ProposedContexts) > 0 {
		sections = append(sections, "## Proposed business boundaries")
		for _, context := range contract.ProposedContexts {
			lines := []string{"### " + context.ID + ": " + context.Name, "Meaning: " + context.Meaning,
				"Responsibility: " + context.Responsibility}
			for _, item := range context.Evidence {
				if item.Path == domain.RequestStatementPath {
					lines = append(lines, "Request statement: "+item.Quote)
				}
			}
			sections = append(sections, strings.Join(lines, "\n\n"))
		}
	}
	sections = append(sections, "## Required scenarios")
	for _, scenario := range contract.RequiredScenarios {
		sections = append(sections, strings.Join([]string{"### " + scenario.ID, scenario.Criterion,
			"Input: " + scenario.Input, "Expected outcome: " + scenario.ExpectedOutcome}, "\n\n"))
	}
	required := strings.Join(sections, "\n\n")
	if at := strings.Index(body, contractMarker); at != -1 {
		if body[at+len(contractMarker):] != required {
			return "", fail(domain.InvalidInput)
		}
		return body, nil
	}
	return body + contractMarker + required, nil
}

// adoptionRecord is the business model or profile an adoption reference names, as stored.
type adoptionRecord struct {
	object    *jsjson.Object
	projectID string
	revision  float64
	ontology  *cstore.Ontology
	profile   *cstore.Profile
}

func (r adoptionRecord) adopted() bool {
	return r.ontology != nil && r.ontology.Status == cstore.OntologyStatusAdopted && r.ontology.AdoptedBy != nil
}

func readAdoption(ctx context.Context, c *platform.Context, kind cstore.DecisionAdoptionPrerequisiteKind, id string, required bool) (*adoptionRecord, error) {
	if kind == cstore.DecisionAdoptionPrerequisiteKindOntology {
		var record *Stored[cstore.Ontology]
		if required {
			value, err := requireRecord[cstore.Ontology](ctx, c.Store, "ontologies", id)
			if err != nil {
				return nil, err
			}
			record = &value
		} else if value, err := getRecord[cstore.Ontology](ctx, c.Store, "ontologies", id); err != nil || value == nil {
			return nil, err
		} else {
			record = value
		}
		return &adoptionRecord{record.Object, record.Value.ProjectID, record.Value.Revision, record.Value, nil}, nil
	}
	var record *Stored[cstore.Profile]
	if required {
		value, err := requireRecord[cstore.Profile](ctx, c.Store, "profiles", id)
		if err != nil {
			return nil, err
		}
		record = &value
	} else if value, err := getRecord[cstore.Profile](ctx, c.Store, "profiles", id); err != nil || value == nil {
		return nil, err
	} else {
		record = value
	}
	return &adoptionRecord{record.Object, record.Value.ProjectID, record.Value.Revision, nil, record.Value}, nil
}

// adoptionDigest is the fingerprint of a business model's or profile's reviewed content: the record without its
// revision and update time and, for a business model, without its status and adopter, which adoption changes.
func adoptionDigest(record *jsjson.Object) string {
	content := record.Clone()
	content.Delete("revision")
	content.Delete("updatedAt")
	if content.Has("status") {
		content.Delete("status")
		content.Delete("adoptedBy")
	}
	return platform.Hash(content)
}

// DecisionScope is the decision scope rules over the context — AssertDecisionScope, DecisionAdoptionsReady and
// DecisionCoverageComplete — as the projects feature's approvals call them.
type DecisionScope struct{ Ctx *platform.Context }

// Assert is AssertDecisionScope of the decision and its record.
func (s DecisionScope) Assert(ctx context.Context, project *cstore.Project, decision *cstore.Decision, record *jsjson.Object) error {
	return AssertDecisionScope(ctx, s.Ctx, project, Decision{Value: decision, Object: record})
}

// AdoptionsReady is DecisionAdoptionsReady of the decision and its record.
func (s DecisionScope) AdoptionsReady(ctx context.Context, project *cstore.Project, decision *cstore.Decision, record *jsjson.Object) (bool, error) {
	return DecisionAdoptionsReady(ctx, s.Ctx, project, Decision{Value: decision, Object: record})
}

// CoverageComplete is DecisionCoverageComplete.
func (s DecisionScope) CoverageComplete(request *jsjson.Object, decisions []*cstore.Decision) (bool, error) {
	return DecisionCoverageComplete(request, decisions)
}

// AssertDecisionScope checks a decision's canonical metadata again, as review and every consumer of a frozen
// approval do, historical records included. The decision and its request belong to the project (not_found);
// the decision has a scope and adoption prerequisites, and its original request, required scenarios, owning
// contracts and body are exactly what its scope makes of the request's current analysis (not_ready; a body
// whose appended contract was edited is invalid_input); its basis is the request's current basis (conflict);
// each referenced business model or profile belongs to the project (not_found) and still has the reviewed
// content at the referenced revision, or the next one when that adopted it (conflict); and the project's
// provider takes work and its adopted baseline is the one the request was analysed on (not_ready).
func AssertDecisionScope(ctx context.Context, c *platform.Context, project *cstore.Project, decision Decision) error {
	request, err := requireRecord[cstore.WorkRequest](ctx, c.Store, "requests", decision.Value.RequestID)
	if err != nil {
		return err
	}
	if err := check(request.Value.ProjectID == project.ID && decision.Value.ProjectID == project.ID, domain.NotFound); err != nil {
		return err
	}
	if err := check(decision.Value.Scope != nil && jsjson.Truthy(member(decision.Object, "adoptionPrerequisites")), domain.NotReady); err != nil {
		return err
	}
	contract, err := DecisionContract(request.Object, member(decision.Object, "scope"))
	if err != nil {
		return err
	}
	if !same(member(decision.Object, "originalRequest"), contract.OriginalRequest) ||
		!same(member(decision.Object, "requiredScenarios"), contract.RequiredScenariosValue()) ||
		!same(member(decision.Object, "owningContracts"), contract.OwningContractsValue()) {
		return fail(domain.NotReady)
	}
	body, err := PreserveDecisionCriteria(decision.Value.Body, contract)
	if err != nil {
		return err
	}
	if err := check(decision.Value.Body == body, domain.NotReady); err != nil {
		return err
	}
	basis, err := c.Basis(ctx, project, request.Object)
	if err != nil {
		return err
	}
	if err := check(decision.Value.Basis == basis, domain.Conflict); err != nil {
		return err
	}
	for _, ref := range decision.Value.AdoptionPrerequisites {
		record, err := readAdoption(ctx, c, ref.Kind, ref.ID, true)
		if err != nil {
			return err
		}
		if err := check(record.projectID == project.ID, domain.NotFound); err != nil {
			return err
		}
		if adoptionDigest(record.object) != ref.Digest ||
			(record.revision != ref.Revision && (!record.adopted() || record.revision != ref.Revision+1)) {
			return fail(domain.Conflict)
		}
	}
	var baseline *Stored[cstore.Baseline]
	if id := text(project.BaselineID); id != "" {
		if baseline, err = getRecord[cstore.Baseline](ctx, c.Store, "baselines", id); err != nil {
			return err
		}
	}
	analysis := request.Value.Analysis
	return check(slices.Contains(platform.ActiveSourceProviders, project.Connection.Provider) &&
		baseline != nil && baseline.Value.ProjectID == project.ID && baseline.Value.Status == cstore.BaselineStatusAdopted &&
		analysis != nil && analysis.BaselineID == baseline.Value.ID && baseline.Value.AdoptedSHA != nil &&
		analysis.SourceSHA == *baseline.Value.AdoptedSHA, domain.NotReady)
}

// DecisionAdoptions fingerprints a decision's adoption references, each naming a business model or profile of
// the project (not_found) at its current revision (conflict); a reference named twice is invalid_input. The
// result is in the references' order.
func DecisionAdoptions(ctx context.Context, c *platform.Context, projectID string, refs []AdoptionReference) ([]cstore.DecisionAdoptionPrerequisite, error) {
	keys := make([]string, len(refs))
	for i, ref := range refs {
		keys[i] = string(ref.Kind) + ":" + ref.ID
	}
	if !uniqueStrings(keys) {
		return nil, fail(domain.InvalidInput)
	}
	result := []cstore.DecisionAdoptionPrerequisite{}
	for _, ref := range refs {
		record, err := readAdoption(ctx, c, ref.Kind, ref.ID, true)
		if err != nil {
			return nil, err
		}
		if err := check(record.projectID == projectID, domain.NotFound); err != nil {
			return nil, err
		}
		if err := check(record.revision == ref.Revision, domain.Conflict); err != nil {
			return nil, err
		}
		result = append(result, cstore.DecisionAdoptionPrerequisite{Kind: ref.Kind, ID: ref.ID, Revision: ref.Revision,
			Impact: ref.Impact, Digest: adoptionDigest(record.object)})
	}
	return result, nil
}

// DecisionAdoptionsReady reports whether every record a decision's work needs adopted is adopted as it was
// reviewed, apart from confirming the decision itself: a business model that is the project's enabled model of
// its current baseline, adopted by an administrator or designated domain expert on that baseline's version at
// the referenced revision or the one its adoption made; a profile that is the project's active, validated and
// compatible profile at the referenced revision. A decision without adoption prerequisites is not ready.
func DecisionAdoptionsReady(ctx context.Context, c *platform.Context, project *cstore.Project, decision Decision) (bool, error) {
	if !jsjson.Truthy(member(decision.Object, "adoptionPrerequisites")) {
		return false, nil
	}
	for _, ref := range decision.Value.AdoptionPrerequisites {
		record, err := readAdoption(ctx, c, ref.Kind, ref.ID, false)
		if err != nil {
			return false, err
		}
		if record == nil || record.projectID != project.ID || adoptionDigest(record.object) != ref.Digest {
			return false, nil
		}
		if ref.Kind == cstore.DecisionAdoptionPrerequisiteKindOntology {
			var baseline *Stored[cstore.Baseline]
			if id := text(project.BaselineID); id != "" {
				if baseline, err = getRecord[cstore.Baseline](ctx, c.Store, "baselines", id); err != nil {
					return false, err
				}
			}
			ontology := record.ontology
			if !project.OntologyEnabled || baseline == nil || text(baseline.Value.OntologyID) != ref.ID ||
				baseline.Value.OntologyID == nil || ontology.Status != cstore.OntologyStatusAdopted ||
				ontology.AdoptedBy == nil || *ontology.AdoptedBy == "" || ontology.BaselineID != baseline.Value.ID ||
				baseline.Value.AdoptedSHA == nil || ontology.SourceSHA != *baseline.Value.AdoptedSHA ||
				(ontology.Revision != ref.Revision && ontology.Revision != ref.Revision+1) {
				return false, nil
			}
		} else if project.ProfileID != ref.ID || record.revision != ref.Revision || !record.profile.Validated ||
			!record.profile.Compatible {
			return false, nil
		}
	}
	return true, nil
}

// DecisionCoverageComplete reports whether the decisions cover every analysed context, rule, handoff and
// scenario of the request and every analysed owner, as its own scope owner or the document a branch branches
// from. A request whose analysed scope cannot be resolved fails as DecisionWorkScope does.
func DecisionCoverageComplete(request *jsjson.Object, decisions []*cstore.Decision) (bool, error) {
	scope, _, err := DecisionWorkScope(request)
	if err != nil {
		return false, err
	}
	covers := func(ids []string, of func(*cstore.DecisionScope) []string) bool {
		for _, id := range ids {
			if !slices.ContainsFunc(decisions, func(decision *cstore.Decision) bool {
				return decision.Scope != nil && contains(of(decision.Scope), id)
			}) {
				return false
			}
		}
		return true
	}
	var contexts, rules, handoffs, scenarios []string
	for _, item := range scope.Contexts {
		contexts = append(contexts, item.ID)
	}
	for _, item := range scope.Rules {
		rules = append(rules, item.ID)
	}
	for _, item := range scope.Handoffs {
		handoffs = append(handoffs, item.ID)
	}
	for _, item := range scope.Scenarios {
		scenarios = append(scenarios, item.ID)
	}
	if !covers(contexts, func(s *cstore.DecisionScope) []string { return s.ContextIDS }) ||
		!covers(rules, func(s *cstore.DecisionScope) []string { return s.RuleIDS }) ||
		!covers(handoffs, func(s *cstore.DecisionScope) []string { return s.HandoffIDS }) ||
		!covers(scenarios, func(s *cstore.DecisionScope) []string { return s.ScenarioIDS }) {
		return false, nil
	}
	for _, unit := range scope.WorkUnits {
		for _, item := range unit.Realizations {
			if !slices.ContainsFunc(decisions, func(decision *cstore.Decision) bool {
				return decision.Scope != nil && (decision.Scope.Owner.Path == item.Path ||
					(decision.Scope.Owner.Mode == cstore.Branch && text(decision.Scope.Owner.BranchOf) == item.Path &&
						decision.Scope.Owner.BranchOf != nil))
			}) {
				return false, nil
			}
		}
	}
	return true, nil
}
