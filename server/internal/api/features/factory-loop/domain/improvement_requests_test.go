package factoryloopdomain

import (
	"reflect"
	"slices"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain/factory"
)

// The improvement request rules: the cases of tests/improvement-batch.test.ts ("what an improvement may change"),
// tests/improvement-request-boundaries.test.ts ("the files and settings an improvement may change") and
// tests/rules-paths.test.ts ("what an improvement batch may change"), with every definition text read as the
// TypeScript parser read it. The builds, comparisons, publication and activation those tests drive belong to the
// factory loop handlers.

const testCheck = "checks:\n  - name: test\n    command: [node, --test]"

func outside(path string) string {
	return "팩토리 정의·하네스 지침·등록 검사가 실행하는 파일만 바꿀 수 있습니다: " + path
}

func equal(t *testing.T, got, want any) {
	t.Helper()
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("got  %#v\nwant %#v", got, want)
	}
}

func batchBase(t *testing.T) runtime.RuntimeSnapshot {
	return snapshotOf(withBase(t, map[string]string{"MILO.md": definition(testCheck + "\nrequiredCi: [test]")}))
}

func TestAllowsThePromptTemplateChecksAndHooksHarnessInstructionsAndMechanicalChecks(t *testing.T) {
	got := violations(batchBase(t), []cstore.FileChange{
		fileChange("MILO.md", str(definition(
			testCheck+"\n  - name: lint\n    command: [node, scripts/lint.js]\nrequiredCi: [test]\nhooks:\n  before_run: npm ci",
			"Run the registered checks before returning."))),
		fileChange("AGENTS.md", str("Run the checks.\n")),
		fileChange("scripts/lint.js", str("process.exit(0)\n")),
	}, nil, recordedParser(t))
	equal(t, got, []string{})
}

func TestRefusesRequiredCiLimitsConcurrencyAgentLimitsCiDefinitionsAndAnInvalidDefinition(t *testing.T) {
	parse := recordedParser(t)
	changed := func(front string) []string {
		return violations(batchBase(t),
			[]cstore.FileChange{fileChange("MILO.md", str(definition(testCheck+"\n"+front)))}, nil, parse)
	}
	equal(t, changed("requiredCi: []"), []string{"필수 외부 CI를 바꿀 수 없습니다."})
	equal(t, changed("requiredCi: [test]\nlimits:\n  rounds: 3\n  activeMinutes: 30"), []string{"실행 한도를 바꿀 수 없습니다."})
	if got := changed("requiredCi: [test]\nagent:\n  max_concurrent_agents: 1"); !slices.Contains(got, "동시 실행과 운영 설정을 바꿀 수 없습니다.") {
		t.Fatalf("got %v", got)
	}
	equal(t, changed("requiredCi: [test]\nagent:\n  max_turns: 50"), []string{"에이전트 한도를 바꿀 수 없습니다."})
	equal(t, violations(batchBase(t),
		[]cstore.FileChange{fileChange("MILO.md", str("---\nagent:\n  max_turns: 0\n---\n"))}, nil, parse),
		[]string{"MILO.md이 올바른 팩토리 정의가 아닙니다."})
	equal(t, violations(batchBase(t),
		[]cstore.FileChange{fileChange(".gitlab-ci.yml", str("stages: []\n"))}, nil, parse),
		[]string{"외부 CI 정의를 바꿀 수 없습니다: .gitlab-ci.yml"})
}

func TestRefusesProductCodeTestsAndCheckConfigurationEvenATestFileACheckRuns(t *testing.T) {
	parse := recordedParser(t)
	got := violations(batchBase(t), []cstore.FileChange{
		fileChange("src/order.ts", str("export const message = \"fixed\"\n")),
		fileChange("tests/order.test.js", nil),
		fileChange("package.json", str("{}\n")),
		fileChange("docs/guide.md", str("Wording.\n")),
	}, nil, parse)
	equal(t, got, []string{outside("src/order.ts"), outside("tests/order.test.js"), outside("package.json"), outside("docs/guide.md")})
	// A file a registered check of the active profile runs is a mechanical check; a test it runs is not.
	registered := checks([]string{"guide", "node", "./scripts/guide-check.mjs"}, []string{"unit", "node", "--test", "tests/order.test.js"})
	equal(t, violations(batchBase(t), []cstore.FileChange{
		fileChange("scripts/guide-check.mjs", str("process.exit(0)\n")),
		fileChange("docs/nested/AGENTS.md", str("Rule.\n")),
	}, registered, parse), []string{})
	equal(t, violations(batchBase(t),
		[]cstore.FileChange{fileChange("tests/order.test.js", str("ok\n"))}, registered, parse),
		[]string{outside("tests/order.test.js")})
}

