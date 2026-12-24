package workscope

import (
	"slices"
	"testing"
)

// Ported from tests/context-analysis.test.ts: an analysis scoped to evidenced business responsibilities. Each
// case judges the analysis candidate the TypeScript test feeds the API, with the rules this package owns.

func TestSameNameBoundariesWithOwnedContractsAreReady(t *testing.T) {
	// 'returns same-name contexts, owned contracts, shared responsibility and handoff scenarios through HTTP'
	for _, name := range []string{"analysis/ready ontology true", "analysis/ready ontology false"} {
		if problems := result[analysisResult](t, name, "analysis").all(); len(problems) != 0 {
			t.Errorf("%s: %q", name, problems)
		}
	}
	// The adopted model the analysis is judged against is itself reviewable.
	if problems := result[ontologyResult](t, "analysis/adopted model", "ontology").all(); len(problems) != 0 {
		t.Errorf("adopted model: %q", problems)
	}
}

func TestIncompleteOrContradictoryAnalysisNamesItsReason(t *testing.T) {
	// 'retains %s as clarification with its reasons and original request'. "unknown target" is left to the
	// analysis feature: its reason, an affected path absent from the fixed source, is not a work scope rule.
	for _, c := range []struct{ name, reason string }{
		{"legacy output without scope", "작업 범위"},
		{"unknown context", "업무 경계"},
		{"prototype-named context", "업무 경계"},
		{"unknown rule", "규칙"},
		{"wrong same-name meaning", "채택 모델"},
		{"conflicting responsibility", "의미"},
		{"missing rule owner", "담당"},
		{"unknown handoff", "인계"},
		{"missing adopted handoff", "인계"},
		{"missing receiver handoff", "양쪽"},
		{"weakened handoff precondition", "인계 조건"},
		{"missing precondition", "선행 조건"},
		{"unresolved realization", "실현"},
		{"wrong owned realization", "담당 계약"},
		{"missing shared responsibility", "공통 변경"},
		{"missing scenarios", "시나리오"},
		{"unknown scenario rule", "시나리오"},
		{"unknown scenario handoff", "시나리오"},
		{"missing scenario rule coverage", "업무 규칙"},
		{"missing scenario handoff coverage", "인계의 관찰"},
		{"unregistered verification command", "등록 검사"},
		{"stale scope evidence", "근거"},
		{"unknown importance", "중요도"},
		{"lowered adopted importance", "중요도"},
		{"missing importance evidence", "중요도"},
		{"unowned target", "담당하는 작업"},
		{"missing discrepancy", "실제 동작"},
		{"fabricated actual behavior", "실제 동작"},
		{"unchanged actual outcome", "실제 동작"},
		{"unknown discrepancy scenario", "복구 시나리오"},
	} {
		t.Run(c.name, func(t *testing.T) {
			if problems := result[analysisResult](t, "analysis/"+c.name, "analysis").all(); !contains(problems, c.reason) {
				t.Errorf("the problems do not name %q: %q", c.reason, problems)
			}
		})
	}
}

func TestCandidateUncertaintyStaysBesideScopeProblems(t *testing.T) {
	// 'retains candidate uncertainty alongside new scope problems ...'; keeping the candidate's own
	// uncertainty in the analysis is the analysis feature's.
	problems := result[analysisResult](t, "analysis/retained uncertainty", "analysis").WorkScopeProblems
	for _, want := range []string{"The event translation needs confirmation.", "업무 규칙과 인계를 관찰할 시나리오가 없습니다."} {
		if !hasProblem(problems, want) {
			t.Errorf("missing %q in %q", want, problems)
		}
	}
}

func TestSourceModeKeepsUnknownRulesAndOmittedHandoffsUnresolved(t *testing.T) {
	// 'keeps source-mode unknown rules and omitted cross-context handoffs unresolved without invoking ontology'
	problems := result[analysisResult](t, "analysis/source-mode unknown rule", "analysis").all()
	for _, want := range []string{"인계", "업무 의미"} {
		if !contains(problems, want) {
			t.Errorf("the problems do not name %q: %q", want, problems)
		}
	}
}

func TestEnabledOntologyNeedsTheAdoptedModel(t *testing.T) {
	// 'does not fall back to source claims while ontology is enabled without an adopted model'
	if problems := result[analysisResult](t, "analysis/enabled without adopted model", "analysis").all(); !contains(problems, "채택 업무 모델") {
		t.Errorf("%q", problems)
	}
	// 'surfaces stale adopted model evidence even when the selected names and source citations still parse'
	if problems := result[[]string](t, "analysis/stale adopted model", "workScopeProblems"); !contains(problems, "채택 업무 모델") {
		t.Errorf("%q", problems)
	}
}

