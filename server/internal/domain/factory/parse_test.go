package factory_test

import (
	"fmt"
	"reflect"
	"slices"
	"strings"
	"testing"

	profiledomain "github.com/haandol/milo/server/internal/api/features/profile/domain"
	"github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/contract/schemaset"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain/factory"
)

// The cases of tests/factory-definition.test.ts, tests/factory-loop-definition.test.ts,
// tests/factory-definition-adoption.test.ts, tests/loop-metrics.test.ts and tests/definition-check.test.ts that
// judge the parser's rules, with the same inputs and outcomes.

const definition = `---
name: Orders factory
checks:
  - name: unit
    command: [node, --test]
requiredCi: [build]
limits:
  rounds: 8
  activeMinutes: 90
tracker:
  states:
    review: In Review
landing:
  ciRetries: 1
preview:
  command: [node, preview.mjs]
  port: 4173
  routes: [/, /orders]
---
Keep the order lookup authorization contract.
`

const symphony = "---\ntracker:\n  kind: linear\n  endpoint: https://api.linear.app/graphql\n  api_key: $LINEAR_API_KEY\n" +
	"  project_slug: orders\n  active_states: [Todo, In Progress]\n  terminal_states: [Done, Cancelled]\n" +
	"  required_labels: [Agent]\npolling:\n  interval_ms: 90000\nworkspace:\n  root: ~/work\nagent:\n" +
	"  max_concurrent_agents: 4\n  max_concurrent_agents_by_state: { \"In Progress\": 2 }\n  max_turns: 12\n" +
	"  max_retry_backoff_ms: 120000\ncodex:\n  command: codex app-server\n  approval_policy: never\n" +
	"  stall_timeout_ms: 600000\n  turn_timeout_ms: 900000\n  read_timeout_ms: 8000\nhooks:\n" +
	"  after_create: bun install --frozen-lockfile\n  before_run: git status\n  timeout_ms: 120000\nserver:\n" +
	"  port: 4000\n---\nWork on {{ issue.identifier }}: {{ issue.title }}{% if attempt %} (attempt {{ attempt }}){% endif %}\n"

func parse(t *testing.T, text string, goal ...cstore.FactoryGoal) *factory.Parsed {
	t.Helper()
	g := cstore.Product
	if len(goal) > 0 {
		g = goal[0]
	}
	parsed, problems := factory.Parse(text, g, profiledomain.TemplateProblem)
	if problems != nil {
		t.Fatalf("unexpected problems: %s", strings.Join(problems, "; "))
	}
	return parsed
}

func refused(t *testing.T, text string, goal ...cstore.FactoryGoal) []string {
	t.Helper()
	g := cstore.Product
	if len(goal) > 0 {
		g = goal[0]
	}
	parsed, problems := factory.Parse(text, g, profiledomain.TemplateProblem)
	if parsed != nil || len(problems) == 0 {
		t.Fatalf("accepted %q", text)
	}
	return problems
}

func ptr[T any](v T) *T { return &v }

func TestReadsYAMLSettingsAndTheMarkdownBody(t *testing.T) {
	parsed := parse(t, definition)
	d := parsed.Definition
	if name, _ := d.Name.Get(); name != "Orders factory" {
		t.Errorf("name %q", name)
	}
	checks, _ := d.Checks.Get()
	if !reflect.DeepEqual(checks, []runtime.Check{{Name: "unit", Command: []string{"node", "--test"}}}) {
		t.Errorf("checks %v", checks)
	}
	limits, _ := d.Limits.Get()
	if r, _ := limits.Rounds.Get(); r != 8 {
		t.Errorf("rounds %d", r)
	}
	if m, _ := limits.ActiveMinutes.Get(); m != 90 {
		t.Errorf("active minutes %d", m)
	}
	tracker, _ := d.Tracker.Get()
	states, _ := tracker.States.Get()
	if review, _ := states.Review.Get(); review != "In Review" {
		t.Errorf("review state %q", review)
	}
	preview, _ := d.Preview.Get()
	port, _ := preview.Port.Get()
	routes, _ := preview.Routes.Get()
	if port != 4173 || !slices.Equal(routes, []string{"/", "/orders"}) {
		t.Errorf("preview %d %v", port, routes)
	}
	if parsed.Body != "Keep the order lookup authorization contract." {
		t.Errorf("body %q", parsed.Body)
	}
	// A file without front matter is all guidance.
	only := parse(t, "Only guidance.")
	if !reflect.DeepEqual(only.Definition, runtime.FactoryDefinition{}) || only.Body != "Only guidance." ||
		len(only.Ignored) != 0 || len(only.Adjusted) != 0 {
		t.Errorf("guidance only: %+v", only)
	}
}

