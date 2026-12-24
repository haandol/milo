package factoryloopdomain

import (
	"reflect"
	"strings"
	"testing"

	profiledomain "github.com/haandol/milo/server/internal/api/features/profile/domain"
	"github.com/haandol/milo/server/internal/contract/schemaset"
	cstore "github.com/haandol/milo/server/internal/contract/store"
)

// The factory loop definition rules: the cases of tests/factory-loop-definition.test.ts,
// tests/factory-definition-drafts.test.ts and tests/setup-plugin-milo.test.ts that judge them, against what the
// TypeScript answered for the same inputs (testdata/typescript-loop.json). The observation, activation, publication
// and pattern-review dispatch those tests drive belong to the factory loop and baseline handlers.

const improvementDefinition = `---
name: Weekly improvement
schedule:
  unit: week
  weekday: 1
  time: '09:00'
  timezone: Asia/Seoul
limits:
  rounds: 6
  activeMinutes: 90
checks:
  - name: guide-lint
    command: [node, scripts/lint-guide.mjs]
codex:
  stall_timeout_ms: 120000
polling:
  interval_ms: 60000
tracker:
  active_states: [Todo]
---
Improve the factory for {{ issue.title }}.
`

func loopSource(commit string) cstore.FactorySource {
	return cstore.FactorySource{Path: FactoryLoopPath, Commit: commit, Digest: "digest-" + commit[:4]}
}

func TestWritesTheDefaultDefinitionAndInstructionsAsTypeScript(t *testing.T) {
	fixture := recordedLoop(t)
	if DefaultFactoryLoopInstructions != fixture.DefaultInstructions {
		t.Fatalf("instructions differ:\n%q\n%q", DefaultFactoryLoopInstructions, fixture.DefaultInstructions)
	}
	// The token limit, a key with a default since, is filled in after the active time; the rest is as recorded.
	if !strings.Contains(DefaultFactoryLoopDefinition, "  activeMinutes: 240\n"+tokenLine) || recordedDefault() != fixture.DefaultDefinition {
		t.Fatalf("definition differs:\n%q\n%q", DefaultFactoryLoopDefinition, fixture.DefaultDefinition)
	}
}

func TestTheDefaultDefinitionIsWhatTheParserReadsFromItsText(t *testing.T) {
	definition, body := parsedDefault(t)
	sameJSON(t, defaultDefinition(), mustJSON(t, definition))
	if body != DefaultFactoryLoopInstructions {
		t.Fatalf("body %q", body)
	}
	// The parser reads the text with its token limit line the same.
	parsed, problems := profiledomain.ParseFactoryDefinition(DefaultFactoryLoopDefinition, cstore.Factory)
	if problems != nil {
		t.Fatalf("the default definition is invalid: %v", problems)
	}
	sameJSON(t, defaultDefinition(), mustJSON(t, parsed.Definition))
}

func TestRunsWithoutAnActiveDefinitionOnExactlyTheDefaultDefinitionsSettings(t *testing.T) {
	fixture := recordedLoop(t)
	sameJSON(t, FactoryLoopSettingsOf(nil), fixture.DefaultSettings)
	// The merged default definition is a candidate holding exactly the settings a project without one runs on.
	definition, body := parsedDefault(t)
	candidate := FactoryLoopCandidate(nil, definition, body, loopSource(strings.Repeat("a", 40)), nil)
	sameJSON(t, candidate.FactoryLoopSettings, fixture.DefaultSettings)
	// Each call answers its own copy.
	settings := FactoryLoopSettingsOf(nil)
	settings.Checks = append(settings.Checks, cstore.DevelopmentCheck{Name: "x"})
	settings.Agent.MaxTurns = nil
	sameJSON(t, FactoryLoopSettingsOf(nil), fixture.DefaultSettings)
}

func TestTurnsADefinitionIntoACandidateOfItsSettingsAndBody(t *testing.T) {
	fixture := recordedLoop(t)
	definition, body, ok := recordedParser(t)(improvementDefinition, cstore.Factory)
	if !ok {
		t.Fatal("invalid")
	}
	candidate := FactoryLoopCandidate(nil, definition, body, loopSource(strings.Repeat("a", 40)), nil)
	sameJSON(t, candidate, fixture.Candidates.First)
	if candidate.Name != "Weekly improvement" || candidate.Limits.ActiveMS != 90*60_000 || candidate.ParentID != nil ||
		candidate.Instructions != "Improve the factory for {{ issue.title }}." {
		t.Fatalf("candidate %+v", candidate)
	}
}

