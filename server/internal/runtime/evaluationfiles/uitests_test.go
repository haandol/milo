package evaluationfiles

import (
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"testing"
	"unicode/utf16"

	"github.com/haandol/milo/server/internal/contract/runtime"
)

// The scenarios, accounts and sign-in of the UI test cases: two planned scenarios and one declared account.
var (
	uiScenarios = []string{"balance-after", "notes-kept"}
	uiAccounts  = []string{"member"}
)

// uiFile is a UI test file's content: a contract UI test of the scenario with the steps given, or one goto step.
func uiFile(t *testing.T, scenario string, account *string, steps ...map[string]any) string {
	t.Helper()
	if len(steps) == 0 {
		steps = []map[string]any{{"action": "goto", "route": "/accounts"}}
	}
	test := map[string]any{"scenarioId": scenario, "steps": steps}
	if account != nil {
		test["account"] = *account
	}
	raw, err := json.Marshal(test)
	if err != nil {
		t.Fatal(err)
	}
	return string(raw)
}

func uiPath(name string) string { return UITestDirectory + "/" + name }

func refusal(name string, scenario *string, reason runtime.RuntimeWorkResultUIReportRefusedReason) UIRefusal {
	return UIRefusal{File: uiPath(name), ScenarioID: scenario, Reason: reason}
}

func scenarioIDs(tests []runtime.UITest) []string {
	ids := []string{}
	for _, test := range tests {
		ids = append(ids, test.ScenarioID)
	}
	return ids
}

func sameRefusals(t *testing.T, got, want []UIRefusal) {
	t.Helper()
	if got == nil {
		t.Fatal("the refusals are nil, not a list")
	}
	if len(got) == 0 && len(want) == 0 {
		return
	}
	if !reflect.DeepEqual(got, want) {
		gotJSON, _ := json.Marshal(got)
		wantJSON, _ := json.Marshal(want)
		t.Fatalf("refused\n got %s\nwant %s", gotJSON, wantJSON)
	}
}

// The writer's UI tests are read in file name order as the contract types them, with an account placeholder
// kept as it was written: the runner puts the account's value in only as the step runs.
func TestReadsTheWrittenUITestsInFileNameOrder(t *testing.T) {
	t.Parallel()
	member := "member"
	root := evaluator(t, map[string]string{
		uiPath("b-notes.json"): uiFile(t, "notes-kept", nil),
		uiPath("a-balance.json"): uiFile(t, "balance-after", &member,
			map[string]any{"action": "goto", "route": "/settings"},
			map[string]any{"action": "fill", "target": map[string]any{"by": "name", "name": "Email"}, "value": map[string]any{"from": "account", "account": "member", "field": "username"}},
			map[string]any{"action": "screenshot", "label": "settings"},
		),
	})
	tests, refused := ReadUITests(root, uiScenarios, uiAccounts, true, nil)
	sameRefusals(t, refused, nil)
	route, settings, email, label := "/accounts", "/settings", "Email", "settings"
	field := runtime.Username
	want := []runtime.UITest{
		{ScenarioID: "balance-after", Account: &member, Steps: []runtime.UIStep{
			{Action: runtime.Goto, Route: &settings},
			{Action: runtime.Fill, Target: &runtime.UITarget{By: runtime.Name, Name: &email}, Value: &runtime.UIValue{From: runtime.Account, Account: &member, Field: &field}},
			{Action: runtime.Screenshot, Label: &label},
		}},
		{ScenarioID: "notes-kept", Steps: []runtime.UIStep{{Action: runtime.Goto, Route: &route}}},
	}
	if !reflect.DeepEqual(tests, want) {
		got, _ := json.Marshal(tests)
		t.Fatalf("tests %s", got)
	}
}

