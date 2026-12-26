package prompts

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"reflect"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/contract/runtime"
)

const sha = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"

const (
	analysisKind = runtime.RuntimeReviewEvidenceSessionProfileStageAnalysis
	baselineKind = runtime.RuntimeReviewEvidenceSessionProfileStageBaseline
	changeKind   = runtime.RuntimeReviewEvidenceSessionProfileStageChange
	decisionKind = runtime.RuntimeReviewEvidenceSessionProfileStageDecision
	ontologyKind = runtime.RuntimeReviewEvidenceSessionProfileStageOntology
	reviewKind   = runtime.RuntimeReviewEvidenceSessionProfileStageReview
)

func digest(value string) string {
	sum := sha256.Sum256([]byte(value))
	return hex.EncodeToString(sum[:])
}

func ptr[T any](value T) *T { return &value }

var balanceCheck = runtime.Check{Name: "balance", Command: []string{"node", "scripts/check-balance.js"}}

func file(path, content string) runtime.RuntimeSnapshotFile {
	return runtime.RuntimeSnapshotFile{
		Path:     path,
		Content:  ptr(content),
		Digest:   digest(content),
		Encoding: "utf8",
		Kind:     runtime.RuntimeSnapshotFileKindText,
	}
}

// scenarios are the approved scenarios of the fixture's frozen scope: one stated by the request that changes
// a behavior, one the analysis supplemented that preserves one.
func scenarios() []runtime.BusinessScenario {
	evidence := []runtime.Evidence{{Path: "ledger/balance.txt", Digest: digest("before"), Quote: "before"}}
	return []runtime.BusinessScenario{
		{
			ID:              "balance-after",
			Source:          runtime.Request,
			Criterion:       "The ledger balance reads after.",
			Input:           "Read the balance.",
			ExpectedOutcome: "The balance is after.",
			Behavior:        ptr(runtime.Changed),
			RuleIDS:         []string{},
			HandoffIDS:      []string{},
			CheckRefs:       []string{balanceCheck.Name},
			Evidence:        evidence,
			Verification: runtime.ScenarioVerification{
				Source:   runtime.SourceSupplemented,
				Kind:     "registered_check",
				Detail:   balanceCheck.Name,
				Evidence: evidence,
			},
		},
		{
			ID:              "notes-kept",
			Source:          runtime.SourceSupplemented,
			Criterion:       "The ledger notes stay as they are.",
			Input:           "Read the notes.",
			ExpectedOutcome: "The notes are unchanged.",
			Behavior:        ptr(runtime.Preserved),
			RuleIDS:         []string{},
			HandoffIDS:      []string{},
			CheckRefs:       []string{},
			Evidence:        []runtime.Evidence{},
			Verification: runtime.ScenarioVerification{
				Source:   runtime.SourceSupplemented,
				Kind:     "new_test",
				Detail:   "The file ledger/notes.md",
				Evidence: []runtime.Evidence{{Path: "ledger/notes.md", Digest: digest("notes"), Quote: "notes"}},
			},
		},
	}
}

func adoptedPlan() *runtime.EvaluationPlan {
	return &runtime.EvaluationPlan{
		Revision: 2,
		Scenarios: []runtime.PlannedScenario{
			{
				ScenarioID: "balance-after",
				Interface:  "The file ledger/balance.txt holds the balance as plain text.",
				TestMethod: "Read ledger/balance.txt with node:fs and compare it to after.",
			},
			{
				ScenarioID: "notes-kept",
				Interface:  "The file ledger/notes.md keeps its text.",
				TestMethod: "Read ledger/notes.md with node:fs and compare it to notes.",
			},
		},
		Notes:     "Both scenarios read plain files; no dependency is needed.",
		CreatedAt: 1,
	}
}

// probe is a fixed evaluation probe: what no build, plan or prompt that does not evaluate may ever carry.
var probe = runtime.EvaluationProbe{
	ScenarioID: "balance-after",
	Files: []runtime.EvaluationProbeFile{{
		Path:    ".milo-evaluation/balance.cjs",
		Content: `process.exit(require("node:fs").readFileSync("ledger/balance.txt", "utf8") === "after" ? 0 : 1)`,
	}},
	Command: []string{"node", ".milo-evaluation/balance.cjs"},
}

