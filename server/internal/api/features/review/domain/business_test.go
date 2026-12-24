package reviewdomain

import (
	"encoding/json"
	"strings"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
)

type businessFixture struct {
	Passed []struct {
		Name   string          `json:"name"`
		Run    json.RawMessage `json:"run"`
		Passed bool            `json:"passed"`
	} `json:"passed"`
	Verified []struct {
		Name  string `json:"name"`
		Input struct {
			Analysis         json.RawMessage `json:"analysis"`
			Profile          json.RawMessage `json:"profile"`
			Snapshot         SourceSnapshot  `json:"snapshot"`
			Changes          json.RawMessage `json:"changes"`
			Checks           json.RawMessage `json:"checks"`
			WorkflowComplete bool            `json:"workflowComplete"`
			Assessment       json.RawMessage `json:"assessment"`
			Probes           json.RawMessage `json:"probes"`
			PlanRevision     *float64        `json:"planRevision"`
			Accepted         bool            `json:"accepted"`
		} `json:"input"`
		Output cstore.BusinessVerification `json:"output"`
	} `json:"verified"`
}

func businessCases(t *testing.T) businessFixture {
	var f businessFixture
	fixture(t, "business.json", &f)
	return f
}

func verification(t *testing.T, name string) (cstore.BusinessVerification, cstore.BusinessVerification) {
	t.Helper()
	for _, item := range businessCases(t).Verified {
		if item.Name == name {
			in := item.Input
			return VerifyBusinessChange(BusinessChange{
				Analysis: in.Analysis, Profile: in.Profile, Snapshot: &in.Snapshot, Changes: in.Changes, Checks: in.Checks,
				WorkflowComplete: in.WorkflowComplete, Assessment: in.Assessment, Probes: in.Probes,
				PlanRevision: in.PlanRevision, Accepted: in.Accepted,
			}), item.Output
		}
	}
	t.Fatalf("no recorded verification %q", name)
	return cstore.BusinessVerification{}, cstore.BusinessVerification{}
}

// Runs the TypeScript API produced, and the same runs with one input of their proof changed: a proof
// authorizes delivery exactly when the TypeScript says so, so a TypeScript proof reads the same in Go.
// tests/business-verification.test.ts "rejects reused proof after %s changes", "builds again when an
// evaluation returns no assessment", "does not grant delivery from evaluation evidence bound to a %s",
// "gives a probe that already passes on the base no executed evidence …", "never accepts a failed scenario";
// tests/bootstrap-change.test.ts's bootstrap and registered-check runs.
func TestBusinessVerificationPassedAsTypeScript(t *testing.T) {
	for _, item := range businessCases(t).Passed {
		t.Run(item.Name, func(t *testing.T) {
			if got := BusinessVerificationPassed(item.Run); got != item.Passed {
				t.Errorf("passed %v, want %v", got, item.Passed)
			}
		})
	}
}

// Every recorded verification of the tests is the TypeScript's, digests, reasons and scenarios included.
func TestVerifyBusinessChangeAsTypeScript(t *testing.T) {
	for _, item := range businessCases(t).Verified {
		t.Run(item.Name, func(t *testing.T) {
			got, want := verification(t, item.Name)
			gotJSON, _ := json.Marshal(got)
			wantJSON, _ := json.Marshal(want)
			if string(gotJSON) != string(wantJSON) {
				t.Errorf("verification\n%s\nwant\n%s", gotJSON, wantJSON)
			}
		})
	}
}

func reasons(v cstore.BusinessVerification) string { return strings.Join(v.Reasons, " ") }

// "does not earn business verification by changing the existing verifier %s".
func TestChangingAnExistingVerifierEarnsNoVerification(t *testing.T) {
	for _, item := range businessCases(t).Verified {
		if path, ok := strings.CutPrefix(item.Name, "changing the existing verifier "); ok {
			got, _ := verification(t, item.Name)
			if got.Verdict != cstore.BusinessVerificationVerdictUnknown || !strings.Contains(reasons(got), "기존 검사·CI 근거") {
				t.Errorf("%s: %s, %q", path, got.Verdict, got.Reasons)
			}
		}
	}
}

// "keeps the newly added test-runner, build or CI configuration %s for separate review".
func TestNewCheckConfigurationIsReviewedSeparately(t *testing.T) {
	for _, item := range businessCases(t).Verified {
		if path, ok := strings.CutPrefix(item.Name, "adding the configuration "); ok {
			got, _ := verification(t, item.Name)
			if got.Verdict != cstore.BusinessVerificationVerdictUnknown ||
				!strings.Contains(reasons(got), "새 검사·CI 설정을 별도로 확인해야 합니다: "+path) {
				t.Errorf("%s: %s, %q", path, got.Verdict, got.Reasons)
			}
		}
	}
}

