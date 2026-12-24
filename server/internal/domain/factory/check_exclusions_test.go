package factory

import (
	"encoding/json"
	"os"
	"testing"
)

// The exclusions and their labels are the TypeScript server's, in its order: testdata/check_exclusions.json is
// the recorded TypeScript behavior.
func TestCheckExclusionLabelsAreTheTypeScriptOnes(t *testing.T) {
	raw, err := os.ReadFile("testdata/check_exclusions.json")
	if err != nil {
		t.Fatal(err)
	}
	var want []struct{ Reason, Label string }
	if err := json.Unmarshal(raw, &want); err != nil {
		t.Fatal(err)
	}
	if len(CheckExclusions) != len(want) || len(CheckExclusionLabels) != len(want) {
		t.Fatalf("%d exclusions and %d labels, want %d", len(CheckExclusions), len(CheckExclusionLabels), len(want))
	}
	for i, item := range want {
		if string(CheckExclusions[i]) != item.Reason {
			t.Errorf("exclusion %d = %s, want %s", i, CheckExclusions[i], item.Reason)
		}
		if got := CheckExclusionLabels[CheckExclusions[i]]; got != item.Label {
			t.Errorf("%s reads %q, want %q", item.Reason, got, item.Label)
		}
	}
}