func TestRejectsADefinitionWithAProblemThatNamesIt(t *testing.T) {
	tools := make([]string, 11)
	for i := range tools {
		tools[i] = fmt.Sprintf("  tool%d: '1.0'", i)
	}
	for _, c := range []struct{ label, text, problem string }{
		{"invalid YAML", "---\nchecks: [\n---\n", "YAML"},
		{"a list instead of a map", "---\n- a\n---\n", "맵"},
		{"an unbounded limit", "---\nlimits:\n  rounds: 1000\n  activeMinutes: 10\n---\n", "limits.rounds"},
		{"a limit above the service capacity", "---\nlimits:\n  rounds: 3\n  activeMinutes: 9999\n---\n", "activeMinutes"},
		{"a token limit above the service capacity", "---\nlimits:\n  tokens: 200000001\n---\n", "limits.tokens"},
		{"a token limit of none", "---\nlimits:\n  tokens: 0\n---\n", "limits.tokens"},
		{"an alias", "---\na: &x [1]\nname: *x\n---\n", "YAML"},
		{"an unclosed front matter", "---\nname: x\n", "닫히지"},
		{"a relative route", "---\npreview:\n  command: [x]\n  port: 4000\n  routes: [orders]\n---\n", "routes"},
		{"more preview routes than the bound", "---\npreview:\n  command: [x]\n  port: 4000\n  routes: [/, /a, /b, /c, /d, /e]\n---\n", "routes"},
		{"a tool with a backend prefix", "---\ntools:\n  'asdf:python': '3.13'\n---\n", "tools.asdf:python"},
		{"a tool from a repository", "---\ntools:\n  'ubi:cli/cli': '2.0'\n---\n", "tools.ubi:cli/cli"},
		{"a tool from a plugin address", "---\ntools:\n  'https://example.com/plugin.git': '1.0'\n---\n", "tools.https://example.com/plugin.git"},
		{"a tool from a path", "---\ntools:\n  './tools/python': '3.13'\n---\n", "tools../tools/python"},
		{"a moving tool version", "---\ntools:\n  python: latest\n---\n", "tools.python"},
		{"an empty tool version", "---\ntools:\n  python: ''\n---\n", "tools.python"},
		{"a tool version mise reads as a path", "---\ntools:\n  python: 'path:/opt/python'\n---\n", "tools.python"},
		{"an unquoted tool version YAML reads as a number", "---\ntools:\n  python: 3.10\n---\n", "tools.python"},
		{"more tools than the bound", "---\ntools:\n" + strings.Join(tools, "\n") + "\n---\n", "tools"},
	} {
		t.Run(c.label, func(t *testing.T) {
			if problems := strings.Join(refused(t, c.text), " "); !strings.Contains(problems, c.problem) {
				t.Errorf("problems %q do not name %q", problems, c.problem)
			}
		})
	}
}

func TestAPreviewNamesUpToFiveRoutes(t *testing.T) {
	parsed := parse(t, "---\npreview:\n  command: [x]\n  port: 4000\n  routes: [/, /a, /b, /c, /d]\n---\n")
	preview, _ := parsed.Definition.Preview.Get()
	if routes, _ := preview.Routes.Get(); !slices.Equal(routes, []string{"/", "/a", "/b", "/c", "/d"}) {
		t.Fatalf("routes %v", routes)
	}
}

func TestLanguageToolsAreOneAdoptedValueThatReplacesKeepsOrClearsTheInheritedOne(t *testing.T) {
	parsed := parse(t, "---\ntools:\n  python: '3.13'\n  java: temurin-21\n---\n")
	tools := cstore.Record[string]{{Key: "python", Value: "3.13"}, {Key: "java", Value: "temurin-21"}}
	if got, _ := parsed.Definition.Tools.Get(); !reflect.DeepEqual(got, schemaset.Record[string](tools)) {
		t.Fatalf("tools %v", got)
	}
	operations, settings := factory.FactoryDefinitionParts(parsed.Definition, cstore.ProfileFactory{})
	// Tools are no operational setting: they travel with the adopted profile only.
	if operations.PollIntervalMS != nil || operations.MaxConcurrent != nil || operations.StallMS != nil ||
		operations.TurnTimeoutMS != nil || operations.ReadTimeoutMS != nil || len(operations.MaxConcurrentByState) != 0 {
		t.Errorf("operations %+v", operations)
	}
	if !reflect.DeepEqual(settings, cstore.ProfileFactory{Tools: tools}) {
		t.Errorf("settings %+v", settings)
	}
	inherited := cstore.ProfileFactory{Tools: cstore.Record[string]{{Key: "python", Value: "3.12"}, {Key: "go", Value: "1.23"}}}
	// A declared map replaces the inherited one whole: a tool it leaves out is not installed.
	if _, s := factory.FactoryDefinitionParts(parsed.Definition, inherited); !reflect.DeepEqual(s.Tools, tools) {
		t.Errorf("over inherited %v", s.Tools)
	}
	if _, s := factory.FactoryDefinitionParts(runtime.FactoryDefinition{}, inherited); !reflect.DeepEqual(s.Tools, inherited.Tools) {
		t.Errorf("kept %v", s.Tools)
	}
	cleared := parse(t, "---\ntools: {}\n---\n")
	if _, s := factory.FactoryDefinitionParts(cleared.Definition, inherited); !reflect.DeepEqual(s, cstore.ProfileFactory{}) {
		t.Errorf("cleared %+v", s)
	}
}