// Each file the runner cannot take is refused with its reason, and the files beside it are still read.
func TestRefusesEachUITestFileItCannotTake(t *testing.T) {
	t.Parallel()
	member, guest := "member", "guest"
	shots := func(n int) []map[string]any {
		steps := []map[string]any{}
		for i := range n {
			steps = append(steps, map[string]any{"action": "screenshot", "label": fmt.Sprintf("shot %d", i)})
		}
		return steps
	}
	steps := func(n int) []map[string]any {
		out := []map[string]any{}
		for range n {
			out = append(out, map[string]any{"action": "press", "key": "Tab"})
		}
		return out
	}
	scenario := func(id string) *string { return &id }
	cases := []struct {
		name    string
		files   map[string]string
		login   bool
		probes  []string
		tests   []string
		refused []UIRefusal
	}{
		{
			name:    "a file name that is not a UI test name",
			files:   map[string]string{uiPath("Upper.json"): uiFile(t, "balance-after", nil), uiPath("notes.txt"): uiFile(t, "balance-after", nil), uiPath(".hidden.json"): uiFile(t, "balance-after", nil), uiPath("ok.json"): uiFile(t, "notes-kept", nil)},
			tests:   []string{"notes-kept"},
			refused: []UIRefusal{refusal(".hidden.json", nil, runtime.UnsafePath), refusal("Upper.json", nil, runtime.UnsafePath), refusal("notes.txt", nil, runtime.UnsafePath)},
		},
		{
			name:    "a directory with a UI test name",
			files:   map[string]string{uiPath("nested.json/a.json"): uiFile(t, "balance-after", nil)},
			tests:   []string{},
			refused: []UIRefusal{refusal("nested.json", nil, runtime.UnsafePath)},
		},
		{
			name:    "a probe's own file and a directory of probe files",
			files:   map[string]string{uiPath("probe.json"): "not a UI test", uiPath("lib/shared.cjs"): "shared", uiPath("ok.json"): uiFile(t, "balance-after", nil)},
			probes:  []string{uiPath("probe.json"), uiPath("lib/shared.cjs"), ".milo-evaluation/balance.cjs"},
			tests:   []string{"balance-after"},
			refused: []UIRefusal{refusal("lib", nil, runtime.ProbeFile), refusal("probe.json", nil, runtime.ProbeFile)},
		},
		{
			name:    "not JSON, an unknown action and too many steps",
			files:   map[string]string{uiPath("a.json"): "{", uiPath("b.json"): uiFile(t, "balance-after", nil, map[string]any{"action": "evaluate", "script": "1"}), uiPath("c.json"): uiFile(t, "balance-after", nil, steps(31)...), uiPath("d.json"): uiFile(t, "balance-after", nil, steps(30)...)},
			tests:   []string{"balance-after"},
			refused: []UIRefusal{refusal("a.json", nil, runtime.Malformed), refusal("b.json", nil, runtime.Malformed), refusal("c.json", nil, runtime.Malformed)},
		},
		{
			name:    "a scenario outside the plan",
			files:   map[string]string{uiPath("a.json"): uiFile(t, "unplanned", nil)},
			tests:   []string{},
			refused: []UIRefusal{refusal("a.json", scenario("unplanned"), runtime.UnknownScenario)},
		},
		{
			name:    "a second test of a scenario",
			files:   map[string]string{uiPath("a.json"): uiFile(t, "balance-after", nil), uiPath("b.json"): uiFile(t, "balance-after", nil)},
			tests:   []string{"balance-after"},
			refused: []UIRefusal{refusal("b.json", scenario("balance-after"), runtime.Duplicate)},
		},
		{
			name: "an undeclared account as the test's or a placeholder's",
			files: map[string]string{
				uiPath("a.json"): uiFile(t, "balance-after", &guest),
				uiPath("b.json"): uiFile(t, "notes-kept", nil, map[string]any{"action": "fill", "target": map[string]any{"by": "testId", "testId": "pw"}, "value": map[string]any{"from": "account", "account": "guest", "field": "password"}}),
			},
			login:   true,
			tests:   []string{},
			refused: []UIRefusal{refusal("a.json", scenario("balance-after"), runtime.UnknownAccount), refusal("b.json", scenario("notes-kept"), runtime.UnknownAccount)},
		},
		{
			name: "an account without a declared sign-in",
			files: map[string]string{
				uiPath("a.json"): uiFile(t, "balance-after", &member),
				// A placeholder needs no sign-in.
				uiPath("b.json"): uiFile(t, "notes-kept", nil, map[string]any{"action": "fill", "target": map[string]any{"by": "testId", "testId": "pw"}, "value": map[string]any{"from": "account", "account": "member", "field": "password"}}),
			},
			tests:   []string{"notes-kept"},
			refused: []UIRefusal{refusal("a.json", scenario("balance-after"), runtime.NoLogin)},
		},
		{
			name:    "more than three screenshots",
			files:   map[string]string{uiPath("a.json"): uiFile(t, "balance-after", nil, shots(4)...), uiPath("b.json"): uiFile(t, "notes-kept", nil, shots(3)...)},
			tests:   []string{"notes-kept"},
			refused: []UIRefusal{refusal("a.json", scenario("balance-after"), runtime.TooManyScreenshots)},
		},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			t.Parallel()
			root := evaluator(t, c.files)
			tests, refused := ReadUITests(root, uiScenarios, uiAccounts, c.login, c.probes)
			if got := scenarioIDs(tests); !reflect.DeepEqual(got, c.tests) {
				t.Fatalf("tests %v, want %v", got, c.tests)
			}
			sameRefusals(t, refused, c.refused)
		})
	}
}

