package prompts

import (
	"fmt"
	"strings"
	"testing"
	"unicode/utf16"

	"github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
)

// hidden is what the evaluator must never receive: the request, decisions, other repository files, the
// change and digests.
var hidden = []string{
	"Change the balance",
	"REQUEST-BODY-MARKER",
	"DECISION-TITLE-MARKER",
	"DECISION-BODY-MARKER",
	"VERIFICATION-MARKER",
	"ledger/hidden.md",
	"REPOSITORY-ONLY-TEXT",
	"ledger/extra.md",
	"CHANGED-ONLY-MARKER",
	"Earlier builds changed",
	sha,
	digest("before"),
	digest("notes"),
	digest("REPOSITORY-ONLY-TEXT"),
}

// document is the evaluator's PLAN.json of the fixture plan: its scenarios with the approved wording, and no
// free text of the plan.
func document() EvaluationDocument {
	approved := map[string]runtime.BusinessScenario{}
	for _, scenario := range scenarios() {
		approved[scenario.ID] = scenario
	}
	var out EvaluationDocument
	for _, planned := range adoptedPlan().Scenarios {
		scenario := approved[planned.ScenarioID]
		out.Scenarios = append(out.Scenarios, EvaluatedScenario{
			ScenarioID:      scenario.ID,
			Criterion:       scenario.Criterion,
			Input:           scenario.Input,
			ExpectedOutcome: scenario.ExpectedOutcome,
			Behavior:        scenario.Behavior,
			Interface:       planned.Interface,
			TestMethod:      planned.TestMethod,
		})
	}
	return out
}

func documentData() map[string]any {
	scenarios := []any{}
	for _, scenario := range document().Scenarios {
		scenarios = append(scenarios, map[string]any{
			"scenarioId":      scenario.ScenarioID,
			"criterion":       scenario.Criterion,
			"input":           scenario.Input,
			"expectedOutcome": scenario.ExpectedOutcome,
			"behavior":        string(*scenario.Behavior),
			"interface":       scenario.Interface,
			"testMethod":      scenario.TestMethod,
		})
	}
	return map[string]any{"scenarios": scenarios}
}

func TestProbeWriterPromptCarriesOnlyThePlan(t *testing.T) {
	prompt := must(t)(ProbeWriterPrompt(document(), nil, nil))
	excludes(t, prompt, hidden...)
	equal(t, "PLAN.json", data(t, prompt, "PLAN.json (data):\n"), documentData())
	includes(t, prompt, "You are an independent evaluator", "Write the evaluation probes of the adopted plan.")
	excludes(t, prompt, "candidate-producing worker")
}

func TestProbeWriterPromptNamesTheDeclaredLanguageTools(t *testing.T) {
	declared := must(t)(ProbeWriterPrompt(document(), runtime.Record[string]{{Key: "fakepy", Value: "3.13"}}, nil))
	equal(t, "environment", data(t, declared, "Environment (data):\n"), map[string]any{"languageTools": map[string]any{"fakepy": "3.13"}})
	// A profile without declared tools names none.
	none := must(t)(ProbeWriterPrompt(document(), nil, nil))
	equal(t, "no tools", data(t, none, "Environment (data):\n"), map[string]any{"languageTools": map[string]any{}})
}

func receipt(base, candidate runtime.ProbeReceiptBaseStatus, baseExit, candidateExit int64) *Receipts {
	return &Receipts{
		Base:      JudgedOutcome{Status: base, ExitCode: ptr(baseExit)},
		Candidate: JudgedOutcome{Status: candidate, ExitCode: ptr(candidateExit)},
	}
}