func TestReadsTheSymphonyKeysMiloHonoursAndSplitsOperationalSettings(t *testing.T) {
	parsed := parse(t, symphony)
	want := []string{"tracker.kind", "tracker.endpoint", "tracker.api_key", "tracker.project_slug", "workspace",
		"codex.command", "codex.approval_policy", "server"}
	if !slices.Equal(parsed.Ignored, want) {
		t.Errorf("ignored %v", parsed.Ignored)
	}
	operations, settings := factory.FactoryDefinitionParts(parsed.Definition, cstore.ProfileFactory{})
	wantOperations := cstore.FactoryOperations{
		PollIntervalMS: ptr(90_000.0), MaxConcurrent: ptr(4.0),
		MaxConcurrentByState: cstore.Record[float64]{{Key: "in progress", Value: 2}},
		StallMS:              ptr(600_000.0), TurnTimeoutMS: ptr(900_000.0), ReadTimeoutMS: ptr(8_000.0),
	}
	if !reflect.DeepEqual(operations, wantOperations) {
		t.Errorf("operations %+v", operations)
	}
	wantSettings := cstore.ProfileFactory{
		Tracker: &cstore.ProfileFactoryTracker{ActiveStates: []string{"Todo", "In Progress"},
			TerminalStates: []string{"Done", "Cancelled"}, RequiredLabels: []string{"Agent"}},
		Agent: &cstore.ProfileFactoryAgent{MaxTurns: ptr(12.0), RetryBackoffMaxMS: ptr(120_000.0)},
		Hooks: &cstore.ProfileFactoryHooks{AfterCreate: ptr("bun install --frozen-lockfile"), BeforeRun: ptr("git status"),
			TimeoutMS: ptr(120_000.0)},
	}
	if !reflect.DeepEqual(settings, wantSettings) {
		t.Errorf("settings %+v", settings)
	}
}

func TestCapsOperationalSettingsByTheInstallationAndUsesTheStricterSilenceLimit(t *testing.T) {
	parsed := parse(t, symphony)
	operations, _ := factory.FactoryDefinitionParts(parsed.Definition, cstore.ProfileFactory{})
	got := factory.Effective(&operations, 3)
	want := factory.EffectiveOperations{PollIntervalMS: 90_000, MaxConcurrent: 3,
		MaxConcurrentByState: schemaset.Record[float64]{{Key: "in progress", Value: 2}}, StallMS: 600_000, ReadTimeoutMS: 8_000}
	if !reflect.DeepEqual(got, want) {
		t.Errorf("effective %+v", got)
	}
	defaults := factory.Effective(nil, 10)
	want = factory.EffectiveOperations{PollIntervalMS: 60_000, MaxConcurrent: 10,
		MaxConcurrentByState: schemaset.Record[float64]{}, StallMS: 300_000, ReadTimeoutMS: 5_000}
	if !reflect.DeepEqual(defaults, want) {
		t.Errorf("defaults %+v", defaults)
	}
}

func TestRejectsWhatSymphonyRefuses(t *testing.T) {
	ci := make([]string, 101)
	for i := range ci {
		ci[i] = fmt.Sprintf("c%d", i)
	}
	for _, c := range []struct{ label, text, problem string }{
		{"zero turns", "---\nagent:\n  max_turns: 0\n---\n", "agent.max_turns"},
		{"a negative hook timeout", "---\nhooks:\n  timeout_ms: -1\n---\n", "hooks.timeout_ms"},
		{"a zero poll interval", "---\npolling:\n  interval_ms: 0\n---\n", "polling.interval_ms"},
		{"zero concurrency", "---\nagent:\n  max_concurrent_agents: 0\n---\n", "agent.max_concurrent_agents"},
		{"a fractional turn limit", "---\nagent:\n  max_turns: 2.5\n---\n", "agent.max_turns"},
		{"a fractional stall time", "---\ncodex:\n  stall_timeout_ms: 90000.5\n---\n", "codex.stall_timeout_ms"},
		{"a poll interval that is no number", "---\npolling:\n  interval_ms: soon\n---\n", "polling.interval_ms"},
		{"a per-state concurrency that is no map", "---\nagent:\n  max_concurrent_agents_by_state: 3\n---\n", "agent.max_concurrent_agents_by_state"},
		{"a Milo list past its bound", "---\nrequiredCi: [" + strings.Join(ci, ", ") + "]\n---\n", "requiredCi"},
		{"an unknown filter", "{{ issue.title | shout }}", "템플릿"},
		{"an undefined variable", "{{ issue.unknown_field }}", "정의되지 않은 변수"},
		{"a property of a field that is null now", "Fix {{ issue.branch_name.unknown_field }}", "정의되지 않은 변수"},
		{"a property of the attempt", "Work{{ attempt.unknown_field }}.", "정의되지 않은 변수"},
		{"a tag that reads other templates", "{% include 'secrets' %}", "템플릿"},
		{"a state list naming nothing", "---\ntracker:\n  active_states: \" , \"\n---\n", "tracker.active_states"},
		{"a non-integer string", "---\npolling:\n  interval_ms: \"15s\"\n---\n", "polling.interval_ms"},
	} {
		t.Run(c.label, func(t *testing.T) {
			if problems := strings.Join(refused(t, c.text), " "); !strings.Contains(problems, c.problem) {
				t.Errorf("problems %q do not name %q", problems, c.problem)
			}
		})
	}
}

