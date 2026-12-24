package workscope

import (
	"slices"
	"testing"
)

// Ported from tests/bounded-context-ontology.test.ts: reviewed bounded contexts and realizing contracts. The
// API records an ontology candidate as `candidate` only when these problems are empty, and `incomplete`
// otherwise; recording, adoption and the work inputs are the profile feature's.

func TestFixtureOntologyIsReviewable(t *testing.T) {
	// The prepared candidate of every test in the file is recorded as a candidate.
	if problems := result[ontologyResult](t, "ontology/fixture", "ontology").all(); len(problems) != 0 {
		t.Errorf("%q", problems)
	}
}

func TestSameNameConceptsKeepDistinctContexts(t *testing.T) {
	// 'keeps same-name concepts in distinct responsibility contexts and retains their correspondence as evidence'
	if problems := result[ontologyResult](t, "ontology/same-name concepts", "ontology").BusinessModelProblems; len(problems) != 0 {
		t.Errorf("%q", problems)
	}
}

func TestIncompleteBusinessModelIsNotReviewable(t *testing.T) {
	// 'keeps %s incomplete and preserves the previous adopted model and reviewed revision'
	for _, failure := range []string{
		"concept-only", "unknown-context", "duplicate-context", "missing-rule-step", "wrong-realization",
		"conflicting-meaning", "unknown-flow",
	} {
		t.Run(failure, func(t *testing.T) {
			if problems := result[ontologyResult](t, "ontology/"+failure, "ontology").all(); len(problems) == 0 {
				t.Error("no problem keeps the candidate incomplete")
			}
		})
	}
}

func TestUnresolvedContractsReachOnlyTheAffectedContext(t *testing.T) {
	// 'keeps unresolved realizing contracts explicit and propagates them only to the affected context'
	if problems := result[ontologyResult](t, "ontology/unresolved realization", "ontology").all(); len(problems) == 0 {
		t.Error("an unresolved realization leaves the candidate reviewable")
	}
	affected := result[[]string](t, "ontology/unresolved realization orders", "unresolvedBusinessContracts")
	if !slices.Contains(affected, "authorized-lookup: The rule owner needs a reviewed decision.") {
		t.Errorf("%q", affected)
	}
	if unrelated := result[[]string](t, "ontology/unresolved realization unrelated", "unresolvedBusinessContracts"); len(unrelated) != 0 {
		t.Errorf("%q", unrelated)
	}
}

func TestNewSourceIsComparedWithTheHistoricalModel(t *testing.T) {
	// 'compares a new source with the historical model and records %s without replacing the old adoption'
	for _, c := range []struct {
		kind       string
		relocation bool
	}{{"relocation", true}, {"meaning", false}} {
		t.Run(c.kind, func(t *testing.T) {
			name := "ontology/moved source " + c.kind
			if problems := result[ontologyResult](t, name, "ontology").all(); len(problems) != 0 {
				t.Errorf("the new candidate is not reviewable: %q", problems)
			}
			if got := result[relocationResult](t, name, "relocation").relocation(); got != c.relocation {
				t.Errorf("relocation %v", got)
			}
		})
	}
}

func TestRenamedTermIsAMeaningChange(t *testing.T) {
	// 'records a renamed term as a meaning change of the same identity and keeps the earlier adoption and its history'
	if !result[relocationResult](t, "ontology/regenerated", "relocation").relocation() {
		t.Error("regenerating the same model is a meaning change")
	}
	if result[relocationResult](t, "ontology/renamed term", "relocation").relocation() {
		t.Error("a renamed term is a relocation")
	}
}

func TestReviewableCandidatePartsNameTheUnconfirmedPart(t *testing.T) {
	// 'names %s as one unconfirmed part and keeps the candidate unadoptable'
	for _, c := range []struct{ failure, reason string }{
		{"a term citing words absent from the fixed source", "개념의 근거를 고정 소스에서 확인해야 합니다: order"},
		{"a relation citing an outdated digest", "관계의 근거를 고정 소스에서 확인해야 합니다: order -refersTo-> customer"},
		{"a relation naming a missing term", "관계가 가리키는 개념이 없습니다: order -refersTo-> missing"},
		{"a relation stated twice for the same terms and kind", "관계 식별자가 중복됩니다: order -refersTo-> customer"},
	} {
		t.Run(c.failure, func(t *testing.T) {
			if problems := result[ontologyResult](t, "parts/"+c.failure, "ontology").all(); !slices.Equal(problems, []string{c.reason}) {
				t.Errorf("%q", problems)
			}
		})
	}
}

func TestApprovalClaimsInModelTextAreOnlyMeaning(t *testing.T) {
	// 'keeps approval and role claims in model text an unadopted candidate that grants no authority'
	if problems := result[ontologyResult](t, "ontology/claims", "ontology").all(); len(problems) != 0 {
		t.Errorf("%q", problems)
	}
	if result[relocationResult](t, "ontology/claims", "relocation").relocation() {
		t.Error("claims in model text are recorded as a relocation")
	}
}

func TestRelocationEquality(t *testing.T) {
	// describe('relocation equality')
	for _, c := range []struct {
		name       string
		relocation bool
	}{
		{"new file locations", true},          // 'accepts the same meaning and cited bytes at new file locations'
		{"swapped term citations", false},     // 'treats citations swapped between two terms as a meaning change'
		{"swapped realizations", false},       // 'treats realizing contracts swapped between two rules as a meaning change'
		{"citation moved to context", false},  // 'treats a citation moved from a term to its context as a meaning change'
		{"swapped relation citations", false}, // 'treats citations swapped between two relations of the same terms and kind ...'
		{"moved relation citations", true},    // the same test: only the relation citations' files moved
		{"turtle only", false},                // 'treats a change stated only in Turtle or only in importance ...'
		{"importance only", false},            // the same test
		{"reordered", true},                   // element order carries no meaning
	} {
		t.Run(c.name, func(t *testing.T) {
			if got := result[relocationResult](t, "relocation/"+c.name, "relocation").relocation(); got != c.relocation {
				t.Errorf("relocation %v", got)
			}
		})
	}
}
