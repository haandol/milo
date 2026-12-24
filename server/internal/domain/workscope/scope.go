package workscope

import (
	"encoding/json"
	"fmt"
	"slices"
	"strings"

	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// Context is what a work scope is judged against. It is supplied by the controller, never by the analysis.
type Context struct {
	// Snapshot holds the exact repository bytes the controller fixed, not a local checkout or model output.
	Snapshot   runtime.RuntimeSnapshot
	BaselineID string
	// OntologyEnabled is the project's current setting; Ontology is its adopted model, or nil.
	OntologyEnabled bool
	Ontology        *cstore.Ontology
	AffectedPaths   []string
	Importance      cstore.Importance
	Checks          []cstore.DevelopmentCheck
	// Statement is the fixed request revision as citable business-statement evidence. Without it only
	// repository evidence is accepted.
	Statement *runtime.RuntimeSnapshotFile
	// ApprovedScope is what currently approved decisions cover. It is supplied before code dispatch and nil
	// while the realizing decision is still pending, which keeps statement-only meaning out of code work.
	ApprovedScope *ApprovedScope
}

// ApprovedScope is the boundaries, rules and handoffs covered by currently approved decisions.
type ApprovedScope struct {
	ContextIDs, RuleIDs, HandoffIDs map[string]bool
}

func citesStatement(evidence []cstore.Evidence) bool {
	return slices.ContainsFunc(evidence, func(item cstore.Evidence) bool { return item.Path == domain.RequestStatementPath })
}

// ProposedContextIDs are the business boundaries the request proposes: contexts evidenced by the fixed request
// text. A proposed boundary becomes work scope only through a confirmed decision that contains it; it never
// changes the adopted model. A nil scope proposes none.
func ProposedContextIDs(scope *cstore.WorkScope) []string {
	ids := []string{}
	if scope == nil {
		return ids
	}
	for _, item := range scope.Contexts {
		if citesStatement(item.Evidence) {
			ids = append(ids, item.ID)
		}
	}
	return ids
}

// StatedElementIDs are the business elements that cite the fixed request text as their business statement:
// contexts, rules, steps, handoffs and scenarios, in that order.
func StatedElementIDs(scope *cstore.WorkScope) []string {
	ids := []string{}
	if scope == nil {
		return ids
	}
	add := func(id string, evidence []cstore.Evidence) {
		if citesStatement(evidence) {
			ids = append(ids, id)
		}
	}
	for _, item := range scope.Contexts {
		add(item.ID, item.Evidence)
	}
	for _, item := range scope.Rules {
		add(item.ID, item.Evidence)
	}
	for _, item := range scope.Steps {
		add(item.ID, item.Evidence)
	}
	for _, item := range scope.Handoffs {
		add(item.ID, item.Evidence)
	}
	for _, item := range scope.Scenarios {
		add(item.ID, item.Evidence)
	}
	return ids
}

var importanceRank = map[cstore.Importance]int{
	cstore.ImportanceLow: 0, cstore.ImportanceMedium: 1, cstore.ImportanceHigh: 2, cstore.ImportanceUnknown: 3,
}

// sameElement reports whether two values state the same business meaning: object order and selection order
// have no meaning; identifiers, claims and exact citations do.
func sameElement(left, right any) bool {
	return stringify(canonical(jsValue(left))) == stringify(canonical(jsValue(right)))
}

// Problems a scope has because of what the project's setup gave the analysis rather than of what it selected.
const (
	// ModelNotAdopted: the ontology is on and the analysis had no model adopted for its baseline and source.
	ModelNotAdopted = "현재 기준선과 소스에 대응하는 채택 업무 모델을 확인해야 합니다."
	// BasisChanged: the scope's basis is not the one the project's ontology setting gives now.
	BasisChanged = "현재 온톨로지 사용 설정과 작업 범위의 근거 종류가 다릅니다."
	// ImportanceUnevidenced: the scope's importance is unknown or its evidence does not hold in the fixed source.
	ImportanceUnevidenced = "영향 중요도의 현재 근거를 확인해야 합니다."
)

// AdoptedMeaningDifferences lists the selected business meaning that an adopted model does not state the same
// way: a context, rule, step or handoff whose identity, meaning, responsibility or citations differ, changed
// terms of the selected contexts, or a handoff of a selected step that the selection lacks. A rule, step or
// handoff whose evidence proposed holds for is a meaning change still to be confirmed through its decision and
// is not compared, and so is a proposed context the adopted model does not have, with its terms. A proposed
// context that reuses an adopted identity is a difference. A nil proposed proposes nothing. Only the model's
// concepts and business model are read.
func AdoptedMeaningDifferences(scope cstore.WorkScope, adopted cstore.Ontology, proposed func(evidence []cstore.Evidence) bool) []string {
	if proposed == nil {
		proposed = func([]cstore.Evidence) bool { return false }
	}
	m := adopted.BusinessModel
	if m == nil {
		return []string{ModelNotAdopted}
	}
	problems := []string{}
	adoptedContexts := map[string]bool{}
	for _, item := range m.Contexts {
		adoptedContexts[item.ID] = true
	}
	newContexts := map[string]bool{}
	for _, item := range scope.Contexts {
		if proposed(item.Evidence) && !adoptedContexts[item.ID] {
			newContexts[item.ID] = true
		}
	}
	problems = append(problems, areaDifferences("contexts", scope.Contexts, m.Contexts,
		func(item cstore.BoundedContext) string { return item.ID },
		func(item cstore.BoundedContext) bool { return newContexts[item.ID] })...)
	problems = append(problems, areaDifferences("rules", scope.Rules, m.Rules,
		func(item cstore.BusinessRule) string { return item.ID },
		func(item cstore.BusinessRule) bool { return proposed(item.Evidence) })...)
	problems = append(problems, areaDifferences("steps", scope.Steps, m.Steps,
		func(item cstore.BusinessStep) string { return item.ID },
		func(item cstore.BusinessStep) bool { return proposed(item.Evidence) })...)
	problems = append(problems, areaDifferences("handoffs", scope.Handoffs, m.Handoffs,
		func(item cstore.BusinessHandoff) string { return item.ID },
		func(item cstore.BusinessHandoff) bool { return proposed(item.Evidence) })...)
	contexts := map[string]bool{}
	for _, item := range scope.Contexts {
		if !newContexts[item.ID] {
			contexts[item.ID] = true
		}
	}
	steps, handoffs := map[string]bool{}, map[string]bool{}
	for _, item := range scope.Steps {
		steps[item.ID] = true
	}
	for _, item := range scope.Handoffs {
		handoffs[item.ID] = true
	}
	selected := []cstore.WorkScopeConcept{}
	for _, item := range scope.Concepts {
		if !newContexts[item.ContextID] {
			selected = append(selected, item)
		}
	}
	terms := []cstore.OntologyConcept{}
	for _, item := range adopted.Concepts {
		if contexts[orEmpty(item.ContextID)] {
			terms = append(terms, item)
		}
	}
	if !sameElement(selected, terms) {
		problems = append(problems, "영향받는 업무 경계의 용어·중요도·근거가 채택 모델과 다릅니다.")
	}
	for _, handoff := range m.Handoffs {
		if (steps[handoff.FromStepID] || steps[handoff.ToStepID]) && !handoffs[handoff.ID] {
			problems = append(problems, "영향받는 업무 단계의 인계가 빠졌습니다: "+handoff.ID)
		}
	}
	return problems
}

// areaDifferences lists the selected elements of one area that the adopted model, looked up by id with a
// later element of a repeated id winning, does not state the same way. Skipped elements are not compared.
func areaDifferences[T any](area string, selected, adopted []T, id func(T) string, skip func(T) bool) []string {
	current := map[string]T{}
	for _, item := range adopted {
		current[id(item)] = item
	}
	var problems []string
	for _, item := range selected {
		if skip(item) {
			continue
		}
		if found, ok := current[id(item)]; !ok || !sameElement(item, found) {
			problems = append(problems, "채택 업무 모델의 식별자·의미·책임·근거와 다릅니다: "+area+" "+id(item))
		}
	}
	return problems
}

func orEmpty(text *string) string {
	if text == nil {
		return ""
	}
	return *text
}

// validScope reports whether a work scope keeps the runtime contract's structure and allowed values.
func validScope(scope *cstore.WorkScope) bool {
	data, err := json.Marshal(scope)
	return err == nil && runtime.Validate("workScope", data) == nil
}

func modelOfScope(scope *cstore.WorkScope) *model {
	return &model{
		contexts: scope.Contexts, rules: scope.Rules, steps: scope.Steps, handoffs: scope.Handoffs,
		coverage: []coverage{
			{"contexts", len(scope.Contexts), scope.Coverage.Contexts.Status, scope.Coverage.Contexts.Evidence},
			{"rules", len(scope.Rules), scope.Coverage.Rules.Status, scope.Coverage.Rules.Evidence},
			{"flows", len(scope.Steps), scope.Coverage.Flows.Status, scope.Coverage.Flows.Evidence},
			{"handoffs", len(scope.Handoffs), scope.Coverage.Handoffs.Status, scope.Coverage.Handoffs.Evidence},
		},
	}
}

// Problems validates the business meaning a work scope selects without granting authority or calling a
// provider, and lists what keeps it from code work, each problem once. A missing scope, as historical records
// have, is incomplete. An enabled ontology requires the current adopted model; a disabled one uses only cited
// source bytes. Every affected boundary needs a work unit and a rule, and with the ontology disabled at least
// one of its terms quoted from the fixed source. Meaning that code and approved documents state differently
// is asked as a conflict to decide, not as missing evidence. A request statement may propose rules, flows and
// examples inside an evidenced boundary, or a new boundary with its terms and work; that meaning waits for the
// decision that confirms it, and once ApprovedScope is supplied it must be covered there. Dispatch must first
// compare stored source and model revisions with current canonical state and supply the current snapshot;
// Problems does not fetch the branch.
func Problems(scope *cstore.WorkScope, c Context) []string {
	if scope == nil {
		return []string{"업무 경계·규칙·인계·시나리오를 연결한 작업 범위가 없습니다."}
	}
	if !validScope(scope) {
		return []string{"작업 범위의 구조와 허용된 필드를 확인해야 합니다."}
	}
	files := newIndex(c.Snapshot)
	// Business statements are citable only as meaning evidence; repository-path checks keep using the snapshot.
	meaningFiles := files
	if c.Statement != nil {
		meaningFiles = newIndex(runtime.RuntimeSnapshot{
			SHA: c.Snapshot.SHA, Complete: c.Snapshot.Complete,
			Files: append(slices.Clip(c.Snapshot.Files), *c.Statement),
		})
	}
	stated := func(evidence []cstore.Evidence) bool { return c.Statement != nil && citesStatement(evidence) }
	// A boundary the request proposes, which only a confirmed decision makes work scope.
	proposedContexts := newOrderedSet()
	for _, item := range scope.Contexts {
		if stated(item.Evidence) {
			proposedContexts.add(item.ID)
		}
	}
	pending := func(item element) bool { return stated(item.evidence) && len(item.realizations) == 0 }
	m := modelOfScope(scope)
	terms := make([]concept, len(scope.Concepts))
	for i, item := range scope.Concepts {
		terms[i] = concept{item.ID, &item.ContextID}
	}
	problems := append([]string{}, scope.Uncertainties...)
	problems = append(problems, businessModelProblems(m, terms, nil, meaningFiles, pending)...)
	if c.Statement != nil && slices.ContainsFunc(c.Snapshot.Files, func(file runtime.RuntimeSnapshotFile) bool {
		return file.Path == domain.RequestStatementPath
	}) {
		problems = append(problems, "요청 진술 근거와 같은 저장소 경로가 있어 근거를 구분할 수 없습니다.")
	}
	const statementOnly = "업무 경계·용어·작업 범위는 요청 진술만으로 정할 수 없습니다: "
	for _, item := range scope.Concepts {
		if stated(item.Evidence) && !proposedContexts.has(item.ContextID) {
			problems = append(problems, statementOnly+item.ID)
		}
	}
	for _, item := range scope.WorkUnits {
		if stated(item.Evidence) && !proposedContexts.has(item.ContextID) {
			problems = append(problems, statementOnly+item.ID)
		}
	}
	for _, item := range scope.SharedScope {
		if stated(item.Evidence) {
			problems = append(problems, statementOnly+item.ID)
		}
	}
	contracts := m.contractElements()
	for _, item := range contracts {
		if proposedContexts.has(item.contextID) && !pending(item) {
			problems = append(problems, "제안 업무 경계의 규칙·단계·인계는 요청 진술을 근거로 결정 확인을 기다려야 합니다: "+item.id)
		}
	}
	contexts := map[string]bool{}
	for _, item := range scope.Contexts {
		contexts[item.ID] = true
	}
	rules := map[string]*cstore.BusinessRule{}
	for i := range scope.Rules {
		rules[scope.Rules[i].ID] = &scope.Rules[i]
	}
	steps := map[string]*cstore.BusinessStep{}
	for i := range scope.Steps {
		steps[scope.Steps[i].ID] = &scope.Steps[i]
	}
	handoffs := map[string]*cstore.BusinessHandoff{}
	for i := range scope.Handoffs {
		handoffs[scope.Handoffs[i].ID] = &scope.Handoffs[i]
	}
	units := scope.WorkUnits
	claim := func(label string, evidence []cstore.Evidence, verdict cstore.SourceVerdict) {
		if !meaningFiles.valid(evidence) || verdict == cstore.SourceVerdictUnconfirmed {
			problems = append(problems, "현재 근거 또는 의미 확인이 필요합니다: "+label)
		}
		if verdict == cstore.Conflicting {
			problems = append(problems, ConflictingMeaning(label))
		}
	}
	type claimed struct {
		id       string
		evidence []cstore.Evidence
		verdict  cstore.SourceVerdict
	}
	groups := []struct {
		name  string
		items []claimed
	}{{name: "용어"}, {name: "작업"}, {name: "공통 범위"}, {name: "시나리오"}}
	for _, item := range scope.Concepts {
		groups[0].items = append(groups[0].items, claimed{item.ID, item.Evidence, item.SourceVerdict})
	}
	for _, item := range units {
		groups[1].items = append(groups[1].items, claimed{item.ID, item.Evidence, item.SourceVerdict})
	}
	for _, item := range scope.SharedScope {
		groups[2].items = append(groups[2].items, claimed{item.ID, item.Evidence, item.SourceVerdict})
	}
	for _, item := range scope.Scenarios {
		groups[3].items = append(groups[3].items, claimed{item.ID, item.Evidence, ""})
	}
	for _, group := range groups {
		ids := make([]string, len(group.items))
		for i, item := range group.items {
			ids[i] = item.id
		}
		if !unique(ids) {
			problems = append(problems, group.name+" 식별자가 중복됩니다.")
		}
		for _, item := range group.items {
			claim(group.name+" "+item.id, item.evidence, item.verdict)
		}
	}
	basis := cstore.Source
	if c.OntologyEnabled {
		basis = cstore.TierFactsBoundariesSourceOntology
	}
	if scope.Basis != basis {
		problems = append(problems, BasisChanged)
	}
	if !files.valid(scope.ImportanceEvidence) || c.Importance == cstore.ImportanceUnknown {
		problems = append(problems, ImportanceUnevidenced)
	}
	for _, item := range scope.Concepts {
		rank, known := importanceRank[item.Importance]
		limit, bounded := importanceRank[c.Importance]
		if item.Importance == cstore.ImportanceUnknown || (known && bounded && rank > limit) {
			problems = append(problems, "업무 용어의 중요도를 낮추거나 미확인으로 사용할 수 없습니다: "+item.ID)
		}
	}

	if c.OntologyEnabled {
		ontology := c.Ontology
		if ontology == nil || ontology.Status != cstore.OntologyStatusAdopted || !truthy(ontology.AdoptedBy) ||
			ontology.BaselineID != c.BaselineID || ontology.SourceSHA != c.Snapshot.SHA || ontology.BusinessModel == nil {
			problems = append(problems, ModelNotAdopted)
		} else {
			problems = append(problems, AdoptedMeaningDifferences(*scope, *ontology, stated)...)
			conceptIDs := map[string]bool{}
			for _, item := range ontology.Concepts {
				if contexts[orEmpty(item.ContextID)] {
					conceptIDs[item.ID] = true
				}
			}
			for _, relation := range ontology.Relations {
				if conceptIDs[relation.From] || conceptIDs[relation.To] {
					claim("업무 용어 관계 "+relation.From+" → "+relation.To, relation.Evidence, relation.SourceVerdict)
				}
			}
			problems = append(problems, ontology.Uncertainties...)
		}
	}

	if approved := c.ApprovedScope; approved != nil {
		for _, id := range proposedContexts.order {
			if !approved.ContextIDs[id] {
				problems = append(problems, "승인한 결정이 포함하지 않은 제안 업무 경계입니다: "+id)
			}
		}
		for _, rule := range scope.Rules {
			if pending(element{evidence: rule.Evidence, realizations: rule.Realizations}) && !approved.RuleIDs[rule.ID] {
				problems = append(problems, "승인한 결정이 포함하지 않은 요청 진술 규칙입니다: "+rule.ID)
			}
		}
		for _, handoff := range scope.Handoffs {
			if pending(element{evidence: handoff.Evidence, realizations: handoff.Realizations}) && !approved.HandoffIDs[handoff.ID] {
				problems = append(problems, "승인한 결정이 포함하지 않은 요청 진술 인계입니다: "+handoff.ID)
			}
		}
		for _, step := range scope.Steps {
			if pending(element{evidence: step.Evidence, realizations: step.Realizations}) && (len(step.RuleIDS) == 0 ||
				slices.ContainsFunc(step.RuleIDS, func(id string) bool { return !approved.RuleIDs[id] })) {
				problems = append(problems, "승인한 결정이 포함하지 않은 요청 진술 단계입니다: "+step.ID)
			}
		}
	}
	if len(scope.Rules) == 0 || len(scope.Steps) == 0 || len(units) == 0 {
		problems = append(problems, "영향받는 업무 규칙·단계와 담당 작업을 확인해야 합니다.")
	}
	if len(scope.Scenarios) == 0 {
		problems = append(problems, "업무 규칙과 인계를 관찰할 시나리오가 없습니다.")
	}
	for _, bounded := range scope.Contexts {
		if !slices.ContainsFunc(units, func(unit cstore.WorkUnit) bool { return unit.ContextID == bounded.ID }) ||
			!slices.ContainsFunc(scope.Rules, func(rule cstore.BusinessRule) bool { return rule.ContextID == bounded.ID }) {
			problems = append(problems, "업무 경계의 규칙과 담당 책임이 빠졌습니다: "+bounded.ID)
		}
		// Without an adopted model, each affected boundary is identified by at least one of its own terms quoted
		// from the fixed source. A proposed boundary has no source yet: the request statement evidences it.
		if !c.OntologyEnabled && !proposedContexts.has(bounded.ID) &&
			!slices.ContainsFunc(scope.Concepts, func(item cstore.WorkScopeConcept) bool {
				return item.ContextID == bounded.ID && files.valid(item.Evidence)
			}) {
			problems = append(problems, "업무 경계의 근거 있는 용어가 없습니다: "+bounded.ID)
		}
	}
	for _, rule := range scope.Rules {
		if !slices.ContainsFunc(units, func(unit cstore.WorkUnit) bool {
			return unit.ContextID == rule.ContextID && slices.Contains(unit.RuleIDS, rule.ID)
		}) {
			problems = append(problems, "업무 규칙을 담당하는 작업이 없습니다: "+rule.ID)
		}
		if slices.ContainsFunc(rule.StepIDS, func(id string) bool {
			return steps[id] == nil || !slices.Contains(steps[id].RuleIDS, rule.ID)
		}) {
			problems = append(problems, "업무 규칙과 적용 단계의 대응이 맞지 않습니다: "+rule.ID)
		}
		if !slices.ContainsFunc(scope.Scenarios, func(scenario cstore.BusinessScenario) bool {
			return slices.Contains(scenario.RuleIDS, rule.ID)
		}) {
			problems = append(problems, "업무 규칙의 관찰 시나리오가 없습니다: "+rule.ID)
		}
	}
	for _, step := range scope.Steps {
		if !slices.ContainsFunc(units, func(unit cstore.WorkUnit) bool {
			return unit.ContextID == step.ContextID && slices.Contains(unit.StepIDS, step.ID)
		}) {
			problems = append(problems, "업무 단계를 담당하는 작업이 없습니다: "+step.ID)
		}
	}

	for _, unit := range units {
		problems = append(problems, unitProblems(unit, scope, c.AffectedPaths, contexts, rules, steps, handoffs, files, pending, claim)...)
	}

	for _, handoff := range scope.Handoffs {
		from, to := steps[handoff.FromStepID], steps[handoff.ToStepID]
		if from == nil || to == nil {
			continue
		}
		for _, step := range []*cstore.BusinessStep{from, to} {
			if !slices.ContainsFunc(units, func(unit cstore.WorkUnit) bool {
				return slices.Contains(unit.StepIDS, step.ID) && slices.Contains(unit.HandoffIDS, handoff.ID)
			}) {
				problems = append(problems, "인계를 담당하는 양쪽 작업의 대응이 빠졌습니다: "+handoff.ID+"/"+step.ID)
			}
		}
		if !slices.ContainsFunc(units, func(unit cstore.WorkUnit) bool {
			return slices.Contains(unit.StepIDS, to.ID) && slices.ContainsFunc(unit.Preconditions, func(item cstore.WorkUnitPrecondition) bool {
				return item.StepID == from.ID && item.Condition == handoff.Condition
			})
		}) {
			problems = append(problems, "허용된 인계 조건을 수신 작업의 선행 조건으로 확인해야 합니다: "+handoff.ID)
		}
		if !slices.ContainsFunc(scope.Scenarios, func(scenario cstore.BusinessScenario) bool {
			return slices.Contains(scenario.HandoffIDS, handoff.ID)
		}) {
			problems = append(problems, "인계의 관찰 시나리오가 없습니다: "+handoff.ID)
		}
	}

	for _, shared := range scope.SharedScope {
		ruleContext := func(id string) (string, bool) {
			if rule := rules[id]; rule != nil {
				return rule.ContextID, true
			}
			return "", false
		}
		if len(shared.ContextIDS) == 0 || len(shared.RuleIDS) == 0 || len(shared.AllowedPaths) == 0 ||
			!unique(shared.ContextIDS) || !unique(shared.RuleIDS) || !unique(shared.AllowedPaths) ||
			slices.ContainsFunc(shared.ContextIDS, func(id string) bool { return !contexts[id] }) ||
			slices.ContainsFunc(shared.RuleIDS, func(id string) bool {
				context, _ := ruleContext(id)
				return !slices.Contains(shared.ContextIDS, context)
			}) ||
			slices.ContainsFunc(shared.ContextIDS, func(id string) bool {
				return !slices.ContainsFunc(shared.RuleIDS, func(ruleID string) bool {
					context, ok := ruleContext(ruleID)
					return ok && context == id
				})
			}) ||
			slices.ContainsFunc(shared.AllowedPaths, func(path string) bool { return !slices.Contains(c.AffectedPaths, path) }) {
			problems = append(problems, "공통 범위의 책임·규칙·경로 대응을 확인해야 합니다: "+shared.ID)
		}
	}
	if !unique(c.AffectedPaths) {
		problems = append(problems, "영향 경로가 중복됩니다.")
	}
	for _, path := range c.AffectedPaths {
		owners := newOrderedSet()
		for _, unit := range units {
			if slices.Contains(unit.AllowedPaths, path) {
				owners.add(unit.ContextID)
			}
		}
		if len(owners.order) == 0 {
			problems = append(problems, "영향 경로를 담당하는 작업이 없습니다: "+path)
		}
		if len(owners.order) > 1 && !slices.ContainsFunc(scope.SharedScope, func(shared cstore.SharedWorkScope) bool {
			return slices.Contains(shared.AllowedPaths, path) &&
				!slices.ContainsFunc(owners.order, func(id string) bool { return !slices.Contains(shared.ContextIDS, id) })
		}) {
			problems = append(problems, "공통 변경 경로의 책임과 영향 근거가 빠졌습니다: "+path)
		}
	}
	registered := map[string]int{}
	for _, check := range c.Checks {
		registered[check.Name]++
	}
	for _, scenario := range scope.Scenarios {
		if len(scenario.RuleIDS) == 0 || !unique(scenario.RuleIDS) || !unique(scenario.HandoffIDS) || !unique(scenario.CheckRefs) ||
			slices.ContainsFunc(scenario.RuleIDS, func(id string) bool { return rules[id] == nil }) ||
			slices.ContainsFunc(scenario.HandoffIDS, func(id string) bool { return handoffs[id] == nil }) {
			problems = append(problems, "시나리오의 업무 규칙·인계 대응이 맞지 않습니다: "+scenario.ID)
		}
		// An empty registry retains the existing unknown-check path; a scenario cannot manufacture checks.
		if (len(c.Checks) > 0 && len(scenario.CheckRefs) == 0) ||
			slices.ContainsFunc(scenario.CheckRefs, func(name string) bool { return registered[name] != 1 }) {
			problems = append(problems, "시나리오가 참조하는 등록 검사를 확인해야 합니다: "+scenario.ID)
		}
		// A project with no registered checks may justify a new test by the request statement alone.
		method := files
		if len(c.Checks) == 0 && scenario.Verification.Kind == cstore.NewTest {
			method = meaningFiles
		}
		problems = append(problems, verificationProblems(scenario, files, method)...)
		for _, id := range scenario.HandoffIDS {
			handoff := handoffs[id]
			if handoff == nil {
				continue
			}
			if slices.ContainsFunc([]*cstore.BusinessStep{steps[handoff.FromStepID], steps[handoff.ToStepID]}, func(step *cstore.BusinessStep) bool {
				return step == nil || len(step.RuleIDS) == 0 ||
					slices.ContainsFunc(step.RuleIDS, func(ruleID string) bool { return !slices.Contains(scenario.RuleIDS, ruleID) })
			}) {
				problems = append(problems, "인계 시나리오에 양쪽 업무 규칙이 빠졌습니다: "+scenario.ID+"/"+id)
			}
		}
	}
	return dedupe(problems)
}

// unitProblems judges one work unit: its responsibility context, owned rules and steps, distinct mappings,
// paths within the analysed impact, realizing contracts, preconditions and handoffs.
func unitProblems(
	unit cstore.WorkUnit, scope *cstore.WorkScope, affectedPaths []string, contexts map[string]bool,
	rules map[string]*cstore.BusinessRule, steps map[string]*cstore.BusinessStep, handoffs map[string]*cstore.BusinessHandoff,
	files *index, pending func(element) bool, claim func(string, []cstore.Evidence, cstore.SourceVerdict),
) []string {
	var problems []string
	if !contexts[unit.ContextID] {
		problems = append(problems, "작업의 책임 업무 경계가 없습니다: "+unit.ID)
	}
	if len(unit.RuleIDS) == 0 || len(unit.StepIDS) == 0 ||
		slices.ContainsFunc(unit.RuleIDS, func(id string) bool { return rules[id] == nil || rules[id].ContextID != unit.ContextID }) ||
		slices.ContainsFunc(unit.StepIDS, func(id string) bool { return steps[id] == nil || steps[id].ContextID != unit.ContextID }) {
		problems = append(problems, "작업의 규칙·단계 소유권을 확인해야 합니다: "+unit.ID)
	}
	type condition struct{ step, text string }
	conditions := make([]condition, len(unit.Preconditions))
	for i, item := range unit.Preconditions {
		conditions[i] = condition{item.StepID, item.Condition}
	}
	if !unique(unit.RuleIDS) || !unique(unit.StepIDS) || !unique(unit.HandoffIDS) || !unique(unit.AllowedPaths) || !unique(conditions) {
		problems = append(problems, "작업 범위의 대응이 중복됩니다: "+unit.ID)
	}
	if slices.ContainsFunc(unit.AllowedPaths, func(path string) bool { return !slices.Contains(affectedPaths, path) }) {
		problems = append(problems, "분석한 영향 범위 밖의 작업 경로가 있습니다: "+unit.ID)
	}
	var owned []element
	for _, item := range scope.Rules {
		if slices.Contains(unit.RuleIDS, item.ID) {
			owned = append(owned, element{id: item.ID, evidence: item.Evidence, realizations: item.Realizations})
		}
	}
	for _, item := range scope.Steps {
		if slices.Contains(unit.StepIDS, item.ID) {
			owned = append(owned, element{id: item.ID, evidence: item.Evidence, realizations: item.Realizations})
		}
	}
	for _, item := range scope.Handoffs {
		if item.ContextID == unit.ContextID && slices.Contains(unit.HandoffIDS, item.ID) {
			owned = append(owned, element{id: item.ID, evidence: item.Evidence, realizations: item.Realizations})
		}
	}
	var contracts []cstore.Evidence
	onlyPending := len(owned) > 0
	for _, item := range owned {
		if pending(item) {
			continue
		}
		onlyPending = false
		contracts = append(contracts, item.realizations...)
	}
	mismatched := len(unit.Realizations) > 0
	if !onlyPending {
		mismatched = len(unit.Realizations) == 0 || !everyAccepted(unit.Realizations, files) ||
			!includesEvidence(unit.Realizations, contracts) || !includesEvidence(contracts, unit.Realizations)
	}
	if mismatched {
		problems = append(problems, "작업이 실현할 담당 계약의 대응과 현재 근거를 확인해야 합니다: "+unit.ID)
	}
	for _, precondition := range unit.Preconditions {
		label := unit.ID + "/" + precondition.StepID
		claim("선행 조건 "+label, precondition.Evidence, "")
		if step := steps[precondition.StepID]; step == nil {
			problems = append(problems, "작업의 선행 업무 단계가 없습니다: "+label)
		} else if step.ContextID != unit.ContextID && !slices.ContainsFunc(scope.Handoffs, func(handoff cstore.BusinessHandoff) bool {
			return handoff.FromStepID == precondition.StepID && slices.Contains(unit.StepIDS, handoff.ToStepID) &&
				slices.Contains(unit.HandoffIDS, handoff.ID)
		}) {
			problems = append(problems, "다른 업무 경계의 선행 결과를 받을 인계가 없습니다: "+label)
		}
	}
	for _, id := range unit.StepIDS {
		if step := steps[id]; step != nil {
			for _, predecessor := range step.Predecessors {
				if !slices.ContainsFunc(unit.Preconditions, func(item cstore.WorkUnitPrecondition) bool { return item.StepID == predecessor }) {
					problems = append(problems, "작업의 선행 조건이 빠졌습니다: "+unit.ID+"/"+predecessor)
				}
			}
		}
	}
	for _, id := range unit.HandoffIDS {
		handoff := handoffs[id]
		if handoff == nil || (!slices.Contains(unit.StepIDS, handoff.FromStepID) && !slices.Contains(unit.StepIDS, handoff.ToStepID)) {
			problems = append(problems, fmt.Sprintf("작업의 인계 대응이 맞지 않습니다: %s/%s", unit.ID, id))
		}
	}
	return problems
}

// includesEvidence reports whether actual cites every citation of required.
func includesEvidence(actual, required []cstore.Evidence) bool {
	for _, item := range required {
		if !slices.Contains(actual, item) {
			return false
		}
	}
	return true
}

// verificationProblems judges a scenario's pre-merge method before code work: a checkable method names its
// check, interface or CI and cites the bytes that show it is possible, and a scenario that cannot run before
// merge says why. The basis is the fixed repository snapshot, since a request statement cannot show that a
// check or an interface exists; only a bootstrap project's new test, whose interface the work itself creates,
// may cite the request statement through method. Whether the method passes is decided by the evaluation.
func verificationProblems(scenario cstore.BusinessScenario, files, method *index) []string {
	verification := scenario.Verification
	detail := jsjson.Trim(verification.Detail) != ""
	if verification.Kind == cstore.NotCheckable {
		var problems []string
		if !detail {
			problems = append(problems, "병합 전 검사 불가로 표시한 시나리오의 이유를 확인해야 합니다: "+scenario.ID)
		}
		if len(verification.Evidence) > 0 && !files.valid(verification.Evidence) {
			problems = append(problems, "시나리오의 검사 방법 근거를 현재 저장소에서 확인해야 합니다: "+scenario.ID)
		}
		return problems
	}
	if detail && method.valid(verification.Evidence) {
		return nil
	}
	return []string{"시나리오의 병합 전 검사 방법과 그것이 가능하다는 저장소 근거를 확인해야 합니다: " + scenario.ID}
}

// PreservedChangeProblems lists the scenarios whose expected outcome the request changes but that are marked
// as preserved behavior: a scenario a discrepancy names, which the bug fix restores, and a scenario on a
// business rule or handoff that only the request states, which the new feature or contract change creates. A
// preserved marking would let a probe that already passes on the unchanged base count as executed evidence
// for them, so the control boundary refuses it rather than trusting the model's instructions. An unmarked
// scenario keeps no executed evidence and is not a problem here. Only the work scope and discrepancies are
// read.
func PreservedChangeProblems(analysis cstore.Analysis) []string {
	problems := []string{}
	scope := analysis.WorkScope
	if scope == nil {
		return problems
	}
	stated := map[string]bool{}
	for _, id := range StatedElementIDs(scope) {
		stated[id] = true
	}
	restored := map[string]bool{}
	for _, discrepancy := range analysis.Discrepancies {
		restored[discrepancy.ScenarioID] = true
	}
	for _, scenario := range scope.Scenarios {
		if scenario.Behavior == nil || *scenario.Behavior != cstore.Preserved {
			continue
		}
		if restored[scenario.ID] || slices.ContainsFunc(append(slices.Clip(scenario.RuleIDS), scenario.HandoffIDS...), func(id string) bool { return stated[id] }) {
			problems = append(problems, "복구하거나 새로 만드는 동작을 유지되는 동작으로 표시한 시나리오입니다. 바뀌는 동작으로 표시해야 합니다: "+scenario.ID)
		}
	}
	return problems
}

// BugDiscrepancyProblems lists what keeps an analysis from establishing a bug. Ticket labels and small plans do
// not establish one: each discrepancy must name a scenario of the scope and its distinct owned rules, expect
// the scenario's outcome while observing a different one, cite the rules' Accepted realizing contracts, and
// cite affected code outside them that shows the observed behavior. Only the work scope, discrepancies and
// affected paths are read.
func BugDiscrepancyProblems(analysis cstore.Analysis, snapshot runtime.RuntimeSnapshot) []string {
	if len(analysis.Discrepancies) == 0 {
		return []string{"채택된 계약과 실제 동작의 차이에 대한 근거가 없습니다."}
	}
	files := newIndex(snapshot)
	var problems []string
	for _, discrepancy := range analysis.Discrepancies {
		var scenario *cstore.BusinessScenario
		var rules []cstore.BusinessRule
		if scope := analysis.WorkScope; scope != nil {
			if i := slices.IndexFunc(scope.Scenarios, func(item cstore.BusinessScenario) bool { return item.ID == discrepancy.ScenarioID }); i >= 0 {
				scenario = &scope.Scenarios[i]
			}
			for _, rule := range scope.Rules {
				if slices.Contains(discrepancy.RuleIDS, rule.ID) {
					rules = append(rules, rule)
				}
			}
		}
		if scenario == nil || len(discrepancy.RuleIDS) == 0 || !unique(discrepancy.RuleIDS) || len(rules) != len(discrepancy.RuleIDS) ||
			slices.ContainsFunc(discrepancy.RuleIDS, func(id string) bool { return !slices.Contains(scenario.RuleIDS, id) }) ||
			discrepancy.Expected != scenario.ExpectedOutcome ||
			jsjson.Trim(discrepancy.Expected) == jsjson.Trim(discrepancy.Actual) ||
			!files.valid(discrepancy.Contract) || !everyAccepted(discrepancy.Contract, files) ||
			slices.ContainsFunc(rules, func(rule cstore.BusinessRule) bool {
				return len(rule.Realizations) == 0 || !includesEvidence(discrepancy.Contract, rule.Realizations)
			}) ||
			!files.valid(discrepancy.Evidence) ||
			!slices.ContainsFunc(discrepancy.Evidence, func(item cstore.Evidence) bool {
				return slices.Contains(analysis.AffectedPaths, item.Path) && !files.acceptedContract([]cstore.Evidence{item}) &&
					strings.Contains(item.Quote, discrepancy.Actual)
			}) {
			problems = append(problems, "계약과 실제 동작의 차이 및 복구 시나리오를 확인해야 합니다: "+discrepancy.ScenarioID)
		}
	}
	return dedupe(problems)
}