func TestIgnoresUnknownKeysAtEveryLevelWithNoEffectAndNamesThem(t *testing.T) {
	parsed := parse(t, "---\nmerge: always\nagent:\n  max_tokens: 5\n  max_turns: 7\nlimits:\n  round: 3\nx_extension:\n  a: 1\n---\n")
	ignored := slices.Sorted(slices.Values(parsed.Ignored))
	if !slices.Equal(ignored, []string{"agent.max_tokens", "limits.round", "merge", "x_extension"}) {
		t.Errorf("ignored %v", ignored)
	}
	want := runtime.FactoryDefinition{Agent: schemaset.Of(runtime.FactoryDefinitionAgent{MaxTurns: schemaset.Of[int64](7)})}
	if !reflect.DeepEqual(parsed.Definition, want) {
		t.Errorf("definition %+v", parsed.Definition)
	}
	// A section that held only unknown keys inherits like an absent one instead of clearing what it inherits.
	inherited := cstore.ProfileFactory{Agent: &cstore.ProfileFactoryAgent{MaxTurns: ptr(9.0), RetryBackoffMaxMS: ptr(60_000.0)}}
	only := parse(t, "---\nagent:\n  max_tokens: 5\n---\n")
	if !reflect.DeepEqual(only.Definition, runtime.FactoryDefinition{}) {
		t.Errorf("definition %+v", only.Definition)
	}
	if _, s := factory.FactoryDefinitionParts(only.Definition, inherited); !reflect.DeepEqual(s, inherited) {
		t.Errorf("settings %+v", s)
	}
}

func TestIgnoresAnUnknownKeyInsideACheckAndKeepsTheCheck(t *testing.T) {
	parsed := parse(t, "---\nchecks:\n  - name: unit\n    command: [x]\n    retry: 2\n---\n")
	if !slices.Equal(parsed.Ignored, []string{"checks.0.retry"}) {
		t.Errorf("ignored %v", parsed.Ignored)
	}
	if checks, _ := parsed.Definition.Checks.Get(); !reflect.DeepEqual(checks, []runtime.Check{{Name: "unit", Command: []string{"x"}}}) {
		t.Errorf("checks %v", checks)
	}
}

func TestReadsEachCheckKindAndLeavesAnUndeclaredKindUnset(t *testing.T) {
	text := "---\nchecks:\n"
	kinds := []string{"type", "lint", "test", "architecture", "build", "other"}
	for _, kind := range kinds {
		text += "  - name: " + kind + "\n    command: [x]\n    kind: " + kind + "\n"
	}
	text += "  - name: plain\n    command: [y]\n---\n"
	parsed := parse(t, text)
	if len(parsed.Ignored) != 0 {
		t.Errorf("ignored %v", parsed.Ignored)
	}
	checks, _ := parsed.Definition.Checks.Get()
	if len(checks) != len(kinds)+1 {
		t.Fatalf("checks %v", checks)
	}
	for i, kind := range kinds {
		if checks[i].Kind == nil || string(*checks[i].Kind) != kind {
			t.Errorf("check %d kind %v, want %s", i, checks[i].Kind, kind)
		}
	}
	// A check that declares no kind keeps none: it reads as other wherever its kind is judged.
	if checks[len(kinds)].Kind != nil {
		t.Errorf("an undeclared kind reads as %v", *checks[len(kinds)].Kind)
	}
}

func TestReadsACheckTimeLimitWithinItsBoundsAndRefusesOneOutsideThem(t *testing.T) {
	parsed := parse(t, "---\nchecks:\n  - name: e2e\n    command: [x]\n    timeoutMs: 300000\n  - name: unit\n    command: [y]\n"+
		"  - name: low\n    command: [z]\n    timeoutMs: 1000\n  - name: high\n    command: [w]\n    timeoutMs: 3600000\n---\n")
	checks, _ := parsed.Definition.Checks.Get()
	want := []runtime.Check{{Name: "e2e", Command: []string{"x"}, TimeoutMS: ptr(int64(300_000))}, {Name: "unit", Command: []string{"y"}},
		{Name: "low", Command: []string{"z"}, TimeoutMS: ptr(int64(1_000))}, {Name: "high", Command: []string{"w"}, TimeoutMS: ptr(int64(3_600_000))}}
	if !reflect.DeepEqual(checks, want) {
		t.Errorf("checks %+v", checks)
	}
	// A Milo key outside its range is a definition error, never moved to a bound.
	for _, value := range []string{"0", "999", "3600001", "7200000", "1500.5", "'300000'"} {
		problems := refused(t, "---\nchecks:\n  - name: e2e\n    command: [x]\n    timeoutMs: "+value+"\n---\n")
		if !strings.Contains(strings.Join(problems, " "), "checks.0.timeoutMs") {
			t.Errorf("%s: problems %q", value, problems)
		}
	}
}