func TestEachBoundaryNamesAnEvidencedTermWithoutAnOntology(t *testing.T) {
	// 'keeps a source-mode analysis with %s in clarification'
	missingTerm := func(id string) string { return "업무 경계의 근거 있는 용어가 없습니다: " + id }
	for _, c := range []struct {
		name    string
		missing []string
	}{
		{"no term at all", []string{"orders", "shipping"}},
		{"a term for only one of its boundaries", []string{"shipping"}},
		{"a term whose quote the fixed source does not contain", []string{"shipping"}},
	} {
		t.Run(c.name, func(t *testing.T) {
			problems := result[analysisResult](t, "terms/"+c.name, "analysis").all()
			for _, id := range []string{"orders", "shipping"} {
				if hasProblem(problems, missingTerm(id)) != slices.Contains(c.missing, id) {
					t.Errorf("%s: %q", id, problems)
				}
			}
		})
	}
	// 'accepts a source-mode analysis that quotes a term for every affected boundary'
	if problems := result[analysisResult](t, "analysis/ready ontology false", "analysis").all(); len(problems) != 0 {
		t.Errorf("%q", problems)
	}
}

func TestConflictingMeaningAsksForADecision(t *testing.T) {
	// 'asks for a decision on %s whose meaning conflicts, unlike one whose meaning is only unconfirmed'
	for _, c := range []struct{ name, label, unconfirmed string }{
		{"a rule", "authorized-lookup", "업무 의미의 근거 확인이 필요합니다: authorized-lookup"},
		{"a work unit", "작업 restore-lookup", "현재 근거 또는 의미 확인이 필요합니다: 작업 restore-lookup"},
	} {
		t.Run(c.name, func(t *testing.T) {
			conflicting := result[analysisResult](t, "meaning/"+c.name+" conflicting", "analysis").all()
			if !hasProblem(conflicting, ConflictingMeaning(c.label)) || hasProblem(conflicting, c.unconfirmed) {
				t.Errorf("conflicting: %q", conflicting)
			}
			unconfirmed := result[analysisResult](t, "meaning/"+c.name+" unconfirmed", "analysis").all()
			if !hasProblem(unconfirmed, c.unconfirmed) || hasProblem(unconfirmed, ConflictingMeaning(c.label)) {
				t.Errorf("unconfirmed: %q", unconfirmed)
			}
		})
	}
}

// Ported from tests/business-feedback-loop.test.ts: business rules stated only by the request.

func TestStatedRuleWaitsForTheDecisionThatCarriesIt(t *testing.T) {
	// 'routes a request-stated rule to an exact decision and starts code work only after its approval'
	analysis := result[analysisResult](t, "stated rule/analysis", "analysis")
	if len(analysis.WorkScopeProblems) != 0 || len(analysis.PreservedChangeProblems) != 0 {
		t.Errorf("the analysis is not recorded without questions: %+v", analysis)
	}
	// A stated element is what turns the request into a contract change.
	if len(analysis.StatedElementIDs) == 0 {
		t.Error("no stated element")
	}
	without := result[[]string](t, `stated rule/approved []`, "workScopeProblems")
	if !contains(without, "승인한 결정이 포함하지 않은 요청 진술 규칙입니다: refund-window") {
		t.Errorf("%q", without)
	}
	if with := result[[]string](t, `stated rule/approved ["refund-window"]`, "workScopeProblems"); len(with) != 0 {
		t.Errorf("%q", with)
	}
}

func TestScenarioOnAStatedRuleIsChangedBehavior(t *testing.T) {
	// 'treats a scenario on a request-stated rule marked %s as the behavior the contract change creates'
	refusal := "복구하거나 새로 만드는 동작을 유지되는 동작으로 표시한 시나리오입니다. 바뀌는 동작으로 표시해야 합니다: refund-day-10"
	if preserved := result[analysisResult](t, "stated rule/marked preserved", "analysis").PreservedChangeProblems; !hasProblem(preserved, refusal) {
		t.Errorf("preserved: %q", preserved)
	}
	changed := result[analysisResult](t, "stated rule/marked changed", "analysis")
	if len(changed.WorkScopeProblems) != 0 || len(changed.PreservedChangeProblems) != 0 {
		t.Errorf("changed: %+v", changed)
	}
}