// "still verifies a change that adds the new test case %s".
func TestANewTestCaseStillVerifies(t *testing.T) {
	for _, path := range []string{"tests/order-lookup.test.ts", "spec/order_lookup_spec.rb", "cypress/e2e/lookup.cy.ts"} {
		got, _ := verification(t, "adding the new test case "+path)
		if got.Verdict != cstore.BusinessVerificationVerdictPassed || len(got.Reasons) != 0 {
			t.Errorf("%s: %s, %q", path, got.Verdict, got.Reasons)
		}
	}
}

// "leaves absent scenario evidence unknown even when all registered development checks pass".
func TestAbsentScenarioEvidenceStaysUnknown(t *testing.T) {
	got, _ := verification(t, "absent scenario evidence")
	if got.Verdict != cstore.BusinessVerificationVerdictUnknown || got.Scenarios[0].Status != cstore.BenchmarkArmResultStatusUnknown ||
		!strings.Contains(reasons(got), "필수 업무 시나리오") {
		t.Errorf("%s, %s, %q", got.Verdict, got.Scenarios[0].Status, got.Reasons)
	}
}

// "accepts an explicitly scoped common file while retaining every participating responsibility".
func TestAScopedCommonFileKeepsItsResponsibility(t *testing.T) {
	got, _ := verification(t, "an explicitly scoped common file")
	shared := got.SharedScope[len(got.SharedScope)-1]
	if got.Verdict != cstore.BusinessVerificationVerdictPassed || shared.ID != "shared" ||
		strings.Join(shared.Paths, ",") != "shared/format.ts" || strings.Join(shared.ContextIDS, ",") != "orders" {
		t.Errorf("%s, %+v", got.Verdict, shared)
	}
}

// "rejects overlapping path patterns owned by two contexts without a reviewed common responsibility".
func TestOverlappingContextsNeedACommonResponsibility(t *testing.T) {
	got, _ := verification(t, "overlapping path patterns of two contexts")
	if got.Verdict != cstore.BusinessVerificationVerdictViolated || !strings.Contains(reasons(got), "공통 책임") {
		t.Errorf("%s, %q", got.Verdict, got.Reasons)
	}
}

// tests/bootstrap-change.test.ts "leaves new CI and test configuration of a bootstrap change to its
// reviewers, and keeps it for review otherwise".
func TestABootstrapChangeLeavesItsNewChecksToItsReviewers(t *testing.T) {
	bootstrap, _ := verification(t, "new CI of a bootstrap change")
	if strings.Contains(reasons(bootstrap), ".github/workflows/ci.yml") {
		t.Errorf("bootstrap reasons %q", bootstrap.Reasons)
	}
	registered, _ := verification(t, "new CI of a change with registered checks")
	if !strings.Contains(reasons(registered), "새 검사·CI 설정을 별도로 확인해야 합니다: .github/workflows/ci.yml") {
		t.Errorf("registered-check reasons %q", registered.Reasons)
	}
}

// "takes a new test file outside the reviewed paths as in scope, and an edited existing test as no new test".
func TestANewTestFileIsInScope(t *testing.T) {
	got, _ := verification(t, "a new test file outside the reviewed paths")
	if strings.Contains(reasons(got), "tests/new.test.js") || got.Verdict == cstore.BusinessVerificationVerdictViolated {
		t.Errorf("%s, %q", got.Verdict, got.Reasons)
	}
	edited, _ := verification(t, "an edited existing test outside the reviewed paths")
	if !strings.Contains(reasons(edited), "검토한 업무 범위 밖의 변경입니다: tests/existing.test.js") {
		t.Errorf("edited existing test: %q", edited.Reasons)
	}
}

// "passes a changed-behavior scenario on executed evidence" and the probe outcomes that prove nothing or fail.
func TestProbeReceiptsProveScenarios(t *testing.T) {
	for name, want := range map[string]struct {
		status   cstore.BenchmarkArmResultStatus
		evidence cstore.BusinessVerificationScenarioEvidence
	}{
		"a changed behavior executed by its probe":              {cstore.BenchmarkArmResultStatusPassed, cstore.Executed},
		"a changed behavior failing on both":                    {cstore.BenchmarkArmResultStatusFailed, cstore.None},
		"a changed behavior passing on the base":                {cstore.BenchmarkArmResultStatusUnknown, cstore.None},
		"a changed behavior passing on the base, accepted":      {cstore.BenchmarkArmResultStatusUnknown, cstore.Unexecuted},
		"a receipt of a probe the run did not fix":              {cstore.BenchmarkArmResultStatusUnknown, cstore.None},
		"a preserved behavior failing on the change":            {cstore.BenchmarkArmResultStatusFailed, cstore.None},
		"an unmarked scenario with a passing receipt, accepted": {cstore.BenchmarkArmResultStatusUnknown, cstore.Unexecuted},
	} {
		got, _ := verification(t, name)
		scenario := got.Scenarios[0]
		if scenario.Status != want.status || *scenario.Evidence != want.evidence {
			t.Errorf("%s: %s, %s", name, scenario.Status, *scenario.Evidence)
		}
	}
}