func TestIgnoresACheckKindMiloDoesNotKnowAndKeepsTheCheck(t *testing.T) {
	parsed := parse(t, "---\nchecks:\n  - name: unit\n    command: [x]\n    kind: unit-test\n"+
		"  - name: lint\n    command: [y]\n    kind: 3\n  - name: vet\n    command: [z]\n    kind: lint\n---\n")
	if !slices.Equal(parsed.Ignored, []string{"checks.0.kind", "checks.1.kind"}) {
		t.Errorf("ignored %v", parsed.Ignored)
	}
	lint := runtime.Lint
	want := []runtime.Check{{Name: "unit", Command: []string{"x"}}, {Name: "lint", Command: []string{"y"}},
		{Name: "vet", Command: []string{"z"}, Kind: &lint}}
	if checks, _ := parsed.Definition.Checks.Get(); !reflect.DeepEqual(checks, want) {
		t.Errorf("checks %+v", checks)
	}
	// The factory loop's definition reads its checks' kinds the same way.
	loop := parse(t, "---\nchecks:\n  - name: unit\n    command: [x]\n    kind: tests\n---\n", cstore.Factory)
	if !slices.Equal(loop.Ignored, []string{"checks.0.kind"}) {
		t.Errorf("ignored %v", loop.Ignored)
	}
}

func TestMovesASymphonyNumberTooLargeForASafeIntegerToTheUpperBound(t *testing.T) {
	for _, c := range []struct {
		text, key string
		value     float64
	}{
		{"---\nagent:\n  max_turns: 100000000000000000000\n---\n", "agent.max_turns", 50},
		{"---\npolling:\n  interval_ms: '9999999999999999'\n---\n", "polling.interval_ms", 600_000},
		{"---\nagent:\n  max_concurrent_agents_by_state:\n    Todo: 100000000000000000000\n---\n", "agent.max_concurrent_agents_by_state.Todo", 50},
	} {
		parsed := parse(t, c.text)
		if !reflect.DeepEqual(parsed.Adjusted, []cstore.FactoryAdjustment{{Key: c.key, Value: c.value}}) {
			t.Errorf("%s: adjusted %v", c.key, parsed.Adjusted)
		}
	}
}

func TestMovesSymphonyNumbersOutsideMiloRangesToTheNearestBoundAndNamesEach(t *testing.T) {
	parsed := parse(t, strings.Join([]string{"---", "polling:", "  interval_ms: 1000", "agent:", "  max_concurrent_agents: 500",
		"  max_turns: '80'", "  max_retry_backoff_ms: 99999999", "codex:", "  stall_timeout_ms: 1", "  turn_timeout_ms: 99999999",
		"  read_timeout_ms: 10", "hooks:", "  timeout_ms: 99999999", "---", ""}, "\n"))
	if len(parsed.Ignored) != 0 {
		t.Errorf("ignored %v", parsed.Ignored)
	}
	want := []cstore.FactoryAdjustment{{Key: "polling.interval_ms", Value: 60_000}, {Key: "agent.max_concurrent_agents", Value: 50},
		{Key: "agent.max_turns", Value: 50}, {Key: "agent.max_retry_backoff_ms", Value: 3_600_000},
		{Key: "codex.stall_timeout_ms", Value: 60_000}, {Key: "codex.turn_timeout_ms", Value: 3_600_000},
		{Key: "codex.read_timeout_ms", Value: 1_000}, {Key: "hooks.timeout_ms", Value: 600_000}}
	if !reflect.DeepEqual(parsed.Adjusted, want) {
		t.Errorf("adjusted %v", parsed.Adjusted)
	}
	operations, settings := factory.FactoryDefinitionParts(parsed.Definition, cstore.ProfileFactory{})
	if *operations.PollIntervalMS != 60_000 || *operations.MaxConcurrent != 50 || *operations.StallMS != 60_000 ||
		*operations.TurnTimeoutMS != 3_600_000 || *operations.ReadTimeoutMS != 1_000 {
		t.Errorf("operations %+v", operations)
	}
	wantSettings := cstore.ProfileFactory{Agent: &cstore.ProfileFactoryAgent{MaxTurns: ptr(50.0), RetryBackoffMaxMS: ptr(3_600_000.0)},
		Hooks: &cstore.ProfileFactoryHooks{TimeoutMS: ptr(600_000.0)}}
	if !reflect.DeepEqual(settings, wantSettings) {
		t.Errorf("settings %+v", settings)
	}
	// A value inside the range is not reported.
	if inside := parse(t, "---\npolling:\n  interval_ms: 120000\n---\n"); len(inside.Adjusted) != 0 {
		t.Errorf("inside adjusted %v", inside.Adjusted)
	}
}