func TestNamesRemovedHarnessAndCheckFilesAsWeakeningAndRemovedRulesAsForAPersonToJudge(t *testing.T) {
	parse := recordedParser(t)
	base := snapshotOf(withBase(t, map[string]string{"scripts/guide-check.mjs": "check()\n"}))
	registered := checks([]string{"guide", "node", "scripts/guide-check.mjs"})
	equal(t, BatchWeakening(base, []cstore.FileChange{fileChange("AGENTS.md", nil), fileChange("scripts/guide-check.mjs", nil)},
		registered, parse), Weakening{
		Weakening:   []string{"하네스 지침 파일 삭제: AGENTS.md", "등록 검사가 실행하는 파일 삭제: scripts/guide-check.mjs"},
		Unconfirmed: []string{},
	})
	equal(t, BatchWeakening(base, []cstore.FileChange{
		fileChange("AGENTS.md", str("Use node --test.\n")),
		fileChange("scripts/guide-check.mjs", str("process.exit(0)\n")),
	}, registered, parse), Weakening{
		Weakening:   []string{},
		Unconfirmed: []string{"지침 문장을 지웠습니다: AGENTS.md", "등록 검사가 실행하는 파일을 바꿨습니다: scripts/guide-check.mjs"},
	})
	// Adding to the instructions removes nothing.
	equal(t, BatchWeakening(base, []cstore.FileChange{
		fileChange("AGENTS.md", str(recordedLoop(t).BaseFiles["AGENTS.md"]+"Run the checks.\n")),
	}, registered, parse), Weakening{Weakening: []string{}, Unconfirmed: []string{}})
}

func TestReadsTheDefinitionsPromptTemplateAsItsInstructionLines(t *testing.T) {
	parse := recordedParser(t)
	base := snapshotOf(withBase(t, map[string]string{
		"MILO.md": definition(testCheck+"\nrequiredCi: [test]", "Work carefully.\nRun the checks."),
	}))
	// A body that loses a line removes a rule; front matter is no instruction line.
	equal(t, BatchWeakening(base, []cstore.FileChange{fileChange("MILO.md", str(definition(testCheck+"\nrequiredCi: [test]")))},
		nil, parse), Weakening{Weakening: []string{}, Unconfirmed: []string{"지침 문장을 지웠습니다: MILO.md"}})
	equal(t, BatchWeakening(base, []cstore.FileChange{fileChange("MILO.md", nil)}, nil, parse),
		Weakening{Weakening: []string{"하네스 지침 파일 삭제: MILO.md"}, Unconfirmed: []string{}})
	// A file the base lacks weakens nothing.
	equal(t, BatchWeakening(base, []cstore.FileChange{fileChange("docs/development.md", str("New.\n"))}, nil, parse),
		Weakening{Weakening: []string{}, Unconfirmed: []string{}})
}

func TestNeverLetsACheckTheChangeRegistersItselfBringExistingProductCodeOrCheckConfigurationIntoScope(t *testing.T) {
	parse := recordedParser(t)
	files := snapshotOf(withBase(t, map[string]string{
		"MILO.md":      definition(testCheck + "\nrequiredCi: [test]"),
		"package.json": "{\"scripts\":{\"test\":\"node --test\"}}\n",
	}))
	profileChecks := checks([]string{"test", "node", "--test"})
	// The changed definition registers checks that name existing product code and package scripts, and a new
	// check script.
	registering := fileChange("MILO.md", str(definition(testCheck+
		"\n  - name: order\n    command: [node, src/order.ts]\n  - name: scripts\n    command: [node, --check, package.json]\n  - name: guide\n    command: [node, scripts/guide-check.mjs]\nrequiredCi: [test]")))
	changes := []cstore.FileChange{
		registering,
		fileChange("src/order.ts", str("export const message = \"fixed\"\n")),
		fileChange("package.json", str("{\"scripts\":{\"test\":\"exit 0\"}}\n")),
		fileChange("scripts/guide-check.mjs", str("process.exit(0)\n")),
	}
	equal(t, violations(files, changes, profileChecks, parse), []string{outside("src/order.ts"), outside("package.json")})
	// The new check script it registers stays a mechanical check the change may add.
	equal(t, violations(files, []cstore.FileChange{registering, fileChange("scripts/guide-check.mjs", str("process.exit(0)\n"))},
		nil, parse), []string{})
	// Check configuration is no mechanical check, even when a check of the active profile names it, and a new
	// one changes how the existing checks run.
	equal(t, violations(files, []cstore.FileChange{fileChange("package.json", str("{\"scripts\":{\"test\":\"exit 0\"}}\n"))},
		checks([]string{"scripts", "node", "--check", "package.json"}), parse), []string{outside("package.json")})
	equal(t, violations(files, []cstore.FileChange{
		fileChange("MILO.md", str(definition(testCheck+"\n  - name: unit\n    command: [npx, vitest, --config, vitest.config.ts]\nrequiredCi: [test]"))),
		fileChange("vitest.config.ts", str("export default { test: { include: [] } }\n")),
	}, nil, parse), []string{outside("vitest.config.ts")})
	// The weakening judgement reads the same scope: such a change is never weakening-free.
	equal(t, BatchWeakening(files, changes, profileChecks, parse), Weakening{
		Weakening:   []string{"개선이 바꿀 수 없는 파일 변경: src/order.ts", "개선이 바꿀 수 없는 파일 변경: package.json"},
		Unconfirmed: []string{},
	})
}