// A symbolic link is never followed: a linked file, a linked UI test directory or a linked evaluation
// directory is refused, whatever it names.
func TestRefusesSymbolicLinksToUITests(t *testing.T) {
	t.Parallel()
	elsewhere := evaluator(t, map[string]string{"ui/a.json": uiFile(t, "balance-after", nil)})
	link := func(t *testing.T, root, path, target string) {
		t.Helper()
		if err := os.MkdirAll(filepath.Dir(filepath.Join(root, path)), 0o700); err != nil {
			t.Fatal(err)
		}
		if err := os.Symlink(target, filepath.Join(root, path)); err != nil {
			t.Fatal(err)
		}
	}
	file := evaluator(t, map[string]string{uiPath("ok.json"): uiFile(t, "notes-kept", nil)})
	link(t, file, uiPath("linked.json"), filepath.Join(elsewhere, "ui/a.json"))
	tests, refused := ReadUITests(file, uiScenarios, uiAccounts, false, nil)
	if got := scenarioIDs(tests); !reflect.DeepEqual(got, []string{"notes-kept"}) {
		t.Fatalf("tests %v", got)
	}
	sameRefusals(t, refused, []UIRefusal{refusal("linked.json", nil, runtime.UnsafePath)})

	directory := evaluator(t, map[string]string{".milo-evaluation/probe.cjs": "probe"})
	link(t, directory, UITestDirectory, filepath.Join(elsewhere, "ui"))
	// A link that stays inside the workspace is refused too.
	inside := evaluator(t, map[string]string{".milo-evaluation/other/a.json": uiFile(t, "balance-after", nil)})
	link(t, inside, UITestDirectory, "other")
	evaluation := t.TempDir()
	link(t, evaluation, ".milo-evaluation", elsewhere)
	notDirectory := evaluator(t, map[string]string{UITestDirectory: uiFile(t, "balance-after", nil)})
	for name, root := range map[string]string{"a linked UI test directory": directory, "a link inside the workspace": inside, "a linked evaluation directory": evaluation, "a file in its place": notDirectory} {
		tests, refused := ReadUITests(root, uiScenarios, uiAccounts, false, nil)
		if len(tests) != 0 || tests == nil {
			t.Errorf("%s: tests %v", name, tests)
		}
		sameRefusals(t, refused, []UIRefusal{{File: UITestDirectory, Reason: runtime.UnsafePath}})
	}
}

