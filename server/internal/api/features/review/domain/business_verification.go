package reviewdomain

import (
	"encoding/json"
	"slices"

	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/improvement"
	"github.com/haandol/milo/server/internal/domain/reviewtier"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

var (
	// testDirectory are directories that hold tests, test data, snapshots and end-to-end suites across the
	// supported toolchains.
	testDirectory = js.MustRegexp(`(^|\/)(tests?|__tests__|spec|testdata|__snapshots__|__fixtures__|cypress|e2e)(\/|$)`, "")
	// testFile are test sources and their expectations: `*.test.*`, `*.spec.*`, Go `*_test.go`, Ruby
	// `*_spec.rb`, Python `test_*` / `*_test.py`, Cypress `*.cy.*`, snapshot and golden files, and other files
	// named after a test runner.
	testFile = js.MustRegexp(`(?:^|\/)(?:test_[^/]+|[^/]+[._](?:test|spec)\.[^/]+|[^/]+\.cy\.[^/]+|[^/]+\.(?:snap|golden)|[^/]*(?:jest|vitest|pytest|playwright|cypress|mocha|karma)[^/]*)$`, "")
)

func testPath(path string) bool { return testDirectory.Test(path) || testFile.Test(path) }

// profileDigest is the digest of a profile's checks and workflow (the profile's JSON tree).
func profileDigest(profile any) string {
	return hash(jsjson.Obj("checks", member(profile, "checks"), "workflow", member(profile, "workflow")))
}

// decode reads a JSON tree into a Go value; a tree that does not fit leaves the zero value.
func decode(value any, out any) bool {
	if _, undefined := value.(jsjson.Undefined); undefined {
		return false
	}
	return json.Unmarshal(jsjson.MustStringify(value), out) == nil
}

// developmentChecks are a profile's registered checks and a run's results in the runtime contract's form.
func developmentChecks(profile, checks any) ([]domain.DevelopmentCheck, []domain.CheckResult) {
	var registered []domain.DevelopmentCheck
	var results []domain.CheckResult
	decode(member(profile, "checks"), &registered)
	decode(checks, &results)
	return registered, results
}

// BusinessVerificationPassed reports whether a run (its JSON as stored) may be published and automated:
// publication and automation require the same source, scope, workflow and actual results that were checked.
// Historical records without this evidence remain readable but cannot authorize fresh ordinary delivery.
func BusinessVerificationPassed(run json.RawMessage) bool {
	value := tree(run)
	var typed cstore.RunsClass
	if !decode(value, &typed) || typed.BusinessVerification == nil {
		return false
	}
	proof := typed.BusinessVerification
	sourceSHA, _ := member(value, "sourceSha").(string)
	scope := orNull(member(value, "analysisSnapshot", "workScope"))
	changes := member(value, "changes")
	checks := member(value, "checks")
	profile := member(value, "profile")
	registered, results := developmentChecks(profile, checks)
	if proof.Verdict != cstore.BusinessVerificationVerdictPassed ||
		proof.Assessment == nil ||
		proof.Assessment.SourceSHA != sourceSHA ||
		proof.Assessment.ScopeDigest != hash(EvidencePayload(scope)) ||
		proof.Assessment.ChangeDigest != hash(EvidencePayload(changes)) ||
		proof.Assessment.CheckDigest != hash(EvidencePayload(checks)) ||
		proof.SourceSHA != sourceSHA ||
		proof.ChangeDigest != hash(changes) ||
		proof.ScopeDigest != hash(scope) ||
		proof.CheckDigest != hash(checks) ||
		proof.ProfileDigest != profileDigest(profile) ||
		!domain.DevelopmentChecksPassed(registered, results) {
		return false
	}
	var actual []cstore.BusinessScenario
	if analysis, ok := typed.AnalysisSnapshot.Get(); ok && analysis.WorkScope != nil {
		actual = analysis.WorkScope.Scenarios
	}
	if !improvement.ScenariosPreserved(typed.RequiredScenarios, actual) {
		return false
	}
	if !jsjson.Truthy(member(profile, "workflow")) {
		return true
	}
	if !reviewtier.IsWorkflowRun(typed.Kind) {
		return false
	}
	var workflow struct {
		Stages []domain.Stage            `json:"stages"`
		Checks []domain.DevelopmentCheck `json:"checks"`
		Limits runtime.Limits            `json:"limits"`
	}
	var observations []domain.WorkflowObservation
	decode(profile, &workflow)
	decode(member(value, "workflowObservations"), &observations)
	return domain.ValidateWorkflowExecution(domain.WorkflowProfile{
		Stages:   workflow.Stages,
		Checks:   workflow.Checks,
		Limits:   workflow.Limits,
		Workflow: jsjson.MustStringify(member(profile, "workflow")),
	}, domain.Stage(typed.Kind), observations) == nil
}

// BusinessChange is what VerifyBusinessChange judges. The analysis, profile, changes, checks, assessment and
// probes are JSON as the caller holds them, since their digests are digests of exactly that JSON: an empty
// value is absent.
type BusinessChange struct {
	// The analysis the run fixed: its business scope and scenarios.
	Analysis json.RawMessage
	Profile  json.RawMessage
	Snapshot *SourceSnapshot
	// The change's files ([]FileChange) and the results of its registered checks ([]CheckResult).
	Changes json.RawMessage
	Checks  json.RawMessage
	// Whether the required execution evidence of actual inputs, outputs and handoffs is complete.
	WorkflowComplete bool
	// The independent evaluation's assessment (BusinessAssessment), when it returned one.
	Assessment json.RawMessage
	// Probes fixed for the plan revision ([]EvaluationProbe); absent on its first evaluation, which fixes the
	// assessment's own.
	Probes json.RawMessage
	// The plan revision the change is evaluated against; an assessment of another revision proves nothing.
	PlanRevision *float64
	// The evaluation accepted the scenarios no plan could execute as unexecuted.
	Accepted bool
}

func matchesAny(path string, patterns []string) bool {
	return slices.ContainsFunc(patterns, func(pattern string) bool { return domain.MatchesPath(path, pattern) })
}

// VerifyBusinessChange verifies scope membership and every frozen scenario's registered checks on the actual
// returned change, and each scenario's execution evidence from the evaluation's receipts. The evaluation never
// saw the code, so a scenario is met only by a receipt of its fixed probe; one the evaluation accepted without
// any (accepted, no plan could execute it) is left unconfirmed as unexecuted and does not keep the change from
// passing. The checks that earn ordinary delivery cannot be weakened by the same change: changing or deleting
// an existing test, test data or snapshot, and changing, deleting or adding CI, build or test-runner
// configuration (see domain.IsCheckConfigurationPath) or the program a registered check runs, keeps the
// result unknown for separate review. Adding a new test case stays allowed. An empty or unsupported case stays
// unknown. A bootstrap change (no registered check) has no check to earn or weaken: a scenario is met by its
// execution evidence alone and the checks, CI and test configuration it brings in are left to the people who
// review its draft, so its passing verdict never makes it ordinary (see BusinessVerificationPassed).
func VerifyBusinessChange(input BusinessChange) cstore.BusinessVerification {
	analysisTree := tree(input.Analysis)
	profileTree := tree(input.Profile)
	changesTree := tree(input.Changes)
	checksTree := tree(input.Checks)
	var analysis cstore.Analysis
	var profile cstore.Profile
	var changes []cstore.FileChange
	var checks []cstore.CheckResult
	hasAnalysis := decode(analysisTree, &analysis) && analysisTree != nil
	decode(profileTree, &profile)
	decode(changesTree, &changes)
	decode(checksTree, &checks)
	registered, results := developmentChecks(profileTree, checksTree)
	var independent *cstore.BusinessAssessment
	if assessmentTree := tree(input.Assessment); assessmentTree != nil {
		independent = &cstore.BusinessAssessment{}
		decode(assessmentTree, independent)
	}
	bootstrap := len(profile.Checks) == 0
	scopeTree := orNull(member(analysisTree, "workScope"))
	result := cstore.BusinessVerification{
		SourceSHA:     input.Snapshot.SHA,
		ScopeDigest:   hash(scopeTree),
		ChangeDigest:  hash(changesTree),
		CheckDigest:   hash(checksTree),
		ProfileDigest: profileDigest(profileTree),
		Verdict:       cstore.BusinessVerificationVerdictUnknown,
		Reasons:       []string{},
		WorkUnits:     []cstore.BusinessVerificationWorkUnit{},
		SharedScope:   []cstore.BusinessVerificationSharedScope{},
		Scenarios:     []cstore.BusinessVerificationScenario{},
		Assessment:    independent,
	}
	scope := analysis.WorkScope
	if !hasAnalysis || scope == nil || analysis.SourceSHA != input.Snapshot.SHA {
		result.Reasons = append(result.Reasons, "현재 변경에 고정한 업무 범위·시나리오가 없습니다.")
		return result
	}
	if len(changes) == 0 {
		result.Reasons = append(result.Reasons, "업무 동작에 반영할 실제 변경이 없습니다.")
	}
	// A new test file the base lacked changes no behavior, and a build that changes code must add one, so it
	// is in scope wherever the repository keeps its tests; check configuration is not.
	addedTests := domain.AddedTestPaths(input.Snapshot, changes)
	var unexpected []string
	for _, change := range changes {
		if addedTests[change.Path] && !domain.IsCheckConfigurationPath(change.Path) {
			continue
		}
		inUnit := slices.ContainsFunc(scope.WorkUnits, func(unit cstore.WorkUnit) bool { return matchesAny(change.Path, unit.AllowedPaths) })
		inShared := slices.ContainsFunc(scope.SharedScope, func(shared cstore.SharedWorkScope) bool {
			return matchesAny(change.Path, shared.AllowedPaths)
		})
		if !inUnit && !inShared {
			unexpected = append(unexpected, change.Path)
		}
	}
	if len(unexpected) > 0 {
		result.Verdict = cstore.BusinessVerificationVerdictViolated
		for _, path := range unexpected {
			result.Reasons = append(result.Reasons, "검토한 업무 범위 밖의 변경입니다: "+path)
		}
	}
	for _, change := range changes {
		var owners []string
		for _, unit := range scope.WorkUnits {
			if matchesAny(change.Path, unit.AllowedPaths) && !slices.Contains(owners, unit.ContextID) {
				owners = append(owners, unit.ContextID)
			}
		}
		if len(owners) > 1 && !slices.ContainsFunc(scope.SharedScope, func(shared cstore.SharedWorkScope) bool {
			return matchesAny(change.Path, shared.AllowedPaths) &&
				!slices.ContainsFunc(owners, func(id string) bool { return !slices.Contains(shared.ContextIDS, id) })
		}) {
			result.Verdict = cstore.BusinessVerificationVerdictViolated
			result.Reasons = append(result.Reasons, "여러 업무 경계의 공통 책임을 검토해야 합니다: "+change.Path)
		}
	}
	var changedVerification []string
	for _, change := range changes {
		original := find(input.Snapshot, change.Path)
		// A syntax-check operand is the implementation under test, not the verifier's program.
		registeredInput := slices.ContainsFunc(profile.Checks, func(check cstore.DevelopmentCheck) bool {
			operand := false
			for i := 0; i < 2 && i < len(check.Command); i++ {
				operand = operand || check.Command[i] == change.Path || check.Command[i] == "./"+change.Path
			}
			return operand && !slices.ContainsFunc(check.Command, func(argument string) bool {
				return slices.Contains([]string{"--check", "-c", "-e", "--eval"}, argument)
			})
		})
		// Configuration and verifier programs decide what the checks do, so adding one is reviewed as well.
		configuration := registeredInput || domain.IsCheckConfigurationPath(change.Path)
		if original == nil {
			if configuration {
				changedVerification = append(changedVerification, "새 검사·CI 설정을 별도로 확인해야 합니다: "+change.Path)
			}
			continue
		}
		sameContent := (original.Content == nil) == (change.Content == nil) &&
			(original.Content == nil || *original.Content == *change.Content)
		executable := original.Mode != nil && *original.Mode == runtime.The100755
		if (configuration || testPath(change.Path)) &&
			(!sameContent || string(original.Encoding) != string(change.Encoding) ||
				(change.Executable != nil && executable != *change.Executable)) {
			changedVerification = append(changedVerification, "기존 검사·CI 근거의 변경을 별도로 확인해야 합니다: "+change.Path)
		}
	}
	if !bootstrap {
		result.Reasons = append(result.Reasons, changedVerification...)
	}
	pathsIn := func(patterns []string) []string {
		paths := []string{}
		for _, change := range changes {
			if matchesAny(change.Path, patterns) {
				paths = append(paths, change.Path)
			}
		}
		return paths
	}
	for _, unit := range scope.WorkUnits {
		result.WorkUnits = append(result.WorkUnits, cstore.BusinessVerificationWorkUnit{
			ID: unit.ID, ContextID: unit.ContextID, Paths: pathsIn(unit.AllowedPaths), RuleIDS: unit.RuleIDS,
			HandoffIDS: unit.HandoffIDS,
		})
	}
	for _, shared := range scope.SharedScope {
		result.SharedScope = append(result.SharedScope, cstore.BusinessVerificationSharedScope{
			ID: shared.ID, ContextIDS: shared.ContextIDS, Responsibility: shared.Responsibility,
			Paths: pathsIn(shared.AllowedPaths), RuleIDS: shared.RuleIDS,
		})
	}
	bound := independent != nil &&
		independent.SourceSHA == input.Snapshot.SHA &&
		independent.ScopeDigest == hash(EvidencePayload(scopeTree)) &&
		independent.ChangeDigest == hash(EvidencePayload(changesTree)) &&
		independent.CheckDigest == hash(EvidencePayload(checksTree)) &&
		(input.PlanRevision == nil || independent.PlanRevision == *input.PlanRevision)
	if !bound {
		result.Reasons = append(result.Reasons, "같은 변경과 계획으로 실행한 평가 근거가 없습니다.")
	}
	probes, _ := tree(input.Probes).([]any)
	if len(probes) == 0 {
		probes, _ = member(tree(input.Assessment), "probes").([]any)
	}
	for _, scenario := range scope.Scenarios {
		var registeredChecks []cstore.DevelopmentCheck
		for _, check := range profile.Checks {
			if slices.Contains(scenario.CheckRefs, check.Name) {
				registeredChecks = append(registeredChecks, check)
			}
		}
		actual := []cstore.CheckResult{}
		for _, check := range checks {
			if slices.Contains(scenario.CheckRefs, check.Name) {
				actual = append(actual, check)
			}
		}
		known := len(scenario.CheckRefs) == 0
		if !bootstrap {
			known = len(scenario.CheckRefs) > 0 && !slices.ContainsFunc(scenario.CheckRefs, func(name string) bool {
				return !slices.ContainsFunc(registeredChecks, func(check cstore.DevelopmentCheck) bool { return check.Name == name })
			})
		}
		// Only a receipt of exactly the fixed probe counts; a probe the run did not fix proves nothing.
		var receipt *cstore.ProbeReceipt
		if bound {
			if at := slices.IndexFunc(probes, func(probe any) bool { return member(probe, "scenarioId") == scenario.ID }); at >= 0 {
				digest := hash(EvidencePayload(probes[at]))
				for i := range independent.Receipts {
					if item := &independent.Receipts[i]; item.ScenarioID == scenario.ID && item.Digest == digest {
						receipt = item
						break
					}
				}
			}
		}
		behavior := runtime.TicketReviewScenarioBehavior("")
		if scenario.Behavior != nil {
			behavior = runtime.TicketReviewScenarioBehavior(*scenario.Behavior)
		}
		var runtimeReceipt *runtime.ProbeReceipt
		if receipt != nil {
			runtimeReceipt = &runtime.ProbeReceipt{}
			decode(treeOf(receipt), runtimeReceipt)
		}
		executed := domain.ProbeEvidence(behavior, runtimeReceipt)
		if executed == domain.ProbeFailed {
			outcome := "변경 전 통과, 변경 후 실패"
			if behavior == runtime.Changed {
				outcome = "변경 전과 변경 후 모두 실패"
			}
			result.Reasons = append(result.Reasons, "업무 시나리오 "+scenario.ID+"의 평가 프로브가 기대 결과를 확인하지 못했습니다: "+outcome)
		}
		scenarioRegistered, scenarioResults := developmentChecks(jsjson.Obj("checks", treeOf(registeredChecks)), treeOf(actual))
		checked := known && domain.ChangeChecksHeld(scenarioRegistered, scenarioResults)
		met := checked && executed == domain.ProbeExecuted
		// Accepted without execution evidence: its checks passed, nothing failed, and no plan could execute it.
		unexecuted := !met && bound && input.Accepted && checked && executed == domain.ProbeNone
		status := cstore.BenchmarkArmResultStatusUnknown
		if met {
			status = cstore.BenchmarkArmResultStatusPassed
		} else if executed == domain.ProbeFailed || slices.ContainsFunc(actual, func(check cstore.CheckResult) bool {
			return check.Status == cstore.BenchmarkArmResultStatusFailed
		}) {
			status = cstore.BenchmarkArmResultStatusFailed
		}
		evidence := cstore.None
		if met {
			evidence = cstore.Executed
		} else if unexecuted {
			evidence = cstore.Unexecuted
		}
		var shown *cstore.TicketReviewScenarioBehavior
		if scenario.Behavior != nil && *scenario.Behavior != "" {
			shown = scenario.Behavior
		}
		result.Scenarios = append(result.Scenarios, cstore.BusinessVerificationScenario{
			ID: scenario.ID, Criterion: scenario.Criterion, Input: scenario.Input,
			ExpectedOutcome: scenario.ExpectedOutcome, Behavior: shown, RuleIDS: scenario.RuleIDS,
			HandoffIDS: scenario.HandoffIDS, CheckRefs: scenario.CheckRefs, Status: status, Checks: actual,
			Evidence: &evidence, Probe: receipt,
		})
	}
	if !input.WorkflowComplete {
		result.Reasons = append(result.Reasons, "실제 입력·결과·인계의 필수 실행 근거가 미완료입니다.")
	}
	if !domain.ChangeChecksHeld(registered, results) {
		result.Reasons = append(result.Reasons, "같은 변경의 모든 필수 등록 검사가 확인되지 않았습니다.")
	}
	if len(result.Scenarios) == 0 || slices.ContainsFunc(result.Scenarios, func(scenario cstore.BusinessVerificationScenario) bool {
		return scenario.Status != cstore.BenchmarkArmResultStatusPassed &&
			!(scenario.Status == cstore.BenchmarkArmResultStatusUnknown && *scenario.Evidence == cstore.Unexecuted)
	}) {
		result.Reasons = append(result.Reasons, "필수 업무 시나리오의 검사 결과가 미확인 또는 실패입니다.")
	}
	if result.Verdict != cstore.BusinessVerificationVerdictViolated && len(changes) > 0 && len(result.Reasons) == 0 {
		result.Verdict = cstore.BusinessVerificationVerdictPassed
	}
	return result
}
