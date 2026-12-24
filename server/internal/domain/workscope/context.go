package workscope

import (
	"slices"
	"strings"

	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// ConceptEvidenceProblems lists the concepts and relations of an ontology that cannot be reviewed as stated,
// one id-qualified entry each: a concept whose cited evidence is not exactly in the fixed source, a relation
// stated more than once for the same two concepts and kind, a relation that names a missing concept, or a
// relation whose evidence is not in the fixed source. Duplicate concept ids are reported once, a repeated
// relation once per concept pair and kind. Only the ontology's concepts and relations are read.
func ConceptEvidenceProblems(ontology cstore.Ontology, snapshot runtime.RuntimeSnapshot) []string {
	files := newIndex(snapshot)
	ids := map[string]bool{}
	for _, concept := range ontology.Concepts {
		ids[concept.ID] = true
	}
	problems := []string{}
	if len(ids) != len(ontology.Concepts) {
		problems = append(problems, "개념 식별자가 중복됩니다.")
	}
	for _, concept := range ontology.Concepts {
		if !files.valid(concept.Evidence) {
			problems = append(problems, "개념의 근거를 고정 소스에서 확인해야 합니다: "+concept.ID)
		}
	}
	seen := map[string]int{}
	for _, relation := range ontology.Relations {
		label := relation.From + " -" + string(relation.Kind) + "-> " + relation.To
		if seen[label] == 1 {
			problems = append(problems, "관계 식별자가 중복됩니다: "+label)
		}
		seen[label]++
		if !ids[relation.From] || !ids[relation.To] {
			problems = append(problems, "관계가 가리키는 개념이 없습니다: "+label)
		} else if !files.valid(relation.Evidence) {
			problems = append(problems, "관계의 근거를 고정 소스에서 확인해야 합니다: "+label)
		}
	}
	return problems
}

// ConflictingMeaning is the question asked when the cited code and approved documents state a business
// meaning differently. It names the conflict and the decision to confirm, unlike a meaning that merely lacks
// evidence, and no code work may settle the meaning before that decision.
func ConflictingMeaning(label string) string {
	return "코드와 승인 문서가 이 업무 의미를 서로 다르게 말합니다. 어느 의미를 따를지 결정으로 확인해야 합니다: " + label
}

// element is a business context, rule, step or handoff as the business model rules read it. A context has no
// realizations, responsibility context or unresolved reason.
type element struct {
	id, contextID string
	evidence      []cstore.Evidence
	realizations  []cstore.Evidence
	verdict       cstore.SourceVerdict
	unresolved    *string
}

// model is a business model, or the business meaning a work scope selects, as the rules read it.
type model struct {
	contexts []cstore.BoundedContext
	rules    []cstore.BusinessRule
	steps    []cstore.BusinessStep
	handoffs []cstore.BusinessHandoff
	coverage []coverage
}

// coverage is one analysis area of a business model: its name and the status and evidence it is claimed with.
type coverage struct {
	area     string
	size     int
	status   cstore.SStatus
	evidence []cstore.Evidence
}

// concept is a business term as the business model rules read it: its id and, when it names one, its context.
type concept struct {
	id        string
	contextID *string
}

func modelOf(m *cstore.BusinessModel) *model {
	if m == nil {
		return nil
	}
	return &model{
		contexts: m.Contexts, rules: m.Rules, steps: m.Steps, handoffs: m.Handoffs,
		coverage: []coverage{
			{"contexts", len(m.Contexts), m.Coverage.Contexts.Status, m.Coverage.Contexts.Evidence},
			{"rules", len(m.Rules), m.Coverage.Rules.Status, m.Coverage.Rules.Evidence},
			{"flows", len(m.Steps), m.Coverage.Flows.Status, m.Coverage.Flows.Evidence},
			{"handoffs", len(m.Handoffs), m.Coverage.Handoffs.Status, m.Coverage.Handoffs.Evidence},
		},
	}
}

func (m *model) contractElements() []element {
	var items []element
	for _, rule := range m.rules {
		items = append(items, element{rule.ID, rule.ContextID, rule.Evidence, rule.Realizations, rule.SourceVerdict, rule.UnresolvedReason})
	}
	for _, step := range m.steps {
		items = append(items, element{step.ID, step.ContextID, step.Evidence, step.Realizations, step.SourceVerdict, step.UnresolvedReason})
	}
	for _, handoff := range m.handoffs {
		items = append(items, element{handoff.ID, handoff.ContextID, handoff.Evidence, handoff.Realizations, handoff.SourceVerdict, handoff.UnresolvedReason})
	}
	return items
}

func (m *model) elements() []element {
	items := make([]element, 0, len(m.contexts))
	for _, context := range m.contexts {
		items = append(items, element{id: context.ID, evidence: context.Evidence, verdict: context.SourceVerdict})
	}
	return append(items, m.contractElements()...)
}

func conceptsOf(concepts []cstore.OntologyConcept) []concept {
	items := make([]concept, len(concepts))
	for i, item := range concepts {
		items[i] = concept{item.ID, item.ContextID}
	}
	return items
}

func truthy(text *string) bool { return text != nil && *text != "" }

// BusinessModelProblems lists what keeps an ontology's business model from being reviewed: a missing model,
// missing or repeated identities, evidence not exactly in the fixed source, conflicting or unconfirmed meaning,
// terms outside a known context, a correspondence within one meaning, rules, steps and handoffs without a
// responsibility context or an Accepted realizing contract, mismatched rules, steps, flows and handoffs, and
// an analysis area whose coverage is unknown or contradicts its elements. Names and directory structure never
// fill a missing boundary or mapping. Each problem is listed once. Only the ontology's concepts, relations and
// business model are read.
func BusinessModelProblems(ontology cstore.Ontology, snapshot runtime.RuntimeSnapshot) []string {
	return businessModelProblems(modelOf(ontology.BusinessModel), conceptsOf(ontology.Concepts), ontology.Relations, newIndex(snapshot), nil)
}

// businessModelProblems judges a model; pending marks the rules, steps and handoffs whose realizing contract
// waits for an approved decision rather than an existing ADR.
func businessModelProblems(m *model, concepts []concept, relations []cstore.OntologyRelation, files *index, pending func(element) bool) []string {
	if m == nil {
		return []string{"업무 경계·규칙·흐름·인계의 검토 범위를 확인해야 합니다."}
	}
	var problems []string
	contexts := map[string]bool{}
	for _, context := range m.contexts {
		contexts[context.ID] = true
	}
	if len(contexts) == 0 || len(contexts) != len(m.contexts) {
		problems = append(problems, "업무 경계 식별자가 없거나 중복됩니다.")
	}
	steps := map[string]*cstore.BusinessStep{}
	for i := range m.steps {
		steps[m.steps[i].ID] = &m.steps[i]
	}
	rules := map[string]*cstore.BusinessRule{}
	for i := range m.rules {
		rules[m.rules[i].ID] = &m.rules[i]
	}
	elements := m.elements()
	ids := make([]string, len(elements))
	for i, item := range elements {
		ids[i] = item.id
	}
	if !unique(ids) {
		problems = append(problems, "업무 요소 식별자가 중복됩니다.")
	}
	for _, item := range elements {
		if !files.valid(item.evidence) || item.verdict == cstore.SourceVerdictUnconfirmed {
			problems = append(problems, "업무 의미의 근거 확인이 필요합니다: "+item.id)
		}
		if item.verdict == cstore.Conflicting {
			problems = append(problems, ConflictingMeaning(item.id))
		}
	}
	for _, item := range concepts {
		if !truthy(item.contextID) || !contexts[*item.contextID] {
			problems = append(problems, "개념의 소속 업무 경계가 미확인입니다: "+item.id)
		}
	}
	// A concept's context as a JavaScript Map lookup reads it: absent for an unknown concept or one without a
	// context, the later concept of a repeated id winning.
	members := map[string]*string{}
	for _, item := range concepts {
		members[item.id] = item.contextID
	}
	sameMember := func(a, b string) bool {
		left, right := members[a], members[b]
		if left == nil || right == nil {
			return left == nil && right == nil
		}
		return *left == *right
	}
	for _, relation := range relations {
		if relation.Kind == cstore.CorrespondsTo && sameMember(relation.From, relation.To) {
			problems = append(problems, "대응 관계의 서로 다른 업무 의미를 확인해야 합니다: "+relation.From)
		}
	}
	for _, item := range m.contractElements() {
		if !contexts[item.contextID] {
			problems = append(problems, "책임 업무 경계가 없습니다: "+item.id)
		}
		if pending != nil && pending(item) {
			continue
		}
		if len(item.realizations) == 0 {
			if truthy(item.unresolved) {
				problems = append(problems, "실현할 계약을 확인해야 합니다: "+item.id+" · "+*item.unresolved)
			} else {
				problems = append(problems, "실현할 계약 또는 미확인 이유가 없습니다: "+item.id)
			}
		} else if truthy(item.unresolved) || !everyAccepted(item.realizations, files) {
			problems = append(problems, "관련 ADR의 정확한 계약과 현재 근거를 확인해야 합니다: "+item.id)
		}
	}
	for _, rule := range m.rules {
		if len(rule.StepIDS) == 0 || slices.ContainsFunc(rule.StepIDS, func(id string) bool { return steps[id] == nil }) {
			problems = append(problems, "규칙이 적용되는 업무 단계가 미확인입니다: "+rule.ID)
		}
	}
	for _, step := range m.steps {
		if slices.ContainsFunc(step.RuleIDS, func(id string) bool {
			return rules[id] == nil || !slices.Contains(rules[id].StepIDS, step.ID)
		}) {
			problems = append(problems, "업무 단계와 규칙의 대응이 맞지 않습니다: "+step.ID)
		}
		if slices.ContainsFunc(step.Predecessors, func(id string) bool {
			return steps[id] == nil || steps[id].ProcessID != step.ProcessID
		}) {
			problems = append(problems, "업무 흐름의 선행 단계가 맞지 않습니다: "+step.ID)
		}
	}
	for _, handoff := range m.handoffs {
		from, to := steps[handoff.FromStepID], steps[handoff.ToStepID]
		if from == nil || to == nil || handoff.ContextID != from.ContextID {
			problems = append(problems, "사건 인계의 책임과 대상이 미확인입니다: "+handoff.ID)
		}
	}
	for _, area := range m.coverage {
		if !files.valid(area.evidence) || area.status == cstore.SStatusUnknown ||
			(area.status == cstore.NotApplicable && (area.size != 0 || area.area == "contexts")) ||
			(area.status == cstore.Complete && area.size == 0) {
			problems = append(problems, "업무 모델의 분석 범위가 미확인입니다: "+area.area)
		}
	}
	return dedupe(problems)
}

// everyAccepted reports whether each citation on its own is evidence from an Accepted decision.
func everyAccepted(evidence []cstore.Evidence, files *index) bool {
	for _, item := range evidence {
		if !files.acceptedContract([]cstore.Evidence{item}) {
			return false
		}
	}
	return true
}

// UnresolvedBusinessContracts lists the affected contexts' rules, steps and handoffs whose realizing contract
// is missing or unresolved, as "id: reason", so a consumer cannot infer an execution grant from an adopted
// model. An element without a reason reads "실현 계약 미확인".
func UnresolvedBusinessContracts(m cstore.BusinessModel, contextIDs []string) []string {
	problems := []string{}
	for _, item := range modelOf(&m).contractElements() {
		if !slices.Contains(contextIDs, item.contextID) || (len(item.realizations) > 0 && !truthy(item.unresolved)) {
			continue
		}
		reason := "실현 계약 미확인"
		if item.unresolved != nil {
			reason = *item.unresolved
		}
		problems = append(problems, item.id+": "+reason)
	}
	return problems
}

// canonicalTurtle is Turtle with line endings, trailing whitespace and blank lines normalized. Every statement,
// identifier and literal stays significant, so any change of the native model is a meaning change.
func canonicalTurtle(turtle string) string {
	turtle = strings.ReplaceAll(turtle, "\r\n", "\n")
	turtle = strings.ReplaceAll(turtle, "\r", "\n")
	var lines []string
	for _, line := range strings.Split(turtle, "\n") {
		if line = jsjson.TrimEnd(line); line != "" {
			lines = append(lines, line)
		}
	}
	return strings.Join(lines, "\n")
}

// OntologyMeaning is the business meaning a relocation must preserve exactly, as one comparable text: the
// concepts, relations and business model with their identities, names, meanings, importance, verdicts,
// responsibilities, flows and mapping reasons, plus the native Turtle. Element and list order carry no
// meaning. Cited evidence and realizing contracts are compared separately by SameOntologyEvidence. Coverage
// is left out: in a reviewable model its status follows from the element counts and its reason describes the
// analysis, while its citations are compared. Lists compare as JSON writes them, so a nil list (null) is not an
// empty one; values decoded from a record or candidate never hold nil lists.
func OntologyMeaning(ontology cstore.Ontology) string {
	var business any
	if ontology.BusinessModel != nil {
		business = jsValue(ontology.BusinessModel)
	}
	meaning := jsjson.Obj("concepts", jsValue(ontology.Concepts), "relations", jsValue(ontology.Relations), "businessModel", business)
	return stringify(jsjson.Obj(
		"model", canonical(meaning, "evidence", "realizations", "turtle", "coverage"),
		"turtle", canonicalTurtle(ontology.Turtle),
	))
}

// SameOntologyEvidence reports whether every element keeps the same cited bytes and quotations, so only file
// locations may differ. Each concept (by id), relation (by its two concepts, kind, meaning and verdict),
// business context, rule, step and handoff (by area and id) and coverage area is compared on its own, with
// evidence and realizing contracts kept apart. Moving a citation from one element to another, or a contract
// from one rule to another, is therefore a change, even between relations a malformed candidate states for
// the same two concepts and kind.
func SameOntologyEvidence(before, after cstore.Ontology) bool {
	return slices.Equal(evidenceReferences(before), evidenceReferences(after))
}

func cited(evidence []cstore.Evidence) []string {
	items := make([]string, len(evidence))
	for i, item := range evidence {
		items[i] = stringify([]any{item.Digest, item.Quote})
	}
	slices.SortFunc(items, js.CompareUTF16)
	return items
}

func evidenceReferences(ontology cstore.Ontology) []string {
	var entries []string
	for _, item := range ontology.Concepts {
		entries = append(entries, stringify([]any{"concept", item.ID, cited(item.Evidence)}))
	}
	for _, item := range ontology.Relations {
		entries = append(entries, stringify([]any{
			"relation", item.From, string(item.Kind), item.To, item.Meaning, string(item.SourceVerdict), cited(item.Evidence),
		}))
	}
	if m := ontology.BusinessModel; m != nil {
		for _, item := range m.Contexts {
			entries = append(entries, stringify([]any{"contexts", item.ID, cited(item.Evidence)}))
		}
		area := func(name string, items []element) {
			for _, item := range items {
				entries = append(entries, stringify([]any{name, item.id, cited(item.evidence), cited(item.realizations)}))
			}
		}
		contracts := modelOf(m).contractElements()
		area("rules", contracts[:len(m.Rules)])
		area("steps", contracts[len(m.Rules):len(m.Rules)+len(m.Steps)])
		area("handoffs", contracts[len(m.Rules)+len(m.Steps):])
		for _, item := range modelOf(m).coverage {
			entries = append(entries, stringify([]any{"coverage", item.area, cited(item.evidence)}))
		}
	}
	slices.SortFunc(entries, js.CompareUTF16)
	return entries
}