// settingsFront is the front matter of tests/improvement-request-boundaries.test.ts.
var settingsFront = strings.Join([]string{
	"checks:", "  - name: test", "    command: [node, --test]", "requiredCi: [test]", "landing:", "  enabled: false",
	"tracker:", "  writeBack: true", "  required_labels: [agent]", "tools:", `  node: "24"`, "metrics:",
	"  goal: completion_rate",
}, "\n")

func TestRefusesAChangeOfTheFactoryLoopDefinitionHoweverACheckNamesIt(t *testing.T) {
	parse := recordedParser(t)
	nodeTest := checks([]string{"test", "node", "--test"})
	loopCheck := checks([]string{"test", "node", "--test"}, []string{"loop", "node", "scripts/check-loop.mjs", FactoryLoopPath})
	loopDefinition := "---\nlimits:\n  rounds: 100\n  activeMinutes: 480\n---\n"
	registering := definition(strings.Replace(settingsFront, "requiredCi",
		"  - name: loop\n    command: [node, scripts/check-loop.mjs, "+FactoryLoopPath+"]\nrequiredCi", 1))
	base := snapshotOf(withBase(t, map[string]string{"MILO.md": definition(settingsFront)}))
	withLoop := snapshotOf(withBase(t, map[string]string{"MILO.md": definition(settingsFront), FactoryLoopPath: loopDefinition}))
	baseRegistering := snapshotOf(withBase(t, map[string]string{"MILO.md": registering}))
	refusal := "팩토리 마일로 루프 정의를 바꿀 수 없습니다: " + FactoryLoopPath
	for _, item := range []struct {
		name    string
		base    runtime.RuntimeSnapshot
		changes []cstore.FileChange
		checks  []cstore.DevelopmentCheck
	}{
		{"plain", base, []cstore.FileChange{fileChange(FactoryLoopPath, str(loopDefinition))}, nodeTest},
		{"the change registers a check", base, []cstore.FileChange{
			fileChange("MILO.md", str(registering)), fileChange(FactoryLoopPath, str(loopDefinition)),
		}, nodeTest},
		{"the base registers a check", baseRegistering, []cstore.FileChange{fileChange(FactoryLoopPath, str(loopDefinition))}, nodeTest},
		{"the active profile registers a check", withLoop,
			[]cstore.FileChange{fileChange(FactoryLoopPath, str("---\nlimits:\n  rounds: 9\n---\n"))}, loopCheck},
		{"a deletion", withLoop, []cstore.FileChange{fileChange(FactoryLoopPath, nil)}, loopCheck},
	} {
		if got := violations(item.base, item.changes, item.checks, parse); !slices.Contains(got, refusal) {
			t.Errorf("%s: %v", item.name, got)
		}
	}
}

func TestRefusesAMiloMdChangeOfItsOtherSettingsWithAReasonNamingThem(t *testing.T) {
	parse := recordedParser(t)
	base := snapshotOf(withBase(t, map[string]string{"MILO.md": definition(settingsFront)}))
	for _, item := range []struct{ key, changed string }{
		{"landing", strings.Replace(settingsFront, "enabled: false", "enabled: true", 1)},
		{"tracker", strings.Replace(settingsFront, "required_labels: [agent]", "required_labels: []", 1)},
		{"tracker", strings.Replace(settingsFront, "writeBack: true", "writeBack: false", 1)},
		{"tools", strings.Replace(settingsFront, `node: "24"`, `node: "22"`, 1)},
		{"metrics", strings.Replace(settingsFront, "goal: completion_rate", "goal: ci_first_pass", 1)},
	} {
		got := violations(base, []cstore.FileChange{fileChange("MILO.md", str(definition(item.changed)))},
			checks([]string{"test", "node", "--test"}), parse)
		equal(t, got, []string{"MILO.md의 " + item.key + " 설정은 개선이 바꿀 수 없습니다."})
	}
}

// goParser reads a definition with Milo's own parser, for keys the recorded TypeScript parses predate.
func goParser(text string, goal cstore.FactoryGoal) (runtime.FactoryDefinition, string, bool) {
	parsed, problems := factory.Parse(text, goal, nil)
	if problems != nil {
		return runtime.FactoryDefinition{}, "", false
	}
	return parsed.Definition, parsed.Body, true
}