func TestIgnoresEachPerStateConcurrencyEntrySymphonyIgnoresAndKeepsTheRest(t *testing.T) {
	parsed := parse(t, "---\nagent:\n  max_concurrent_agents_by_state:\n    Todo: 0\n    Review: many\n    \"  \": 2\n    In Progress: 2\n    Merging: 99\n---\n")
	ignored := slices.Sorted(slices.Values(parsed.Ignored))
	if !slices.Equal(ignored, []string{"agent.max_concurrent_agents_by_state.  ", "agent.max_concurrent_agents_by_state.Review",
		"agent.max_concurrent_agents_by_state.Todo"}) {
		t.Errorf("ignored %q", ignored)
	}
	if !reflect.DeepEqual(parsed.Adjusted, []cstore.FactoryAdjustment{{Key: "agent.max_concurrent_agents_by_state.Merging", Value: 50}}) {
		t.Errorf("adjusted %v", parsed.Adjusted)
	}
	operations, _ := factory.FactoryDefinitionParts(parsed.Definition, cstore.ProfileFactory{})
	if !reflect.DeepEqual(operations.MaxConcurrentByState, cstore.Record[float64]{{Key: "in progress", Value: 2}, {Key: "merging", Value: 50}}) {
		t.Errorf("by state %v", operations.MaxConcurrentByState)
	}
	// A map with no valid entry leaves the per-state limits to the installation.
	none := parse(t, "---\nagent:\n  max_concurrent_agents_by_state:\n    Todo: -1\n---\n")
	if !reflect.DeepEqual(none.Definition, runtime.FactoryDefinition{}) {
		t.Errorf("definition %+v", none.Definition)
	}
	if operations, _ := factory.FactoryDefinitionParts(none.Definition, cstore.ProfileFactory{}); len(operations.MaxConcurrentByState) != 0 {
		t.Errorf("by state %v", operations.MaxConcurrentByState)
	}
}

func TestTurnsQuietTimeStallJudgementOffWhateverTheTurnTimeout(t *testing.T) {
	for _, value := range []string{"0", "-1", "'-5'"} {
		parsed := parse(t, "---\ncodex:\n  stall_timeout_ms: "+value+"\n  turn_timeout_ms: 600000\n---\n")
		if len(parsed.Adjusted) != 0 {
			t.Errorf("%s: adjusted %v", value, parsed.Adjusted)
		}
		operations, _ := factory.FactoryDefinitionParts(parsed.Definition, cstore.ProfileFactory{})
		if *operations.StallMS != 0 || factory.Effective(&operations, 10).StallMS != 0 {
			t.Errorf("%s: stall %v", value, *operations.StallMS)
		}
	}
}

func TestKeepsABlankRequiredLabelWhichNoTicketCarries(t *testing.T) {
	for _, text := range []string{"---\ntracker:\n  required_labels: [agent, ' ']\n---\n", "---\ntracker:\n  required_labels: 'agent, '\n---\n"} {
		_, settings := factory.FactoryDefinitionParts(parse(t, text).Definition, cstore.ProfileFactory{})
		if settings.Tracker == nil || !slices.Equal(settings.Tracker.RequiredLabels, []string{"agent", ""}) {
			t.Errorf("%q: labels %+v", text, settings.Tracker)
		}
	}
	// A string that names nothing at all is still no list.
	refused(t, "---\ntracker:\n  required_labels: ' , '\n---\n")
}

func TestTheFactoryGoalReadsTheSameFormatIgnoringTheOtherGoalsKeys(t *testing.T) {
	text := "---\nname: Weekly improvement\nschedule:\n  unit: week\n  weekday: 1\n  time: '09:00'\n  timezone: Asia/Seoul\n" +
		"limits:\n  rounds: 6\n  activeMinutes: 90\nchecks:\n  - name: guide-lint\n    command: [node, scripts/lint-guide.mjs]\n" +
		"codex:\n  stall_timeout_ms: 120000\npolling:\n  interval_ms: 60000\ntracker:\n  active_states: [Todo]\n---\n" +
		"Improve the factory for {{ issue.title }}.\n"
	improvement := parse(t, text, cstore.Factory)
	schedule, _ := improvement.Definition.Schedule.Get()
	if !reflect.DeepEqual(schedule, runtime.PatternSchedule{Unit: runtime.Week, Weekday: ptr[int64](1), Time: "09:00", Timezone: "Asia/Seoul"}) {
		t.Errorf("schedule %+v", schedule)
	}
	limits, _ := improvement.Definition.Limits.Get()
	if r, _ := limits.Rounds.Get(); r != 6 {
		t.Errorf("rounds %d", r)
	}
	if improvement.Definition.Polling.Present {
		t.Error("the factory goal took polling")
	}
	if !slices.Contains(improvement.Ignored, "polling") || !slices.Contains(improvement.Ignored, "tracker") {
		t.Errorf("ignored %v", improvement.Ignored)
	}
	// The same file at the product path takes the polling and tracker keys and ignores the schedule.
	product := parse(t, text)
	if polling, _ := product.Definition.Polling.Get(); !reflect.DeepEqual(polling.IntervalMS, schemaset.Of[int64](60000)) {
		t.Errorf("polling %+v", polling)
	}
	if !slices.Contains(product.Ignored, "schedule") {
		t.Errorf("ignored %v", product.Ignored)
	}
	// A schedule is validated like any other key.
	refused(t, "---\nschedule:\n  unit: week\n  time: 9am\n---\n", cstore.Factory)
}

