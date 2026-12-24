package factoryloopdomain

import (
	"encoding/json"
	"strings"
	"testing"

	profiledomain "github.com/haandol/milo/server/internal/api/features/profile/domain"
	cstore "github.com/haandol/milo/server/internal/contract/store"
)

// The enforcement of improvement points (docs/adr/projects/evolution: every profile improvement point has one
// enforcement kind, derived from what its batch changes; a cause a guidance fix did not stop needs a check).

func enforcementBase() string {
	return definition("checks:\n  - name: guide\n    command: [node, scripts/guide-check.mjs]")
}

func enforcementOf(t *testing.T, changes ...cstore.FileChange) ChangeEnforcement {
	t.Helper()
	base := snapshotOf(map[string]string{"MILO.md": enforcementBase(), "scripts/guide-check.mjs": "check()\n", "AGENTS.md": "Rules.\n"})
	_, enforced := ImprovementChanges(base, changes, checks([]string{"test", "node", "--test"}), profiledomain.ParseDefinition)
	return enforced
}

func planned(id string, check *string, required bool) cstore.ImprovementPoint {
	point := cstore.ImprovementPoint{ID: id, Cause: cstore.InstructionIgnored, RequestIDS: []string{"r-1", "r-2"},
		Proposal: cstore.ImprovementPointProposal{RegisteredCheck: check}}
	if required {
		point.CheckRequired = &required
	}
	return point
}

func TestDerivesTheEnforcementFromWhatTheChangesWriteNotFromTheProposal(t *testing.T) {
	claim := str("A lint rule checks the layer imports.")
	point := planned("p-1", claim, false)
	// A new check registered in MILO.md is a registered check.
	added := enforcementOf(t, fileChange("MILO.md", str(definition(
		"checks:\n  - name: guide\n    command: [node, scripts/guide-check.mjs]\n  - name: layers\n    command: [node, scripts/layers.mjs]"))),
		fileChange("scripts/layers.mjs", str("process.exit(0)\n")))
	equal(t, added, ChangeEnforcement{Added: []string{"layers"}, Harness: []string{}})
	equal(t, EnforcedPoint(point, added), cstore.Registered)
	// Changing the script an existing registered check runs is a harness check.
	harness := enforcementOf(t, fileChange("scripts/guide-check.mjs", str("check()\nlayers()\n")))
	equal(t, harness, ChangeEnforcement{Added: []string{}, Harness: []string{"guide"}})
	equal(t, EnforcedPoint(point, harness), cstore.HarnessCheck)
	// A point that claims a check while the changes only write guidance is guidance: the claim alone is no check.
	guidance := enforcementOf(t, fileChange("AGENTS.md", str("Rules.\nKeep the layers apart.\n")),
		fileChange("MILO.md", str(definition("checks:\n  - name: guide\n    command: [node, scripts/guide-check.mjs]",
			"Work carefully.\nKeep the layers apart."))))
	equal(t, guidance, ChangeEnforcement{Added: []string{}, Harness: []string{}})
	equal(t, EnforcedPoint(point, guidance), cstore.Guidance)
	// A point that plans guidance stays guidance even beside a check another point added.
	equal(t, EnforcedPoint(planned("p-2", nil, false), added), cstore.Guidance)
	// Removing a file a check runs enforces nothing.
	equal(t, enforcementOf(t, fileChange("scripts/guide-check.mjs", nil)), ChangeEnforcement{Added: []string{}, Harness: []string{}})
}

func TestBuildsAgainAPointNeedingACheckThatOnlyGuidanceEnforces(t *testing.T) {
	required := planned("p-1", str("A lint rule checks the layer imports."), true)
	points := []cstore.ImprovementPoint{required, planned("p-2", nil, false)}
	guidance := enforcementOf(t, fileChange("AGENTS.md", str("Rules.\nKeep the layers apart.\n")))
	problems := UnenforcedPoints(points, guidance)
	if len(problems) != 1 || !strings.Contains(problems[0], "p-1") {
		t.Fatalf("problems %v, want one for p-1", problems)
	}
	equal(t, UnenforcedPoints(points, enforcementOf(t, fileChange("scripts/guide-check.mjs", str("layers()\n")))), []string{})
}

func TestReadsAPointRecordedWithoutAKindAsItsProposalPlans(t *testing.T) {
	var old []cstore.ImprovementPoint
	// Points as the previous release wrote them: no enforcement, no checkRequired.
	raw := `[{"id":"p-1","cause":"instruction_ignored","requestIds":["r-1"],"proposal":{"before":"b","after":"a","reason":"r","registeredCheck":"lint","noCheckReason":null}},` +
		`{"id":"p-2","cause":"environment_gap","requestIds":["r-2"],"proposal":{"before":"b","after":"a","reason":"r","registeredCheck":null,"noCheckReason":"none"}},` +
		`{"id":"p-3","cause":"environment_gap","requestIds":["r-3"]}]`
	if err := json.Unmarshal([]byte(raw), &old); err != nil {
		t.Fatal(err)
	}
	equal(t, EnforcementOf(old[0]), cstore.Registered)
	equal(t, EnforcementOf(old[1]), cstore.Guidance)
	equal(t, EnforcementOf(old[2]), cstore.Guidance)
	equal(t, GuidanceOnly(old), 2)
	equal(t, UnenforcedPoints(old, ChangeEnforcement{}), []string{})
	lines := EnforcementLines(old)
	equal(t, lines[len(lines)-1], "지침 문장만으로 고친 개선점: 2개")
}