// No UI test directory means no UI tests and no refusal; a workspace that cannot be opened is one refusal.
func TestAMissingDirectoryHoldsNoUITestsAndAnUnopenedWorkspaceIsRefused(t *testing.T) {
	t.Parallel()
	for name, root := range map[string]string{
		"no evaluation directory": evaluator(t, map[string]string{"PLAN.json": "{}"}),
		"no UI test directory":    evaluator(t, map[string]string{".milo-evaluation/probe.cjs": "probe"}),
	} {
		tests, refused := ReadUITests(root, uiScenarios, uiAccounts, true, nil)
		if tests == nil || len(tests) != 0 {
			t.Errorf("%s: tests %v", name, tests)
		}
		sameRefusals(t, refused, nil)
	}
	tests, refused := ReadUITests(filepath.Join(t.TempDir(), "missing"), uiScenarios, uiAccounts, true, nil)
	if tests == nil || len(tests) != 0 {
		t.Fatalf("tests %v", tests)
	}
	sameRefusals(t, refused, []UIRefusal{{File: UITestDirectory, Reason: runtime.UnsafePath}})
}

// At most five files are read, each of at most 50,000 bytes and 100,000 together; a file past a limit is
// refused and a later file that fits is still read.
func TestReadsUITestFilesWithinTheirLimits(t *testing.T) {
	t.Parallel()
	padded := func(scenario string, size int) string {
		content := uiFile(t, scenario, nil)
		return content + strings.Repeat(" ", size-len(content))
	}
	six := map[string]string{}
	for i := range 6 {
		six[uiPath(fmt.Sprintf("t%d.json", i))] = uiFile(t, fmt.Sprintf("s%d", i), nil)
	}
	tests, refused := ReadUITests(evaluator(t, six), []string{"s0", "s1", "s2", "s3", "s4", "s5"}, nil, false, nil)
	if got := scenarioIDs(tests); !reflect.DeepEqual(got, []string{"s0", "s1", "s2", "s3", "s4"}) {
		t.Fatalf("tests %v", got)
	}
	sameRefusals(t, refused, []UIRefusal{refusal("t5.json", nil, runtime.OverLimit)})

	tests, refused = ReadUITests(evaluator(t, map[string]string{
		uiPath("a.json"): padded("s0", 50_000),
		uiPath("b.json"): padded("s1", 50_001),
		uiPath("c.json"): padded("s2", 40_000),
		uiPath("d.json"): padded("s3", 20_000),
		uiPath("e.json"): padded("s4", 10_000),
	}), []string{"s0", "s1", "s2", "s3", "s4"}, nil, false, nil)
	if got := scenarioIDs(tests); !reflect.DeepEqual(got, []string{"s0", "s2", "s4"}) {
		t.Fatalf("tests %v", got)
	}
	sameRefusals(t, refused, []UIRefusal{refusal("b.json", nil, runtime.OverLimit), refusal("d.json", nil, runtime.OverLimit)})
}

// The refusals stay within the contract: at most twenty, each path at most 100 UTF-16 code units and free of
// control characters, whatever names the writer chose.
func TestKeepsTheRefusalsWithinTheContract(t *testing.T) {
	t.Parallel()
	files := map[string]string{}
	for i := range 25 {
		files[uiPath(fmt.Sprintf("bad-%02d.txt", i))] = "x"
	}
	files[uiPath("\u0001ctl\u007f😀"+strings.Repeat("😀", 60))] = "x"
	tests, refused := ReadUITests(evaluator(t, files), uiScenarios, uiAccounts, true, nil)
	if len(tests) != 0 || len(refused) != 20 {
		t.Fatalf("%d tests, %d refusals", len(tests), len(refused))
	}
	first := refused[0].File
	if !strings.HasPrefix(first, UITestDirectory+"/�ctl�😀") || len(utf16.Encode([]rune(first))) > 100 {
		t.Fatalf("the first refusal is %q", first)
	}
	for _, item := range refused {
		for _, r := range item.File {
			if r < 0x20 || r == 0x7f {
				t.Fatalf("%q holds a control character", item.File)
			}
		}
	}
	if refused[19].File != uiPath("bad-18.txt") {
		t.Fatalf("the last kept refusal is %q", refused[19].File)
	}
}

