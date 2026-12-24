package profiledomain

import (
	"encoding/json"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/contract/schemaset"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The active profile of tests/factory-definition.test.ts ("keeps the active profile for anything the
// definition omits").
func omittingActive() cstore.Profile {
	return cstore.Profile{
		ID: "active", ProjectID: "p", Revision: 1, Name: "Default",
		Checks:              []cstore.DevelopmentCheck{{Name: "test", Command: []string{"node", "--test"}}},
		RequiredCi:          []string{"test"},
		Limits:              cstore.Limits{Rounds: 3, ActiveMS: 60_000},
		Stages:              []cstore.TaskKind{"analysis", "change"},
		HarnessInstructions: "existing",
		Extensions:          []string{},
		Compatible:          true,
		Validated:           true,
	}
}

func candidateOf(t *testing.T, active cstore.Profile, definition runtime.FactoryDefinition, body string) ProfileCandidate {
	t.Helper()
	candidate, err := FactoryCandidate(active, definition, body,
		cstore.FactorySource{Path: domain.FactoryPath, Commit: strings.Repeat("a", 40), Digest: "d"})
	if err != nil {
		t.Fatal(err)
	}
	return candidate
}

func TestKeepsTheActiveProfileForAnythingTheDefinitionOmits(t *testing.T) {
	active := omittingActive()
	candidate := candidateOf(t, active, runtime.FactoryDefinition{RequiredCi: schemaset.Of([]string{"build"})}, "")
	if len(candidate.Checks) != 1 || candidate.Checks[0].Name != "test" ||
		strings.Join(candidate.RequiredCi, ",") != "build" || candidate.Limits != active.Limits ||
		candidate.HarnessInstructions != "existing" || candidate.ParentID != "active" ||
		candidate.Source.Path != domain.FactoryPath || candidate.Source.Commit != strings.Repeat("a", 40) {
		t.Fatalf("candidate: %+v", candidate)
	}
}

// From tests/factory-definition-adoption.test.ts: the parts of a candidate this file decides (the factory
// settings come from the definition parser).

func adoptionActive() cstore.Profile {
	active := omittingActive()
	active.Name = "Orders"
	active.HarnessInstructions = "Keep the order lookup contract."
	return active
}

func TestKeepsTheLimitADefinitionLeavesOutAndTheTemplateTreatmentOfInstructionsItDoesNotReplace(t *testing.T) {
	active := adoptionActive()
	limits := candidateOf(t, active, runtime.FactoryDefinition{Limits: schemaset.Of(runtime.FactoryDefinitionLimits{Rounds: schemaset.Of[int64](8)})}, "").Limits
	if limits != (cstore.Limits{Rounds: 8, ActiveMS: 60_000}) {
		t.Fatalf("limits: %+v", limits)
	}
	templated := active
	templated.HarnessInstructions = "Work on {{ issue.identifier }}"
	templated.InstructionsTemplate = ptr(true)
	kept := candidateOf(t, templated, runtime.FactoryDefinition{RequiredCi: schemaset.Of([]string{"build"})}, "")
	if kept.HarnessInstructions != "Work on {{ issue.identifier }}" || !kept.InstructionsTemplate {
		t.Fatalf("templated: %+v", kept)
	}
	plain := candidateOf(t, active, runtime.FactoryDefinition{RequiredCi: schemaset.Of([]string{"build"})}, "")
	if plain.HarnessInstructions != active.HarnessInstructions || plain.InstructionsTemplate {
		t.Fatalf("plain: %+v", plain)
	}
	if !candidateOf(t, active, runtime.FactoryDefinition{}, "Work on {{ issue.title }}").InstructionsTemplate {
		t.Fatal("a body is a template")
	}
}

func TestClearsChecksExternalCIAndLimitsToNoneAndTheProductDefault(t *testing.T) {
	active := adoptionActive()
	cleared := candidateOf(t, active, runtime.FactoryDefinition{Checks: schemaset.Of([]runtime.Check{}),
		RequiredCi: schemaset.Null[[]string]()}, "")
	if cleared.Checks == nil || len(cleared.Checks) != 0 || cleared.RequiredCi == nil || len(cleared.RequiredCi) != 0 {
		t.Fatalf("cleared: %+v", cleared)
	}
	if limits := candidateOf(t, active, runtime.FactoryDefinition{Limits: schemaset.Null[runtime.FactoryDefinitionLimits]()}, "").Limits; limits != domain.DefaultLimits {
		t.Fatalf("limits: %+v", limits)
	}
	limits := candidateOf(t, active, runtime.FactoryDefinition{Limits: schemaset.Of(runtime.FactoryDefinitionLimits{Rounds: schemaset.Null[int64]()})}, "").Limits
	if limits != (cstore.Limits{Rounds: domain.DefaultLimits.Rounds, ActiveMS: 60_000}) {
		t.Fatalf("rounds cleared: %+v", limits)
	}
}

func TestLetsTheChecksOfALaterDefinitionReplaceADefaultWorkflowAStoredProfileHolds(t *testing.T) {
	active := adoptionActive()
	stages := []domain.Stage{"analysis", "change"}
	var stored cstore.ProfileWorkflow
	if err := convert(domain.DefaultWorkflow(stages, runtimeChecks(active.Checks)), &stored); err != nil {
		t.Fatal(err)
	}
	active.Workflow = &stored
	checks := []cstore.DevelopmentCheck{
		{Name: "test", Command: []string{"node", "--test"}},
		{Name: "lint", Command: []string{"node", "--test", "lint.test.js"}},
	}
	candidate := candidateOf(t, active, runtime.FactoryDefinition{Checks: schemaset.Of(runtimeChecks(checks))}, "Guide A")
	want, _ := canonicalOf(domain.DefaultWorkflow(stages, runtimeChecks(checks)))
	if got, _ := canonicalOf(candidate.Workflow); got != want {
		t.Fatalf("workflow:\n%s\n%s", got, want)
	}
}

func TestNamesACandidateOfADefinitionWithoutANameAfterTheActiveNameAndTheCommit(t *testing.T) {
	active := adoptionActive()
	active.Name = "기본 프로파일"
	head := "0123456789abcdef0123456789abcdef01234567"
	candidate, err := FactoryCandidate(active, runtime.FactoryDefinition{}, "Guide 1",
		cstore.FactorySource{Path: domain.FactoryPath, Commit: head, Digest: "d"})
	if err != nil {
		t.Fatal(err)
	}
	if candidate.Name != "기본 프로파일 · "+domain.FactoryPath+" "+head[:7] {
		t.Fatalf("name: %q", candidate.Name)
	}
	// A later candidate of that one replaces the suffix instead of stacking it.
	active.Name = candidate.Name
	again, _ := FactoryCandidate(active, runtime.FactoryDefinition{}, "Guide 2",
		cstore.FactorySource{Path: domain.FactoryPath, Commit: "fedcba9876543210", Digest: "d"})
	if again.Name != "기본 프로파일 · "+domain.FactoryPath+" fedcba9" {
		t.Fatalf("name again: %q", again.Name)
	}
}

type definitionFixture struct {
	Canonicals []struct {
		Value     json.RawMessage `json:"value"`
		Canonical string          `json:"canonical"`
	} `json:"canonicals"`
	Texts []struct {
		File runtime.RuntimeSnapshotFile `json:"file"`
		Text *string                     `json:"text"`
	} `json:"texts"`
	Secrets []struct {
		Text   string `json:"text"`
		Shaped bool   `json:"shaped"`
	} `json:"secrets"`
	Candidates []struct {
		Active     cstore.Profile        `json:"active"`
		Definition json.RawMessage       `json:"definition"`
		Body       string                `json:"body"`
		Source     cstore.FactorySource  `json:"source"`
		Settings   cstore.ProfileFactory `json:"settings"`
		Candidate  json.RawMessage       `json:"candidate"`
	} `json:"candidates"`
}

func loadDefinitionFixture(t *testing.T) definitionFixture {
	var f definitionFixture
	if err := json.Unmarshal(loadFixture(t), &f); err != nil {
		t.Fatal(err)
	}
	return f
}

func TestWritesCanonicalJSONAsTypeScriptDoes(t *testing.T) {
	for i, c := range loadDefinitionFixture(t).Canonicals {
		value, err := jsjson.ParseBytes(c.Value)
		if err != nil {
			t.Fatal(err)
		}
		if got := Canonical(value); got != c.Canonical {
			t.Errorf("case %d: %s, TypeScript %s", i, got, c.Canonical)
		}
	}
}

func TestDigestsADefinitionsTextAsTypeScriptDoes(t *testing.T) {
	// Read with the JavaScript reader, which keeps a lone surrogate.
	parsed, err := jsjson.ParseBytes(loadFixture(t))
	if err != nil {
		t.Fatal(err)
	}
	digests, _ := parsed.(*jsjson.Object).Get("digests")
	for i, item := range digests.([]any) {
		entry := item.(*jsjson.Object)
		text, _ := entry.String("text")
		want, _ := entry.String("digest")
		if got := ContentDigest(text); got != want {
			t.Errorf("case %d: %s, TypeScript %s", i, got, want)
		}
	}
}

func TestReadsADefinitionFilesTextAsTypeScriptDoes(t *testing.T) {
	for i, c := range loadDefinitionFixture(t).Texts {
		got, ok := DefinitionText(c.File)
		if ok != (c.Text != nil) || (ok && got != *c.Text) {
			t.Errorf("case %d: %q %v, TypeScript %v", i, got, ok, c.Text)
		}
	}
}

func TestJudgesSecretShapedTextAsTypeScriptDoes(t *testing.T) {
	for _, c := range loadDefinitionFixture(t).Secrets {
		if got := SecretShaped(c.Text); got != c.Shaped {
			t.Errorf("%q: %v, TypeScript %v", c.Text, got, c.Shaped)
		}
	}
}

// definitionOf reads a definition object as the parser hands it over: each key absent, null or set.
func definitionOf(t *testing.T, raw json.RawMessage) runtime.FactoryDefinition {
	t.Helper()
	var definition runtime.FactoryDefinition
	if err := json.Unmarshal(raw, &definition); err != nil {
		t.Fatal(err)
	}
	return definition
}

func TestMakesTheCandidateOfADefinitionAsTypeScriptDoes(t *testing.T) {
	for i, c := range loadDefinitionFixture(t).Candidates {
		got, err := FactoryCandidate(c.Active, definitionOf(t, c.Definition), c.Body, c.Source)
		if err != nil {
			t.Fatal(err)
		}
		gotSettings, _ := canonicalOf(got.Factory)
		if wantSettings, _ := canonicalOf(c.Settings); gotSettings != wantSettings {
			t.Errorf("case %d settings:\n got  %s\n want %s", i, gotSettings, wantSettings)
		}
		gotJSON, _ := canonicalOf(got)
		want, err := jsjson.ParseBytes(c.Candidate)
		if err != nil {
			t.Fatal(err)
		}
		if wantJSON := Canonical(want); gotJSON != wantJSON {
			t.Errorf("case %d:\n got  %s\n want %s", i, gotJSON, wantJSON)
		}
	}
}

// A definition's token limit is taken as written, kept when left out and returns to the product default when
// written empty or as the default itself, which a limits record keeps as none: a definition filled with the
// defaults is the same as an empty one.
func TestTakesKeepsAndClearsADefinitionsTokenLimit(t *testing.T) {
	active := adoptionActive()
	raised := float64(90_000_000)
	active.Limits.Tokens = &raised
	tokens := func(limits schemaset.Nullable[int64]) *float64 {
		t.Helper()
		definition := runtime.FactoryDefinition{Limits: schemaset.Of(runtime.FactoryDefinitionLimits{Tokens: limits})}
		return candidateOf(t, active, definition, "").Limits.Tokens
	}
	if got := tokens(schemaset.Of[int64](5_000_000)); got == nil || *got != 5_000_000 {
		t.Errorf("written: %v", got)
	}
	if got := tokens(schemaset.Nullable[int64]{}); got == nil || *got != raised {
		t.Errorf("left out: %v, want the active %v", got, raised)
	}
	for name, limit := range map[string]schemaset.Nullable[int64]{
		"empty": schemaset.Null[int64](), "the default": schemaset.Of[int64](domain.DefaultTokenLimit),
	} {
		if got := tokens(limit); got != nil {
			t.Errorf("%s: %v, want none", name, *got)
		}
	}
}