func TestJudgePromptCarriesThePlanAndEachReceiptStatusAndExitCodeOnly(t *testing.T) {
	observations := []EvaluationObservation{
		{
			ScenarioID: "balance-after",
			Probe:      &ObservedProbe{Files: []string{".milo-evaluation/balance.cjs"}, Command: []string{"node", ".milo-evaluation/balance.cjs"}},
			Receipts:   receipt(runtime.ProbeReceiptBaseStatusFailed, runtime.ProbeReceiptBaseStatusFailed, 1, 1),
			Evidence:   domain.ProbeFailed,
		},
		{
			ScenarioID: "notes-kept",
			Probe:      &ObservedProbe{Files: []string{".milo-evaluation/notes.cjs"}, Command: []string{"node", ".milo-evaluation/notes.cjs"}},
			Receipts:   receipt(runtime.ProbeReceiptBaseStatusPassed, runtime.ProbeReceiptBaseStatusPassed, 0, 0),
			Evidence:   domain.ProbeExecuted,
		},
	}
	prompt := must(t)(JudgePrompt(document(), observations))
	excludes(t, prompt, hidden...)
	evaluation := data(t, prompt, "Evaluation (data):\n")
	equal(t, "plan", evaluation["plan"], documentData())
	equal(t, "observations", evaluation["observations"], []any{
		map[string]any{
			"scenarioId": "balance-after",
			"probe":      map[string]any{"files": []any{".milo-evaluation/balance.cjs"}, "command": []any{"node", ".milo-evaluation/balance.cjs"}},
			"receipts": map[string]any{
				"base":      map[string]any{"status": "failed", "exitCode": 1.0},
				"candidate": map[string]any{"status": "failed", "exitCode": 1.0},
			},
			"evidence": "failed",
		},
		map[string]any{
			"scenarioId": "notes-kept",
			"probe":      map[string]any{"files": []any{".milo-evaluation/notes.cjs"}, "command": []any{"node", ".milo-evaluation/notes.cjs"}},
			"receipts": map[string]any{
				"base":      map[string]any{"status": "passed", "exitCode": 0.0},
				"candidate": map[string]any{"status": "passed", "exitCode": 0.0},
			},
			"evidence": "executed",
		},
	})
	includes(t, prompt, "Choose what follows this evaluation.", "never quote a probe's files, paths or command")
}

func TestJudgePromptKeepsAScenarioWithoutProbeOrReceipts(t *testing.T) {
	prompt := must(t)(JudgePrompt(document(), []EvaluationObservation{{ScenarioID: "notes-kept", Evidence: domain.ProbeNone}}))
	equal(t, "observations", data(t, prompt, "Evaluation (data):\n")["observations"], []any{
		map[string]any{"scenarioId": "notes-kept", "probe": nil, "receipts": nil, "evidence": "none"},
	})
}

func TestContinuationWithoutOutputCarriesOnlyTheRunnerConfirmedFailures(t *testing.T) {
	checks := []domain.CheckResult{
		{Name: "answer", Command: []string{"node", "check.js"}, Status: runtime.ProbeReceiptBaseStatusFailed, ExitCode: ptr(int64(1)), Summary: "Registered check exited with code 1."},
		{Name: "format", Command: []string{"node", "format.js"}, Status: runtime.ProbeReceiptBaseStatusPassed, ExitCode: ptr(int64(0)), Summary: "Registered check exited with code 0."},
	}
	second := must(t)(ContinuationPrompt(2, checks, nil))
	includes(t, second, "turnEvidence", "answer", "Registered check exited with code 1.", "Turn 2 of this round continues the same work.")
	for _, absent := range []string{"FIXED-HARNESS-MARKER", "REQUEST-TITLE-MARKER", "Fixed context", "check.js", "format"} {
		excludes(t, second, absent)
	}
	equal(t, "turn evidence", data(t, second, "turnEvidence (data):\n"), map[string]any{
		"turn":   2.0,
		"checks": []any{map[string]any{"name": "answer", "status": "failed", "summary": "Registered check exited with code 1."}},
	})
}