func TestMetricsKeysLeftOutTakeTheDefault(t *testing.T) {
	parsed := parse(t, "---\nmetrics:\n  tension: rounds\n  window_days: 14\n---\n")
	_, settings := factory.FactoryDefinitionParts(parsed.Definition, cstore.ProfileFactory{})
	if !reflect.DeepEqual(settings.Metrics, &cstore.ProfileFactoryMetrics{Goal: cstore.CompletionRate, Tension: cstore.Rounds, WindowDays: 14}) {
		t.Errorf("metrics %+v", settings.Metrics)
	}
}

func TestTheMetricsWindowIsOneToNinetyDays(t *testing.T) {
	for _, days := range []string{"1", "90"} {
		parse(t, "---\nmetrics:\n  window_days: "+days+"\n---\n", cstore.Factory)
	}
	for _, days := range []string{"0", "91"} {
		refused(t, "---\nmetrics:\n  window_days: "+days+"\n---\n", cstore.Factory)
	}
}

func TestASymphonyWorkflowFileAsWrittenForSymphony(t *testing.T) {
	text := "---\ntracker:\n  kind: linear\n  endpoint: https://api.linear.app/graphql\n  api_key: $LINEAR_API_KEY\n" +
		"  project_slug: orders\n  active_states: Todo, In Progress\n  terminal_states: [Done, Cancelled]\npolling:\n" +
		"  interval_ms: \"90000\"\nworkspace:\n  root: ~/symphony_workspaces\nhooks:\n  after_create: |\n" +
		"    git clone git@github.com:team/orders.git .\nagent:\n  max_concurrent_agents: 10\n  max_turns: 20\ncodex:\n" +
		"  command: codex app-server\n---\nYou are working on {{ issue.identifier }}: {{ issue.title }}\n"
	parsed := parse(t, text)
	if !slices.Equal(parsed.Ignored, []string{"tracker.kind", "tracker.endpoint", "tracker.api_key", "tracker.project_slug", "workspace", "codex.command"}) {
		t.Errorf("ignored %v", parsed.Ignored)
	}
	tracker, _ := parsed.Definition.Tracker.Get()
	if states, _ := tracker.ActiveStates.Get(); !slices.Equal(states, []string{"Todo", "In Progress"}) {
		t.Errorf("active states %v", states)
	}
	if polling, _ := parsed.Definition.Polling.Get(); !reflect.DeepEqual(polling.IntervalMS, schemaset.Of[int64](90_000)) {
		t.Errorf("polling %+v", polling)
	}
}

func TestEverySymphonySpecificationKeyIsTakenOrReportedAsIgnored(t *testing.T) {
	entries := []struct{ key, value, treatment string }{
		{"tracker.kind", `"linear"`, "ignored"},
		{"tracker.provider", `{"project_slug":"orders","api_key":"$LINEAR_API_KEY"}`, "ignored"},
		{"tracker.required_labels", `["milo"]`, "taken"},
		{"tracker.active_states", `["Todo","In Progress"]`, "taken"},
		{"tracker.terminal_states", `["Done","Cancelled"]`, "taken"},
		{"polling.interval_ms", `90000`, "taken"},
		{"workspace.root", `"~/symphony_workspaces"`, "ignored"},
		{"hooks.after_create", `"git clone git@github.com:team/orders.git ."`, "taken"},
		{"hooks.before_run", `"npm ci"`, "taken"},
		{"hooks.after_run", `"echo done"`, "taken"},
		{"hooks.before_remove", `"echo bye"`, "taken"},
		{"hooks.timeout_ms", `60000`, "taken"},
		{"agent.max_concurrent_agents", `4`, "taken"},
		{"agent.max_turns", `10`, "taken"},
		{"agent.max_retry_backoff_ms", `300000`, "taken"},
		{"agent.max_concurrent_agents_by_state", `{"todo":2}`, "taken"},
		{"codex.command", `"codex app-server"`, "ignored"},
		{"codex.approval_policy", `"never"`, "ignored"},
		{"codex.thread_sandbox", `"workspace-write"`, "ignored"},
		{"codex.turn_sandbox_policy", `{"type":"workspaceWrite"}`, "ignored"},
		{"codex.turn_timeout_ms", `3600000`, "taken"},
		{"codex.read_timeout_ms", `5000`, "taken"},
		{"codex.stall_timeout_ms", `300000`, "taken"},
	}
	reported := func(key string) string {
		if strings.HasPrefix(key, "workspace.") {
			return "workspace"
		}
		return key
	}
	for _, e := range entries {
		section, child, _ := strings.Cut(e.key, ".")
		parsed := parse(t, "---\n"+section+":\n  "+child+": "+e.value+"\n---\nWork on {{ issue.identifier }}: {{ issue.title }}.\n")
		if e.treatment == "ignored" {
			if !slices.Equal(parsed.Ignored, []string{reported(e.key)}) || !reflect.DeepEqual(parsed.Definition, runtime.FactoryDefinition{}) {
				t.Errorf("%s: ignored %v, definition %+v", e.key, parsed.Ignored, parsed.Definition)
			}
			continue
		}
		if len(parsed.Ignored) != 0 || reflect.DeepEqual(parsed.Definition, runtime.FactoryDefinition{}) {
			t.Errorf("%s: ignored %v, definition %+v", e.key, parsed.Ignored, parsed.Definition)
		}
	}
	for _, key := range factory.IgnoredKeys {
		if strings.Contains(key, "LINEAR") {
			t.Fatal("unexpected key")
		}
	}
}

