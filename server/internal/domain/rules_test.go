package domain

import (
	"errors"
	"fmt"
	"math"
	"testing"

	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
)

func TestIdentifiesACheckByItsNameAndCommand(t *testing.T) {
	if got := CheckIdentity("test", []string{"node", "--test"}); got != `["test",["node","--test"]]` {
		t.Fatalf("identity = %s", got)
	}
	if CheckIdentity("a b", []string{"c"}) == CheckIdentity("a", []string{"b", "c"}) {
		t.Fatal("different checks share an identity")
	}
	if got := CheckIdentity("<&>", nil); got != `["<&>",[]]` {
		t.Fatalf("identity = %s", got)
	}
}

func TestHoldsChangeChecksOnlyWhenEveryRegisteredOccurrencePassed(t *testing.T) {
	integration := DevelopmentCheck{Name: "test", Command: []string{"node", "--test", "integration.js"}}
	registered := []DevelopmentCheck{fixtureChecks[0], integration, fixtureChecks[0]}
	if !ChangeChecksHeld(registered, passedResults(registered)) {
		t.Fatal("passed results of every occurrence do not hold")
	}
	if ChangeChecksHeld(registered, passedResults([]DevelopmentCheck{fixtureChecks[0], integration, integration})) {
		t.Fatal("a duplicate of another occurrence stood in for a missing one")
	}
	if ChangeChecksHeld(registered, passedResults(registered[:2])) {
		t.Fatal("a missing occurrence held")
	}
	failed := passedResults(registered)
	exit := int64(1)
	failed[1].Status, failed[1].ExitCode = runtime.ProbeReceiptBaseStatusFailed, &exit
	if ChangeChecksHeld(registered, failed) {
		t.Fatal("a failed occurrence held")
	}
	unknown := passedResults(registered)
	unknown[0].ExitCode = nil
	if ChangeChecksHeld(registered, unknown) {
		t.Fatal("a passed result without exit code held")
	}
	if !ChangeChecksHeld(nil, nil) {
		t.Fatal("a bootstrap change without results does not hold")
	}
	if ChangeChecksHeld(nil, passedResults(fixtureChecks)) {
		t.Fatal("a bootstrap change with an unregistered result held")
	}
	if DevelopmentChecksPassed(nil, nil) {
		t.Fatal("no registered check passed")
	}
}

// The checks a run recorded pass as the registered checks' results do: every occurrence passed with exit code
// 0, which a recorded exit code that is not a whole number never is.
func TestRecordedChecksPassedReadsTheStoredResults(t *testing.T) {
	registered := []cstore.DevelopmentCheck{{Name: "test", Command: []string{"npm", "test"}}, {Name: "lint", Command: []string{"npm", "run", "lint"}}}
	results := func(exits ...float64) []cstore.CheckResult {
		out := make([]cstore.CheckResult, len(registered))
		for i, check := range registered {
			exit := exits[i]
			out[i] = cstore.CheckResult{Name: check.Name, Command: check.Command, ExitCode: &exit, Status: "passed"}
		}
		return out
	}
	if !RecordedChecksPassed(registered, results(0, 0)) {
		t.Fatal("passed results do not pass")
	}
	if negative := math.Copysign(0, -1); !RecordedChecksPassed(registered, results(0, negative)) {
		t.Fatal("an exit code of -0, which JavaScript reads as 0, does not pass")
	}
	for name, recorded := range map[string][]cstore.CheckResult{
		"a fractional exit code":  results(0, 0.5),
		"a failing exit code":     results(0, 1),
		"a missing occurrence":    results(0, 0)[:1],
		"no exit code":            func() []cstore.CheckResult { r := results(0, 0); r[1].ExitCode = nil; return r }(),
		"a result that failed":    func() []cstore.CheckResult { r := results(0, 0); r[0].Status = "failed"; return r }(),
		"another check's command": func() []cstore.CheckResult { r := results(0, 0); r[1].Command = []string{"npm", "test"}; return r }(),
	} {
		if RecordedChecksPassed(registered, recorded) {
			t.Errorf("%s passed", name)
		}
	}
	if RecordedChecksPassed(nil, nil) {
		t.Fatal("no registered check passed")
	}
}

