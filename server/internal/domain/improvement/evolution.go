package improvement

import (
	"slices"

	cstore "github.com/haandol/milo/server/internal/contract/store"
)

// ScenariosPreserved reports whether later scenarios keep every required one: for each required scenario one
// with the same id, success condition, input and expected outcome, the same behavior marking when the required
// one is marked, and every rule, handoff and check reference the required one names. Later iterations may add
// scenarios, references and a marking; the original observable criteria cannot disappear or shrink.
func ScenariosPreserved(required, actual []cstore.BusinessScenario) bool {
	for _, old := range required {
		if !slices.ContainsFunc(actual, func(next cstore.BusinessScenario) bool { return keeps(old, next) }) {
			return false
		}
	}
	return true
}

func keeps(old, next cstore.BusinessScenario) bool {
	if next.ID != old.ID || next.Criterion != old.Criterion || next.Input != old.Input ||
		next.ExpectedOutcome != old.ExpectedOutcome {
		return false
	}
	if old.Behavior != nil && (next.Behavior == nil || *next.Behavior != *old.Behavior) {
		return false
	}
	return contains(next.RuleIDS, old.RuleIDS) && contains(next.HandoffIDS, old.HandoffIDS) &&
		contains(next.CheckRefs, old.CheckRefs)
}

// contains reports whether every id is among the ids.
func contains(ids, every []string) bool {
	for _, id := range every {
		if !slices.Contains(ids, id) {
			return false
		}
	}
	return true
}
