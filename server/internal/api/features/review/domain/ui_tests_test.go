package reviewdomain

import (
	"encoding/json"
	"testing"
)

// A run's UI test report and fixed UI tests are review evidence only: every recorded run, with a report whose
// candidate failed its UI test and the fixed tests added, may be published and automated exactly when it may
// without them.
func TestAUITestReportNeverChangesWhetherARunIsVerified(t *testing.T) {
	t.Parallel()
	cases := businessCases(t).Passed
	passed := 0
	for _, item := range cases {
		var run map[string]json.RawMessage
		if err := json.Unmarshal(item.Run, &run); err != nil {
			t.Fatal(err)
		}
		run["uiTestReport"] = json.RawMessage(`{"reportId":"report","round":1,"planRevision":1,"status":"ran","skipReason":null,` +
			`"scenarios":[{"scenarioId":"lookup","base":"passed","candidate":"failed","screenshots":1}],"refused":0}`)
		run["evaluationUiTests"] = json.RawMessage(`[{"scenarioId":"lookup","steps":[{"action":"goto","route":"/orders"}]}]`)
		reported, err := json.Marshal(run)
		if err != nil {
			t.Fatal(err)
		}
		if got, want := BusinessVerificationPassed(reported), BusinessVerificationPassed(item.Run); got != want {
			t.Errorf("%s: passed %v with the report, %v without", item.Name, got, want)
		}
		if item.Passed {
			passed++
		}
	}
	if passed == 0 {
		t.Fatal("no recorded run passed")
	}
}