// UI test files never change what the probes are: the declared probes read the same with and without them,
// and a probe's file under the UI test directory stays a probe file after the UI tests are removed.
func TestUITestFilesLeaveTheProbesAsTheyAre(t *testing.T) {
	t.Parallel()
	probes := map[string]string{
		".milo-evaluation/balance.cjs": "balance",
		uiPath("fixture.json"):         `{"amount": 25}`,
	}
	declared := []runtime.EvaluationProbesOutputProbe{declare("balance-after", ".milo-evaluation/balance.cjs", uiPath("fixture.json"))}
	without, err := ReadProbes(evaluator(t, probes), declared, uiScenarios)
	if err != nil {
		t.Fatal(err)
	}
	with := map[string]string{uiPath("balance.json"): uiFile(t, "balance-after", nil), uiPath("broken.json"): "{"}
	for path, content := range probes {
		with[path] = content
	}
	root := evaluator(t, with)
	got, err := ReadProbes(root, declared, uiScenarios)
	if err != nil || !reflect.DeepEqual(got, without) {
		t.Fatalf("with UI test files the probes are %+v (%v), want %+v", got, err, without)
	}
	tests, refused := ReadUITests(root, uiScenarios, uiAccounts, false, []string{".milo-evaluation/balance.cjs", uiPath("fixture.json")})
	if ids := scenarioIDs(tests); !reflect.DeepEqual(ids, []string{"balance-after"}) {
		t.Fatalf("tests %v", ids)
	}
	sameRefusals(t, refused, []UIRefusal{refusal("broken.json", nil, runtime.Malformed), refusal("fixture.json", nil, runtime.ProbeFile)})
	if err := RemoveUITests(root, []string{".milo-evaluation/balance.cjs", uiPath("fixture.json")}); err != nil {
		t.Fatal(err)
	}
	after, err := ReadProbes(root, declared, uiScenarios)
	if err != nil || !reflect.DeepEqual(after, without) {
		t.Fatalf("after removal the probes are %+v (%v)", after, err)
	}
}