func TestLeavesAGuidanceProposalForACauseNeedingACheckOutOfTheBatchForTheAdministrator(t *testing.T) {
	cause := cstore.InstructionIgnored
	review := &cstore.Review{
		Evidence: cstore.ReviewEvidence{Pattern: &cstore.ReviewEvidencePattern{
			Causes:              []cstore.Cause{cstore.InstructionIgnored, cstore.EnvironmentGap},
			CheckRequiredCauses: []cstore.Cause{cstore.InstructionIgnored},
			Findings: []cstore.PatternEvidenceFinding{
				{ReviewID: "r", FindingID: "f1", RequestID: "req-a", Cause: cstore.InstructionIgnored},
				{ReviewID: "r", FindingID: "f2", RequestID: "req-b", Cause: cstore.EnvironmentGap},
			},
		}},
		Assessment: &cstore.ReviewAssessment{
			Findings: []cstore.ReviewFinding{{ID: "a", Cause: &cause}, {ID: "b", Cause: ptr(cstore.EnvironmentGap)}},
			Proposals: []cstore.ReviewProposal{
				{ID: "unchecked", Target: cstore.EvolutionTargetKindProfile, FindingIDS: []string{"a"}, NoCheckReason: str("Only a person sees it.")},
				{ID: "checked", Target: cstore.EvolutionTargetKindProfile, FindingIDS: []string{"a"}, RegisteredCheck: str("lint")},
				{ID: "other", Target: cstore.EvolutionTargetKindProfile, FindingIDS: []string{"b"}, NoCheckReason: str("No check fits.")},
			},
		},
	}
	points := ImprovementPoints(review)
	ids := []string{}
	for _, point := range points {
		ids = append(ids, point.ID)
	}
	equal(t, ids, []string{"checked", "other"})
	if points[0].CheckRequired == nil || !*points[0].CheckRequired || points[1].CheckRequired != nil {
		t.Fatalf("checkRequired %v %v, want only the escalated cause's point", points[0].CheckRequired, points[1].CheckRequired)
	}
	equal(t, *points[0].Enforcement, cstore.Registered)
	equal(t, *points[1].Enforcement, cstore.Guidance)
	equal(t, AwaitingAdministrator(review), []cstore.Cause{cstore.InstructionIgnored})
	// Without the escalation the guidance proposal is an ordinary point.
	review.Evidence.Pattern.CheckRequiredCauses = nil
	equal(t, len(ImprovementPoints(review)), 3)
	equal(t, AwaitingAdministrator(review), []cstore.Cause{})
}

func TestMeasuresTheGuidanceShareAndTheRunsAnAddedCheckFailedInTheWindow(t *testing.T) {
	guidance, registered := cstore.Guidance, cstore.Registered
	evolution := "e-1"
	at := 1_000.0
	batch := cstore.RunsClass{ID: "batch", Kind: cstore.RunKindChange, Improvement: &cstore.RunImprovement{
		EvolutionID:     &evolution,
		EnforcingChecks: []string{"layers"},
		Points: []cstore.ImprovementPoint{
			{ID: "p-1", Enforcement: &registered}, {ID: "p-2", Enforcement: &guidance}, {ID: "p-3"},
		},
	}}
	request := "req"
	run := func(id string, created, updated float64, status cstore.RunStatus, check string, result cstore.BenchmarkArmResultStatus) cstore.RunsClass {
		return cstore.RunsClass{ID: id, Kind: cstore.RunKindChange, RequestID: &request, Status: status, CreatedAt: created, UpdatedAt: updated,
			Checks: []cstore.CheckResult{{Name: check, Status: result}}}
	}
	records := LoopRecords{Runs: []cstore.RunsClass{
		batch,
		run("failed-on-added", 1_100, 1_200, cstore.RunStatusFailed, "layers", cstore.BenchmarkArmResultStatusFailed),
		run("failed-elsewhere", 1_100, 1_200, cstore.RunStatusFailed, "test", cstore.BenchmarkArmResultStatusFailed),
		run("before-activation", 900, 1_200, cstore.RunStatusFailed, "layers", cstore.BenchmarkArmResultStatusFailed),
		run("passed", 1_100, 1_200, cstore.RunStatusCompleted, "layers", cstore.BenchmarkArmResultStatusPassed),
	}}
	evolutions := []cstore.Evolution{{ID: evolution, Status: cstore.EvolutionStatusAdopted, AdoptedAt: &at}}
	measure := EnforcementMeasureOf(records, evolutions, 0, 2_000)
	// p-3 was recorded without a kind and plans no registered check: guidance.
	if measure.Points != 3 || measure.Guidance != 2 || measure.GuidanceShare == nil || *measure.GuidanceShare != 2.0/3 || measure.CheckFailures != 1 {
		t.Fatalf("measure %+v", measure)
	}
	// A window without the activation counts no points; the failure in it still counts.
	later := EnforcementMeasureOf(records, evolutions, 1_100, 2_000)
	if later.Points != 0 || later.GuidanceShare != nil || later.CheckFailures != 1 {
		t.Fatalf("measure %+v", later)
	}
}