func TestInheritsWhatALaterDefinitionLeavesOutAndClearsWhatItWritesEmpty(t *testing.T) {
	fixture := recordedLoop(t)
	active := decodeAs[cstore.FactoryLoopDefinition](t, fixture.Candidates.Active)
	parse := recordedParser(t)
	definition, body, _ := parse("---\nschedule: null\nchecks: []\ncodex:\n  stall_timeout_ms: 180000\n---\n", cstore.Factory)
	second := FactoryLoopCandidate(&active, definition, body, loopSource(strings.Repeat("b", 40)), nil)
	sameJSON(t, second, fixture.Candidates.Second)
	// Left out, so inherited from the active definition: the limits and, with no body, the instructions.
	if second.Schedule != nil || len(second.Checks) != 0 || second.Limits.ActiveMS != 90*60_000 ||
		second.Instructions != "Improve the factory for {{ issue.title }}." || *second.ParentID != active.ID {
		t.Fatalf("second %+v", second)
	}
	// A definition without a name is named after the path and the short commit.
	if second.Name != FactoryLoopPath+" bbbbbbb" {
		t.Fatalf("name %q", second.Name)
	}
}

func TestMergesAgentHooksToolsAndMetricsKeyByKeyAndClearsThemWrittenEmpty(t *testing.T) {
	fixture := recordedLoop(t)
	parse := recordedParser(t)
	active := decodeAs[cstore.FactoryLoopDefinition](t, fixture.Candidates.Active)
	definition, body, _ := parse(strings.Join([]string{
		"---", "agent:", "  max_turns: 7", "hooks:", "  before_run: make deps", "tools:", `  node: "24"`,
		`  python: "3.12"`, "metrics:", "  tension: rounds", "---", "Loop body.", "",
	}, "\n"), cstore.Factory)
	sameJSON(t, FactoryLoopCandidate(&active, definition, body, loopSource(strings.Repeat("c", 40)), nil),
		fixture.Candidates.Settings)
	settingsActive := decodeAs[cstore.FactoryLoopDefinition](t, fixture.Candidates.SettingsActive)
	clearing := decodeAs[runtimeDefinition](t, fixture.Candidates.Clearing.Definition)
	sameJSON(t, FactoryLoopCandidate(&settingsActive, clearing, fixture.Candidates.Clearing.Body,
		loopSource(strings.Repeat("d", 40)), nil), fixture.Candidates.Cleared)
}

func TestWorksTheFactoryLoopUnderTheProductProfileWithTheLoopsSettings(t *testing.T) {
	for _, item := range recordedLoop(t).Profiles {
		t.Run(item.Name, func(t *testing.T) {
			product := decodeAs[cstore.Profile](t, item.Product)
			settings := decodeAs[FactoryLoopSettings](t, item.Settings)
			before := canonical(t, product)
			profile := FactoryLoopProfile(product, settings)
			sameJSON(t, profile, item.Profile)
			if canonical(t, product) != before {
				t.Fatal("the product profile changed")
			}
			if profile.InstructionsTemplate == nil || !*profile.InstructionsTemplate {
				t.Fatal("the instructions are no template")
			}
			// The product's registered checks still run, with the loop's added after them.
			if profile.Checks[0].Name != product.Checks[0].Name {
				t.Fatalf("checks %v", profile.Checks)
			}
		})
	}
	// Without an active definition the pattern review works under Milo's default instructions.
	first := recordedLoop(t).Profiles[0]
	profile := FactoryLoopProfile(decodeAs[cstore.Profile](t, first.Product), FactoryLoopSettingsOf(nil))
	if profile.HarnessInstructions != DefaultFactoryLoopInstructions || len(profile.Checks) != 1 {
		t.Fatalf("profile %+v", profile)
	}
}