func TestFindsTheProblemsTheFileAloneDecidesForBothGoals(t *testing.T) {
	valid := "---\npolling:\n  interval_ms: 5\nunknown_key: 1\nchecks:\n  - name: unit\n    command: [node, --test]\n---\nWork on {{ issue.title }}.\n"
	for _, goal := range []cstore.FactoryGoal{cstore.Product, cstore.Factory} {
		for _, c := range []struct{ label, text, problem string }{
			{"an unclosed front matter", "---\npolling: {}\n", factory.ProblemUnclosed},
			{"YAML that does not parse", "---\nlimits: [1\n---\n", factory.ProblemYAML},
			{"front matter that is no map", "---\n- one\n---\n", factory.ProblemMapping},
			{"a value of the wrong type", "---\nlimits:\n  rounds: many\n---\n", "limits.rounds: Invalid input: expected number, received string"},
			{"a template variable the work never has", "Work on {{ secret_thing }}.\n", profiledomain.TemplateProblem("{{ secret_thing }}")},
		} {
			if problems := refused(t, c.text, goal); !slices.Equal(problems, []string{c.problem}) {
				t.Errorf("%s %s: %q", goal, c.label, problems)
			}
		}
		parsed := parse(t, valid, goal)
		if !slices.Equal(parsed.Ignored, []string{"unknown_key"}) && !(goal == cstore.Factory && slices.Equal(parsed.Ignored, []string{"polling", "unknown_key"})) {
			t.Errorf("%s: ignored %v", goal, parsed.Ignored)
		}
	}
}

func TestReportsAtMostTwentyProblemsInTheSchemasOrder(t *testing.T) {
	items := make([]string, 30)
	for i := range items {
		items[i] = fmt.Sprint(i)
	}
	problems := refused(t, "---\nrequiredCi: ["+strings.Join(items, ", ")+"]\nlimits: {rounds: 0}\n---\n")
	if len(problems) != factory.ProblemsMax || problems[0] != "requiredCi.0: Invalid input: expected string, received number" {
		t.Errorf("problems %q", problems)
	}
}

func TestReadsNestingToAThousandLevelsAndRefusesDeeper(t *testing.T) {
	parse(t, "---\nx_deep: "+strings.Repeat("[", 999)+strings.Repeat("]", 999)+"\n---\n")
	if problems := refused(t, "---\nx_deep: "+strings.Repeat("[", 1001)+strings.Repeat("]", 1001)+"\n---\n"); problems[0] != factory.ProblemYAML {
		t.Errorf("problems %q", problems)
	}
}

func TestStallLimitFallsBackToTheDefaultWithJudgementOff(t *testing.T) {
	for _, c := range []struct {
		stall *float64
		want  float64
	}{{nil, 300_000}, {ptr(0.0), 300_000}, {ptr(-5.0), 300_000}, {ptr(90_000.0), 90_000}} {
		if got := factory.StallLimitMS(c.stall); got != c.want {
			t.Errorf("%v: %v", c.stall, got)
		}
	}
}

// A polling interval a definition applied under the earlier bounds (10 seconds to 10 minutes) is read within the
// current ones, as a definition read now would move it; one within them is read as it is.
func TestAStoredPollingIntervalIsReadWithinTheCurrentBounds(t *testing.T) {
	for stored, want := range map[float64]float64{10_000: 60_000, 30_000: 60_000, 90_000: 90_000, 900_000: 600_000} {
		if got := factory.Effective(&cstore.FactoryOperations{PollIntervalMS: ptr(stored)}, 10).PollIntervalMS; got != want {
			t.Errorf("stored %v: read %v, want %v", stored, got, want)
		}
	}
}

// A definition's token limit is read as written up to the service capacity.
func TestReadsATokenLimitUpToTheServiceCapacity(t *testing.T) {
	limits, _ := parse(t, "---\nlimits:\n  tokens: 200000000\n---\n").Definition.Limits.Get()
	if tokens, ok := limits.Tokens.Get(); !ok || tokens != 200_000_000 {
		t.Errorf("tokens %d (%v)", tokens, ok)
	}
}