func TestContinuationCarriesTheEndOfAFailedCheckOutputAsUntrustedData(t *testing.T) {
	checks := []domain.CheckResult{
		{Name: "unit", Command: []string{"go", "test", "./..."}, Status: runtime.ProbeReceiptBaseStatusFailed, ExitCode: ptr(int64(1)), Summary: "Registered check exited with code 1."},
		{Name: "format", Command: []string{"gofmt", "-l", "."}, Status: runtime.ProbeReceiptBaseStatusPassed, ExitCode: ptr(int64(0)), Summary: "Registered check exited with code 0."},
	}
	printed := "--- FAIL: TestBalance (0.00s)\n    balance_test.go:12: got 3, want 4\nFAIL\n"
	prompt := must(t)(ContinuationPrompt(2, checks, []string{printed, "PASSED-CHECK-OUTPUT"}))
	evidence := data(t, prompt, "turnEvidence (data):\n")
	equal(t, "turn evidence", evidence, map[string]any{
		"turn": 2.0,
		"checks": []any{map[string]any{
			"name": "unit", "status": "failed", "summary": "Registered check exited with code 1.", "output": printed,
		}},
	})
	// A passed check carries nothing, and no command reaches the turn.
	excludes(t, prompt, "PASSED-CHECK-OUTPUT")
	excludes(t, prompt, "./...")
	// The instruction no longer says the evidence has no output; it marks the output as data.
	excludes(t, prompt, "it contains no check output")
}

func TestContinuationBoundsTheOutputOfEachCheckAndOfTheTurn(t *testing.T) {
	var checks []domain.CheckResult
	var outputs []string
	for i := range 6 {
		checks = append(checks, domain.CheckResult{Name: fmt.Sprintf("check-%d", i), Status: runtime.ProbeReceiptBaseStatusFailed, Summary: "failed"})
		outputs = append(outputs, fmt.Sprintf("head-%d-", i)+strings.Repeat("x", 5_000)+fmt.Sprintf("-end-%d", i))
	}
	carried := data(t, must(t)(ContinuationPrompt(2, checks, outputs)), "turnEvidence (data):\n")["checks"].([]any)
	if len(carried) != 6 {
		t.Fatalf("carried %d checks, want 6", len(carried))
	}
	total := 0
	for i, item := range carried {
		check := item.(map[string]any)
		output, ok := check["output"].(string)
		if i >= 4 {
			// The turn's total is spent by the first four checks; the rest are named without output.
			if ok {
				t.Errorf("check %d carries output past the turn's total", i)
			}
			continue
		}
		if len(output) != ContinuationOutputChars || !strings.HasSuffix(output, fmt.Sprintf("-end-%d", i)) {
			t.Errorf("check %d output has %d units, ends %q", i, len(output), output[len(output)-8:])
		}
		total += len(output)
	}
	if total != 16_000 {
		t.Errorf("the turn carries %d units of output, want 16000", total)
	}
	// The end is kept whole: a character the bound would split is left out, and broken bytes are replaced.
	split := "\xff" + strings.Repeat("😀", ContinuationOutputChars)
	output := data(t, must(t)(ContinuationPrompt(2, checks[:1], []string{split})), "turnEvidence (data):\n")["checks"].([]any)[0].(map[string]any)["output"].(string)
	equal(t, "whole characters", output, strings.Repeat("😀", ContinuationOutputChars/2))
	broken := data(t, must(t)(ContinuationPrompt(2, checks[:1], []string{"bad \xff\xfe byte"})), "turnEvidence (data):\n")["checks"].([]any)[0].(map[string]any)["output"].(string)
	equal(t, "replaced bytes", broken, "bad \uFFFD byte")
}

