package improvement

import (
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
)

// business-verification.test.ts: keeps the behavior marking of a required scenario fixed across iterations.
func TestScenariosPreservedKeepsTheBehaviorMarking(t *testing.T) {
	changed, preserved := cstore.Changed, cstore.Preserved
	required := cstore.BusinessScenario{
		ID:              "lookup",
		Source:          cstore.SourceRequest,
		Criterion:       "Only authorized users read an order.",
		Input:           "An authorized lookup.",
		ExpectedOutcome: "The permitted order.",
		Behavior:        &changed,
		RuleIDS:         []string{"rule"},
		HandoffIDS:      []string{},
		CheckRefs:       []string{"test"},
		Evidence:        []cstore.Evidence{},
		Verification:    cstore.ScenarioVerification{Source: cstore.SourceRequest, Kind: cstore.RegisteredCheck, Detail: "test", Evidence: []cstore.Evidence{}},
	}
	same := required
	same.Behavior = &changed
	if !ScenariosPreserved([]cstore.BusinessScenario{required}, []cstore.BusinessScenario{same}) {
		t.Error("the same scenario is not preserved")
	}
	remarked := required
	remarked.Behavior = &preserved
	if ScenariosPreserved([]cstore.BusinessScenario{required}, []cstore.BusinessScenario{remarked}) {
		t.Error("a changed marking is preserved")
	}
	unmarked := required
	unmarked.Behavior = nil
	if ScenariosPreserved([]cstore.BusinessScenario{required}, []cstore.BusinessScenario{unmarked}) {
		t.Error("a dropped marking is preserved")
	}
	// A later iteration may mark a scenario that an earlier one left unmarked.
	if !ScenariosPreserved([]cstore.BusinessScenario{unmarked}, []cstore.BusinessScenario{required}) {
		t.Error("a new marking is not preserved")
	}
}