func TestComparesAdoptedSettingsWhateverTheirKeyOrder(t *testing.T) {
	for _, item := range recordedLoop(t).Same {
		t.Run(item.Name, func(t *testing.T) {
			a := decodeAs[FactoryLoopSettings](t, item.A)
			b := decodeAs[FactoryLoopSettings](t, item.B)
			if got := SameSettings(a, b); got != item.Same {
				t.Fatalf("got %v, want %v", got, item.Same)
			}
		})
	}
}

func TestRunsThePatternReviewByTheActiveDefinitionsScheduleFromItsActivation(t *testing.T) {
	weekday := 1.0
	definition := &cstore.FactoryLoopDefinition{CreatedAt: 100, Schedule: &cstore.FactoryLoopDefinitionSchedule{
		Unit: cstore.Week, Weekday: &weekday, Time: "09:00", Timezone: "Asia/Seoul",
	}}
	project := &cstore.Project{}
	if got := ActiveSchedule(project, definition); got == nil || got.SetAt != 100 || *got.Weekday != 1 ||
		got.Timezone != "Asia/Seoul" || got.Unit != "week" {
		t.Fatalf("schedule %+v", got)
	}
	project.FactoryLoopActivatedAt = schemaset.Of(250.0)
	if got := ActiveSchedule(project, definition); got.SetAt != 250 {
		t.Fatalf("set at %d", got.SetAt)
	}
	if ActiveSchedule(project, nil) != nil || ActiveSchedule(project, &cstore.FactoryLoopDefinition{}) != nil {
		t.Fatal("a schedule without a definition or one")
	}
}

func TestTellsTheFactoryLoopsRunsApart(t *testing.T) {
	request := "request"
	empty := ""
	for _, item := range []struct {
		run         cstore.RunsClass
		loop, batch bool
	}{
		{cstore.RunsClass{Kind: cstore.RunKindReview}, true, false},
		{cstore.RunsClass{Kind: cstore.RunKindReview, RequestID: &empty}, true, false},
		{cstore.RunsClass{Kind: cstore.RunKindReview, RequestID: &request}, false, false},
		{cstore.RunsClass{Kind: cstore.RunKindChange, Improvement: &cstore.RunImprovement{}}, true, true},
		{cstore.RunsClass{Kind: cstore.RunKindChange, RequestID: &request}, false, false},
		{cstore.RunsClass{Kind: cstore.RunKindAnalysis, Improvement: &cstore.RunImprovement{}}, false, false},
	} {
		if FactoryLoopRun(&item.run) != item.loop || IsImprovementRun(&item.run) != item.batch {
			t.Errorf("%s request %v improvement %v", item.run.Kind, item.run.RequestID, item.run.Improvement != nil)
		}
	}
}

func TestMeasuresInTheWindowItsMetricsName(t *testing.T) {
	from, to := MetricWindow(nil, 10*day)
	if from != 3*day || to != 10*day {
		t.Fatalf("window %v %v", from, to)
	}
	from, _ = MetricWindow(&cstore.FactoryLoopDefinitionMetrics{WindowDays: 14}, 20*day)
	if from != 6*day {
		t.Fatalf("from %v", from)
	}
	if LoopMetrics(nil) != DefaultMetrics {
		t.Fatal("no default metrics")
	}
}

func TestSplitsADefinitionIntoItsOperationsAndTheSettingsOverTheInheritedOnes(t *testing.T) {
	fixture := recordedLoop(t)
	definition, _, ok := recordedParser(t)(fixture.Parts.Text, cstore.Product)
	if !ok {
		t.Fatal("invalid")
	}
	operations := definitionOperations(definition)
	sameJSON(t, operations, fixture.Parts.Over.Operations)
	// Per-state limits are keyed by normalized state, the smallest where two name one, in JavaScript's order.
	if got := operations.MaxConcurrentByState.Keys(); !reflect.DeepEqual(got, []string{"2", "10", "review", "todo"}) {
		t.Fatalf("keys %v", got)
	}
	inherited := decodeAs[loopParts](t, fixture.Parts.Inherited)
	sameJSON(t, definitionParts(definition, inherited), fixture.Parts.Over.Settings)
	sameJSON(t, definitionParts(definition, loopParts{}), fixture.Parts.Alone.Settings)
}