func TestApprovedDecisionMustCarryTheStatedRule(t *testing.T) {
	// 'does not start code work for a request-stated rule that the approved decision omits, even when recorded
	// as ready': the admission refuses it because the approved decision carries only the lookup rule.
	if analysis := result[analysisResult](t, "kept and stated/analysis", "analysis"); len(analysis.WorkScopeProblems) != 0 {
		t.Errorf("%q", analysis.WorkScopeProblems)
	}
	if problems := result[[]string](t, "kept and stated/approved lookup only", "workScopeProblems"); !hasProblem(problems, "승인한 결정이 포함하지 않은 요청 진술 규칙입니다: refund-window") {
		t.Errorf("%q", problems)
	}
}

func TestStatedHandoffNeedsAnApprovedDecisionThatCarriesIt(t *testing.T) {
	// 'starts code work for a request-stated handoff only with an approved decision that carries it'
	if analysis := result[analysisResult](t, "stated handoff/analysis", "analysis"); len(analysis.WorkScopeProblems) != 0 {
		t.Errorf("%q", analysis.WorkScopeProblems)
	}
	without := result[[]string](t, `stated handoff/approved []`, "workScopeProblems")
	if !slices.Equal(without, []string{"승인한 결정이 포함하지 않은 요청 진술 인계입니다: refund-approval"}) {
		t.Errorf("%q", without)
	}
	if with := result[[]string](t, `stated handoff/approved ["refund-approval"]`, "workScopeProblems"); len(with) != 0 {
		t.Errorf("%q", with)
	}
}

func TestStatementCannotEvidenceAnExistingBoundary(t *testing.T) {
	// 'rejects a request statement used as an existing bounded context whose rules the repository realizes'
	problems := result[analysisResult](t, "stated existing context", "analysis").all()
	if !contains(problems, "제안 업무 경계의 규칙·단계·인계는 요청 진술을 근거로 결정 확인을 기다려야 합니다:") {
		t.Errorf("%q", problems)
	}
}

func TestProposedBoundaryIsConfirmedThroughItsDecision(t *testing.T) {
	// 'confirms a business boundary only the request proposes through its decision before code work, ontology %s'
	for _, enabled := range []string{"false", "true"} {
		t.Run(enabled, func(t *testing.T) {
			name := "proposed boundary ontology " + enabled
			analysis := result[analysisResult](t, name+"/analysis", "analysis")
			if len(analysis.WorkScopeProblems) != 0 || len(analysis.PreservedChangeProblems) != 0 {
				t.Errorf("%+v", analysis)
			}
			if !slices.Equal(analysis.ProposedContextIDs, []string{"refunds"}) {
				t.Errorf("proposed %q", analysis.ProposedContextIDs)
			}
			if without := result[[]string](t, name+"/approved []", "workScopeProblems"); !hasProblem(without, "승인한 결정이 포함하지 않은 제안 업무 경계입니다: refunds") {
				t.Errorf("%q", without)
			}
			if with := result[[]string](t, name+`/approved ["refunds"]`, "workScopeProblems"); len(with) != 0 {
				t.Errorf("%q", with)
			}
		})
	}
	// A proposed boundary the adopted model lacks is a meaning change still to confirm, not a difference; read
	// as unproposed, it differs from the adopted model.
	if differences := result[[]string](t, "proposed boundary ontology true", "adoptedMeaningDifferences"); len(differences) != 0 {
		t.Errorf("%q", differences)
	}
	if differences := result[[]string](t, "proposed boundary ontology true/unproposed", "adoptedMeaningDifferences"); len(differences) == 0 {
		t.Error("an unproposed boundary the adopted model lacks is no difference")
	}
}

func TestMissingScopeAndMalformedScopeAreIncomplete(t *testing.T) {
	if problems := Problems(nil, Context{}); !slices.Equal(problems, []string{"업무 경계·규칙·인계·시나리오를 연결한 작업 범위가 없습니다."}) {
		t.Errorf("%q", problems)
	}
	f := cases(t)
	var scope analysisArgs
	for _, c := range f.Cases {
		if c.Name == "analysis/ready ontology false" && c.Call == "analysis" {
			decode(t, c.Args, &scope)
		}
	}
	malformed := *scope.Analysis.WorkScope
	malformed.Scenarios = append(slices.Clip(malformed.Scenarios), malformed.Scenarios[0])
	malformed.Scenarios[len(malformed.Scenarios)-1].Input = "   "
	if problems := Problems(&malformed, f.context(t, scope.Context)); !slices.Equal(problems, []string{"작업 범위의 구조와 허용된 필드를 확인해야 합니다."}) {
		t.Errorf("a blank scenario input passes the structure: %q", problems)
	}
}