// An improvement leaves the UI test as it is: its seed command, accounts and login are the administrator's, so
// adding, changing or clearing one is refused with a reason naming it.
func TestRefusesAMiloMdChangeOfItsUITest(t *testing.T) {
	t.Parallel()
	const uiTest = "\nuiTest:\n  seed: [node, seed.mjs]\n  accounts:\n    member:\n      username: member@example.test\n" +
		"      password: local-only-pass"
	withUITest := settingsFront + uiTest
	refusal := []string{"MILO.md의 uiTest 설정은 개선이 바꿀 수 없습니다."}
	for _, item := range []struct{ name, base, changed string }{
		{"added", settingsFront, withUITest},
		{"a password changed", withUITest, strings.Replace(withUITest, "local-only-pass", "other-pass", 1)},
		{"the seed changed", withUITest, strings.Replace(withUITest, "seed.mjs", "seed-all.mjs", 1)},
		{"cleared", withUITest, settingsFront + "\nuiTest: {}"},
	} {
		base := snapshotOf(withBase(t, map[string]string{"MILO.md": definition(item.base)}))
		got := violations(base, []cstore.FileChange{fileChange("MILO.md", str(definition(item.changed)))},
			checks([]string{"test", "node", "--test"}), goParser)
		if !reflect.DeepEqual(got, refusal) {
			t.Errorf("%s: %v", item.name, got)
		}
	}
	// The same UI test kept beside a hook the improvement adds is no change of it.
	base := snapshotOf(withBase(t, map[string]string{"MILO.md": definition(withUITest)}))
	equal(t, violations(base, []cstore.FileChange{fileChange("MILO.md", str(definition(withUITest+"\nhooks:\n  before_run: npm ci")))},
		checks([]string{"test", "node", "--test"}), goParser), []string{})
}

func TestAdmitsAMiloMdChangeOfOnlyItsPromptTemplateRegisteredChecksAndHooks(t *testing.T) {
	base := snapshotOf(withBase(t, map[string]string{"MILO.md": definition(settingsFront)}))
	changed := definition(strings.Replace(settingsFront, "requiredCi",
		"  - name: lint\n    command: [node, scripts/lint.mjs]\nrequiredCi", 1)+"\nhooks:\n  before_run: npm ci",
		"Run the registered checks before returning.")
	equal(t, violations(base, []cstore.FileChange{fileChange("MILO.md", str(changed))},
		checks([]string{"test", "node", "--test"}), recordedParser(t)), []string{})
}

func TestRefusesATestFileARegisteredCheckNamesAndAnyExternalCiPipelineFile(t *testing.T) {
	parse := recordedParser(t)
	tests := violations(snapshotOf(map[string]string{"FooTest.java": "x"}),
		[]cstore.FileChange{fileChange("FooTest.java", str("changed"))}, checks([]string{"unit", "java", "FooTest.java"}), parse)
	if len(tests) == 0 {
		t.Fatal("a test file a check names is changeable")
	}
	pipeline := violations(snapshotOf(map[string]string{".buildkite/pipeline.sh": "x"}),
		[]cstore.FileChange{fileChange(".buildkite/pipeline.sh", str("changed"))}, checks([]string{"ci", "sh", ".buildkite/pipeline.sh"}), parse)
	if !slices.ContainsFunc(pipeline, func(problem string) bool { return strings.Contains(problem, "외부 CI 정의") }) {
		t.Fatalf("pipeline %v", pipeline)
	}
}

func TestWritesTheImprovementRequestAndItsFixedAnalysisAsTypeScript(t *testing.T) {
	fixture := recordedLoop(t)
	input := fixture.Analysis.Input
	title, body := ImprovementRequest(input.Points)
	if title != fixture.Request.Title || body != fixture.Request.Body {
		t.Fatalf("request\n%q %q\n%q %q", title, body, fixture.Request.Title, fixture.Request.Body)
	}
	title, body = ImprovementRequest(nil)
	if title != fixture.EmptyRequest.Title || body != fixture.EmptyRequest.Body {
		t.Fatalf("empty request %q %q", title, body)
	}
	sameJSON(t, ImprovementAnalysis(ImprovementAnalysisInput{
		Points: input.Points, Kept: input.Kept, BaselineID: input.BaselineID, SourceSHA: input.SourceSHA,
		OntologyID: input.OntologyID,
	}), fixture.Analysis.Output)
}

// violations are what the changes alter that an improvement must not (see ImprovementChanges).
func violations(base runtime.RuntimeSnapshot, changes []cstore.FileChange, checks []cstore.DevelopmentCheck, parse DefinitionParser) []string {
	problems, _ := ImprovementChanges(base, changes, checks, parse)
	return problems
}