func TestContinuationBoundsTheChecksItCarries(t *testing.T) {
	var checks []domain.CheckResult
	for i := range 40 {
		checks = append(checks, domain.CheckResult{
			Name:    fmt.Sprintf("check-%02d-", i) + strings.Repeat("n", 300),
			Status:  runtime.ProbeReceiptBaseStatusUnknown,
			Summary: strings.Repeat("s", 300),
		})
	}
	evidence := data(t, must(t)(ContinuationPrompt(3, checks, nil)), "turnEvidence (data):\n")
	carried := evidence["checks"].([]any)
	if len(carried) != 30 {
		t.Fatalf("carried %d checks, want 30", len(carried))
	}
	first := carried[0].(map[string]any)
	equal(t, "name", first["name"], checks[0].Name[:200])
	equal(t, "summary", first["summary"], strings.Repeat("s", 200))
	equal(t, "status", first["status"], "unknown")
	equal(t, "last", carried[29].(map[string]any)["name"], checks[29].Name[:200])
	// Lengths count UTF-16 code units, as JavaScript strings do.
	bounded := func(text string) string {
		evidence := data(t, must(t)(ContinuationPrompt(2, []domain.CheckResult{{Name: text, Status: runtime.ProbeReceiptBaseStatusFailed, Summary: text}}, nil)), "turnEvidence (data):\n")
		return evidence["checks"].([]any)[0].(map[string]any)["name"].(string)
	}
	name := bounded(strings.Repeat("가", 150) + strings.Repeat("😀", 60))
	if units := len(utf16.Encode([]rune(name))); units != 200 {
		t.Errorf("the name has %d UTF-16 code units, want 200", units)
	}
	equal(t, "prefix", name, strings.Repeat("가", 150)+strings.Repeat("😀", 25))
	// A pair the bound splits leaves its high surrogate, which the data carries as its escape.
	split := strings.Repeat("가", 151) + strings.Repeat("😀", 60)
	includes(t, must(t)(ContinuationPrompt(2, []domain.CheckResult{{Name: split, Status: runtime.ProbeReceiptBaseStatusFailed}}, nil)), strings.Repeat("😀", 24)+`\ud83d"`)
	equal(t, "split pair", bounded(split), strings.Repeat("가", 151)+strings.Repeat("😀", 24)+"\uFFFD")
	// No passing check leaves an empty list.
	equal(t, "none", data(t, must(t)(ContinuationPrompt(2, nil, nil)), "turnEvidence (data):\n")["checks"], []any{})
}

func TestReviewPromptCarriesThePullRequestReviewInputAndTheFileIdentities(t *testing.T) {
	input := &runtime.RuntimeInput{
		Kind:        "assess",
		Pull:        &runtime.RuntimeInputPull{RemoteID: "7", Title: "PULL-TITLE-MARKER", Files: []runtime.RuntimeInputPullFile{}, Checks: []runtime.RuntimeInputPullCheck{}, Labels: []string{}},
		Request:     runtime.Of(runtime.RuntimeInputRequest{Title: "Change the balance", Body: "REQUEST-BODY-MARKER"}),
		Behaviors:   []runtime.RuntimeInputBehavior{{ScenarioID: "balance-after", Criterion: "The ledger balance reads after.", ExpectedOutcome: "The balance is after.", Unexecuted: ptr(true)}},
		Snapshot:    &runtime.RuntimeSnapshot{SHA: sha, Files: []runtime.RuntimeSnapshotFile{file("ledger/balance.txt", "before"), file("ledger/hidden.md", "REPOSITORY-ONLY-TEXT")}},
		RemainingMS: ptr(60_000.0),
	}
	prompt := must(t)(ReviewPrompt(input))
	includes(t, prompt, "Review the actual pull request diff read-only from four perspectives", "Cite in `similar` only locations")
	_, last, _ := strings.Cut(prompt, "return no private reasoning.\n")
	review := data(t, "\n"+last, "\n")
	equal(t, "review input", review, map[string]any{
		"pull":      plain(t, input.Pull),
		"rubric":    nil,
		"ontology":  nil,
		"request":   map[string]any{"title": "Change the balance", "body": "REQUEST-BODY-MARKER"},
		"behaviors": plain(t, input.Behaviors),
		"files": []any{
			map[string]any{"path": "ledger/balance.txt", "digest": digest("before")},
			map[string]any{"path": "ledger/hidden.md", "digest": digest("REPOSITORY-ONLY-TEXT")},
		},
	})
	// The snapshot's content, its source commit and the remaining time stay with the runner.
	excludes(t, prompt, "REPOSITORY-ONLY-TEXT", sha, "remainingMs", "60000")
}