func TestProvesAScenarioOnlyByTheExpectedProbeOutcomes(t *testing.T) {
	receipt := func(base, candidate runtime.ProbeReceiptBaseStatus) *runtime.ProbeReceipt {
		return &runtime.ProbeReceipt{
			Base:      runtime.ProbeReceiptBase{Status: base},
			Candidate: runtime.ProbeReceiptCandidate{Status: candidate},
		}
	}
	passed, failed, unknown := runtime.ProbeReceiptBaseStatusPassed, runtime.ProbeReceiptBaseStatusFailed, runtime.ProbeReceiptBaseStatusUnknown
	cases := []struct {
		behavior        runtime.TicketReviewScenarioBehavior
		base, candidate runtime.ProbeReceiptBaseStatus
		want            ProbeProof
	}{
		{runtime.Changed, failed, passed, ProbeExecuted},
		{runtime.Changed, failed, failed, ProbeFailed},
		{runtime.Changed, passed, passed, ProbeNone},
		{runtime.Changed, passed, failed, ProbeNone},
		{runtime.Changed, unknown, passed, ProbeNone},
		{runtime.Changed, failed, unknown, ProbeNone},
		{runtime.Preserved, passed, passed, ProbeExecuted},
		{runtime.Preserved, passed, failed, ProbeFailed},
		{runtime.Preserved, failed, passed, ProbeNone},
		{runtime.Preserved, failed, failed, ProbeNone},
		{runtime.Preserved, passed, unknown, ProbeNone},
		{"", failed, passed, ProbeNone},
	}
	for _, c := range cases {
		if got := ProbeEvidence(c.behavior, receipt(c.base, c.candidate)); got != c.want {
			t.Errorf("%q %s→%s = %s, want %s", c.behavior, c.base, c.candidate, got, c.want)
		}
	}
	if got := ProbeEvidence(runtime.Changed, nil); got != ProbeNone {
		t.Errorf("no receipt = %s", got)
	}
}

func TestCitesTheRequestTitleAndBodyAsItsStatement(t *testing.T) {
	if got := RequestStatementText("Fix", "Repair the guide."); got != "Fix\n\nRepair the guide." {
		t.Fatalf("statement = %q", got)
	}
	if RequestStatementPath != "milo://request" {
		t.Fatalf("statement path = %q", RequestStatementPath)
	}
}

func TestKeepsTheRuntimeSettingBounds(t *testing.T) {
	bounds := map[string][2]Bounds{
		"turns":           {FactoryTurns, {20, 1, 50}},
		"stall":           {FactoryStallMS, {300_000, 60_000, 1_800_000}},
		"read timeout":    {FactoryReadTimeoutMS, {5_000, 1_000, 60_000}},
		"hook timeout":    {FactoryHookTimeoutMS, {60_000, 1_000, 600_000}},
		"ui seed seconds": {UITestSeedSeconds, {60, 1, 300}},
		"check timeout":   {CheckTimeoutMS, {900_000, 1_000, 3_600_000}},
	}
	for name, pair := range bounds {
		if pair[0] != pair[1] {
			t.Errorf("%s bounds = %+v, want %+v", name, pair[0], pair[1])
		}
		if !pair[0].Within(pair[0].Min) || !pair[0].Within(pair[0].Max) || !pair[0].Within(pair[0].Default) ||
			pair[0].Within(pair[0].Min-1) || pair[0].Within(pair[0].Max+1) {
			t.Errorf("%s bounds do not include exactly their range", name)
		}
	}
	for ms, want := range map[int64]bool{0: true, 59_999: false, 60_000: true, 1_800_000: true, 1_800_001: false, -1: false} {
		if StallTime(ms) != want {
			t.Errorf("StallTime(%d) = %v", ms, !want)
		}
	}
	constants := map[string][2]any{
		"max active minutes": {FactoryMaxActiveMinutes, 480},
		"termination grace":  {TerminationGraceMS, 30_000},
		"replan limit":       {ReplanLimit, 3},
		"evaluation dir":     {EvaluationDirectory, ".milo-evaluation/"},
		"check exclusions":   {fmt.Sprint(FactoryCheckExclusions), "[tool_missing network failed timed_out]"},
		"failure causes": {fmt.Sprint(FailureCauses),
			"[requirement_unclear knowledge_gap instruction_ignored environment_gap evaluation_inaccurate workflow_inefficient incidental]"},
		"runtime phases": {fmt.Sprint(RuntimePhases), "[planning modifying checking evaluating]"},
	}
	for name, pair := range constants {
		if pair[0] != pair[1] {
			t.Errorf("%s = %v, want %v", name, pair[0], pair[1])
		}
	}
}

func TestReportsFailuresByTheirFixedCategory(t *testing.T) {
	want := map[Code]int{
		Unauthenticated: 401, Forbidden: 403, NotFound: 404, Conflict: 409, InvalidInput: 400, NotReady: 409,
		BudgetExhausted: 409, ProviderUnavailable: 502, ProviderDenied: 403, OutcomeUnknown: 409,
		ToolUnavailable: 503, Cancelled: 409, InternalError: 500,
	}
	if len(Codes) != len(want) {
		t.Fatalf("%d codes, want %d", len(Codes), len(want))
	}
	for _, code := range Codes {
		if code.Status() != want[code] || code.Message() == "" {
			t.Errorf("%s: status %d, message %q", code, code.Status(), code.Message())
		}
		if NewError(code).Error() != code.Message() {
			t.Errorf("%s: error text is not its message", code)
		}
	}
	if Safe(fmt.Errorf("reading: %w", NewError(NotReady))).Code != NotReady {
		t.Fatal("a wrapped public failure lost its category")
	}
	if Safe(errors.New("provider said: secret")).Code != InternalError {
		t.Fatal("another failure is not an internal error")
	}
}