// files is every file and link under root, by its slash path, with a link written as "-> target".
func files(t *testing.T, root string) map[string]string {
	t.Helper()
	out := map[string]string{}
	err := filepath.WalkDir(root, func(path string, entry os.DirEntry, err error) error {
		if err != nil {
			return err
		}
		relative, _ := filepath.Rel(root, path)
		switch {
		case entry.Type()&os.ModeSymlink != 0:
			target, err := os.Readlink(path)
			if err != nil {
				return err
			}
			out[filepath.ToSlash(relative)] = "-> " + target
		case entry.IsDir():
			if relative != "." {
				out[filepath.ToSlash(relative)+"/"] = ""
			}
		default:
			content, err := os.ReadFile(path)
			if err != nil {
				return err
			}
			out[filepath.ToSlash(relative)] = string(content)
		}
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	return out
}

// Removal leaves the kept probe files, subdirectories and everything outside the UI test directory, removes
// every other file and link in it, and the directory once it is empty; a linked directory loses only its link.
func TestRemovesTheUITestsButNotTheProbeFiles(t *testing.T) {
	t.Parallel()
	root := evaluator(t, map[string]string{
		"PLAN.json":                    "{}",
		".milo-evaluation/balance.cjs": "balance",
		uiPath("a.json"):               "a",
		uiPath("Upper.txt"):            "upper",
		uiPath("fixture.json"):         "fixture",
		uiPath("lib/shared.cjs"):       "shared",
	})
	outside := filepath.Join(t.TempDir(), "outside.json")
	if err := os.WriteFile(outside, []byte("outside"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(outside, filepath.Join(root, uiPath("link.json"))); err != nil {
		t.Fatal(err)
	}
	if err := RemoveUITests(root, []string{".milo-evaluation/balance.cjs", uiPath("fixture.json")}); err != nil {
		t.Fatal(err)
	}
	equalFiles := func(t *testing.T, got, want map[string]string) {
		t.Helper()
		if !reflect.DeepEqual(got, want) {
			t.Fatalf("files %v, want %v", got, want)
		}
	}
	equalFiles(t, files(t, root), map[string]string{
		"PLAN.json":                    "{}",
		".milo-evaluation/":            "",
		".milo-evaluation/balance.cjs": "balance",
		uiPath(""):                     "",
		uiPath("fixture.json"):         "fixture",
		uiPath("lib/"):                 "",
		uiPath("lib/shared.cjs"):       "shared",
	})
	if content, err := os.ReadFile(outside); err != nil || string(content) != "outside" {
		t.Fatalf("the link's target is %q, %v", content, err)
	}

	empty := evaluator(t, map[string]string{".milo-evaluation/balance.cjs": "balance", uiPath("a.json"): "a", uiPath("b.json"): "b"})
	if err := RemoveUITests(empty, nil); err != nil {
		t.Fatal(err)
	}
	equalFiles(t, files(t, empty), map[string]string{".milo-evaluation/": "", ".milo-evaluation/balance.cjs": "balance"})

	elsewhere := evaluator(t, map[string]string{"ui/a.json": "a"})
	linked := evaluator(t, map[string]string{".milo-evaluation/balance.cjs": "balance"})
	if err := os.Symlink(filepath.Join(elsewhere, "ui"), filepath.Join(linked, UITestDirectory)); err != nil {
		t.Fatal(err)
	}
	if err := RemoveUITests(linked, nil); err != nil {
		t.Fatal(err)
	}
	equalFiles(t, files(t, linked), map[string]string{".milo-evaluation/": "", ".milo-evaluation/balance.cjs": "balance"})
	equalFiles(t, files(t, elsewhere), map[string]string{"ui/": "", "ui/a.json": "a"})

	none := evaluator(t, map[string]string{"PLAN.json": "{}"})
	if err := RemoveUITests(none, nil); err != nil {
		t.Fatal(err)
	}
	equalFiles(t, files(t, none), map[string]string{"PLAN.json": "{}"})
	if err := RemoveUITests(filepath.Join(t.TempDir(), "missing"), nil); err == nil {
		t.Fatal("a workspace that cannot be opened was cleared")
	}
}

// Whatever a writer puts in a UI test file, reading it neither panics nor fails, and what it takes is a
// contract UI test of a planned scenario.
func FuzzReadUITestsNeverFails(f *testing.F) {
	f.Add(`{"scenarioId":"balance-after","steps":[{"action":"goto","route":"/accounts"}]}`)
	f.Add(`{"scenarioId":"balance-after","account":"member","steps":[{"action":"screenshot","label":"x"}]}`)
	f.Add("{\"scenarioId\":\"balance-after\xff\",\"steps\":[]}")
	f.Add(`[`)
	f.Fuzz(func(t *testing.T, content string) {
		root := evaluator(t, map[string]string{uiPath("a.json"): content})
		tests, refused := ReadUITests(root, uiScenarios, uiAccounts, true, nil)
		if tests == nil || refused == nil || len(tests)+len(refused) != 1 {
			t.Fatalf("tests %v, refused %v", tests, refused)
		}
		for _, test := range tests {
			raw, _ := json.Marshal(test)
			if err := runtime.Validate("uiTest", raw); err != nil {
				t.Fatalf("a taken test is not a contract test: %v", err)
			}
		}
	})
}