// work is a task of the given kind with a request, a decision, a fixed snapshot and a frozen scope.
func work(kind runtime.RuntimeReviewEvidenceSessionProfileStage) *runtime.RuntimeWorkInput {
	return &runtime.RuntimeWorkInput{
		Run: runtime.RuntimeWorkInputRun{
			ID:      "work",
			Kind:    kind,
			Changes: []runtime.RuntimeWorkInputRunChange{},
			Profile: runtime.RuntimeWorkInputRunProfile{
				ID:                  "profile",
				Name:                "Phases",
				Checks:              []runtime.Check{balanceCheck},
				RequiredCi:          []string{},
				HarnessInstructions: "FIXED-HARNESS-MARKER",
				Stages:              []runtime.RuntimeReviewEvidenceSessionProfileStage{kind},
			},
		},
		Project:  runtime.RuntimeWorkInputProject{ID: "project", Name: "Phases", OntologyEnabled: false},
		Snapshot: runtime.RuntimeSnapshot{SHA: sha, Complete: true, Files: []runtime.RuntimeSnapshotFile{file("ledger/balance.txt", "before"), file("ledger/notes.md", "notes"), file("ledger/hidden.md", "REPOSITORY-ONLY-TEXT")}},
		Request:  &runtime.RuntimeWorkInputRequest{Title: "Change the balance", Body: "REQUEST-BODY-MARKER"},
		Analysis: runtime.Of(runtime.RuntimeWorkInputAnalysis{WorkScope: &runtime.WorkScope{Scenarios: scenarios()}}),
		Decisions: []runtime.RuntimeWorkInputDecision{{
			Title:        "DECISION-TITLE-MARKER",
			Body:         "DECISION-BODY-MARKER",
			Verification: []string{"VERIFICATION-MARKER"},
		}},
	}
}

// data is the JSON value a prompt carries after its marker line, which JSON.stringify keeps on one line.
func data(t *testing.T, prompt, marker string) map[string]any {
	t.Helper()
	parts := strings.Split(prompt, marker)
	if len(parts) < 2 {
		t.Fatalf("the prompt has no %q", marker)
	}
	line, _, _ := strings.Cut(parts[len(parts)-1], "\n")
	var value map[string]any
	if err := json.Unmarshal([]byte(line), &value); err != nil {
		t.Fatalf("the data after %q is not JSON: %v", marker, err)
	}
	return value
}

// plain is a value as JSON carries it, for comparisons with data read back from a prompt.
func plain(t *testing.T, value any) any {
	t.Helper()
	raw, err := json.Marshal(value)
	if err != nil {
		t.Fatal(err)
	}
	var out any
	if err := json.Unmarshal(raw, &out); err != nil {
		t.Fatal(err)
	}
	return out
}

func equal(t *testing.T, label string, got, want any) {
	t.Helper()
	if !reflect.DeepEqual(got, want) {
		gotJSON, _ := json.Marshal(got)
		wantJSON, _ := json.Marshal(want)
		t.Errorf("%s:\n got %s\nwant %s", label, gotJSON, wantJSON)
	}
}

// contains reports whether every key of want holds an equal value in got, recursively for objects, as a
// partial match of a JSON object does.
func contains(got, want any) bool {
	wantObject, ok := want.(map[string]any)
	if !ok {
		return reflect.DeepEqual(got, want)
	}
	gotObject, ok := got.(map[string]any)
	if !ok {
		return false
	}
	for key, value := range wantObject {
		actual, present := gotObject[key]
		if !present || !contains(actual, value) {
			return false
		}
	}
	return true
}

func matches(t *testing.T, label string, got, want any) {
	t.Helper()
	if !contains(got, want) {
		gotJSON, _ := json.Marshal(got)
		wantJSON, _ := json.Marshal(want)
		t.Errorf("%s:\n got %s\nwant a match of %s", label, gotJSON, wantJSON)
	}
}

// must is the prompt a builder returned, failing the test when it returned an error.
func must(t *testing.T) func(string, error) string {
	return func(prompt string, err error) string {
		t.Helper()
		if err != nil {
			t.Fatal(err)
		}
		return prompt
	}
}

func includes(t *testing.T, prompt string, texts ...string) {
	t.Helper()
	for _, text := range texts {
		if !strings.Contains(prompt, text) {
			t.Errorf("the prompt does not contain %q", text)
		}
	}
}

func excludes(t *testing.T, prompt string, texts ...string) {
	t.Helper()
	for _, text := range texts {
		if strings.Contains(prompt, text) {
			t.Errorf("the prompt contains %q", text)
		}
	}
}
