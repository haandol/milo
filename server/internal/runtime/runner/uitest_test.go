package runner

import (
	"bytes"
	"context"
	"encoding/json"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/runtime/hooks"
	"github.com/haandol/milo/server/internal/runtime/process"
	"github.com/haandol/milo/server/internal/runtime/sandbox"
	"github.com/haandol/milo/server/internal/runtime/uitest"
	"github.com/haandol/milo/server/internal/runtime/uitest/browsertest"
)

// The UI test lane of an evaluation: a shop whose sign-in only the declared account passes, a candidate that
// adds a "New order" button to its dashboard, and stand-in browsers on each side's descriptors.

const (
	uiPort     = 4100
	uiUsername = "member@example.test"
	uiPassword = "s3cret-local-pass"
)

// uiWork is an evaluation of the phase work with the lane on: a preview, a seed, one account and a declared
// sign-in, and the round's four hooks, of which a side runs only `afterCreate`.
func uiWork(t *testing.T, node string) contract.RuntimeWorkInput {
	t.Helper()
	work := phaseWork(t, node, "evaluate")
	work.RemainingMS = 600_000
	factory := work.Run.Profile.Factory
	factory.Hooks = &contract.FactoryHooks{
		AfterCreate:  pointer("touch hook-ran"),
		BeforeRun:    pointer("touch before-run"),
		AfterRun:     pointer("touch after-run"),
		BeforeRemove: pointer("touch before-remove"),
	}
	factory.Preview = &contract.FactorySettingsPreview{Command: []string{"node", "app.mjs"}, Port: uiPort, ReadySeconds: pointer(int64(1)), Routes: []string{"/", "/dashboard"}}
	factory.UITest = &contract.FactorySettingsUITest{
		Seed:        []string{"node", "seed.mjs"},
		SeedSeconds: pointer(int64(1)),
		Accounts: contract.Record[contract.FactorySettingsUITestAccountsValue]{
			{Key: "member", Value: contract.FactorySettingsUITestAccountsValue{Username: uiUsername, Password: uiPassword}},
		},
		Login: &contract.FactorySettingsUITestLogin{
			Route:    "/login",
			Username: contract.UITarget{By: contract.Name, Name: pointer("Email")},
			Password: contract.UITarget{By: contract.Name, Name: pointer("Password")},
			Submit:   contract.UITarget{By: contract.Role, Role: pointer("button"), Name: pointer("Sign in")},
			Success:  &contract.UIAssert{Kind: contract.Path, Route: pointer("/dashboard")},
		},
	}
	return work
}

// uiShop is the application of a side: the candidate's dashboard also shows a "New order" button.
func uiShop(candidate bool) browsertest.App {
	var app browsertest.App
	app = func(route string, state *browsertest.State) browsertest.Page {
		switch route {
		case "/":
			return browsertest.Page{Texts: []string{"Orders"}}
		case "/login":
			return browsertest.Page{Elements: []browsertest.Element{
				{Role: "textbox", Name: "Email"},
				{Role: "textbox", Name: "Password"},
				{Role: "button", Name: "Sign in", Click: func(typed map[string]string, state *browsertest.State) string {
					if typed["Email"] != uiUsername || typed["Password"] != uiPassword {
						return "/login"
					}
					state.Cookies["user"] = typed["Email"]
					return "/dashboard"
				}},
			}}
		case "/dashboard":
			user := state.Cookies["user"]
			if user == "" {
				page := app("/login", state)
				page.Route = "/login"
				return page
			}
			page := browsertest.Page{Texts: []string{"Welcome, " + user}}
			if candidate {
				page.Elements = []browsertest.Element{{Role: "button", Name: "New order"}}
			}
			return page
		}
		return browsertest.Page{Texts: []string{"Not found"}}
	}
	return app
}

func uiGoto(route string) contract.UIStep {
	return contract.UIStep{Action: contract.Goto, Route: pointer(route)}
}

func uiShows(text string) contract.UIStep {
	return contract.UIStep{Action: contract.Expect, Assert: &contract.UIAssert{Kind: contract.UIAssertKindText, Text: pointer(text)}}
}

func uiShot(label string) contract.UIStep {
	return contract.UIStep{Action: contract.Screenshot, Label: pointer(label)}
}

// uiTests are a signed-in test of the changed balance's scenario and a test of the kept notes' scenario.
func uiTests() []contract.UITest {
	return []contract.UITest{
		{ScenarioID: "balance-after", Account: pointer("member"), Steps: []contract.UIStep{uiShows("Welcome"), uiShot("dashboard")}},
		{ScenarioID: "notes-kept", Steps: []contract.UIStep{uiGoto("/"), uiShows("Orders"), uiShot("home")}},
	}
}

// uiFiles are uiTests as the writer leaves them in the evaluation directory.
func uiFiles(t *testing.T) map[string]string {
	t.Helper()
	tests := uiTests()
	return map[string]string{"balance.json": text(t, tests[0]), "notes.json": text(t, tests[1])}
}

// writeUI is a writer that writes the probes of writeProbes and the given files below the UI test directory.
func writeUI(t *testing.T, node string, files map[string]string) modelAction {
	return func(call modelCall) any {
		for name, content := range files {
			write(t, filepath.Join(call.workspace, ".milo-evaluation/ui", name), content)
		}
		return writeProbes(t, node)(call)
	}
}

// uiSideCall is one side command the stand-in received, with what its workspace held when it started.
type uiSideCall struct {
	side      string
	workspace string
	opts      sandbox.CommandOptions
	prepared  bool
	changed   bool
	browser   *browsertest.Browser
}

// uiStand routes a phase harness's commands: hooks run on the host, a side's command is a stand-in browser on
// its descriptors, and probes run as the phase harness runs them.
type uiStand struct {
	*phaseHarness
	// fail names the methods each side's browser refuses.
	fail map[string]map[string]bool
	// early ends a side's command before its browser starts.
	early map[string]process.Result
	// unconfirmed sides end without a confirmed end once their browser closed.
	unconfirmed map[string]bool
	// capture is the PNG each side's browser captures; nil captures a PNG naming the route.
	capture func(side, route string) []byte
	// started runs when a side's command starts.
	started func(side string)
	seedLog string

	mu    sync.Mutex
	sides []uiSideCall
	hooks []commandCall
}

func newUIStand(t *testing.T, actions []modelAction) *uiStand {
	t.Helper()
	return newUIStandWith(t, actions, harnessOptions{})
}

// newUIStandWith is newUIStand over a runner made with options.
func newUIStandWith(t *testing.T, actions []modelAction, options harnessOptions) *uiStand {
	t.Helper()
	s := &uiStand{phaseHarness: newPhaseHarnessWith(t, actions, options), fail: map[string]map[string]bool{}, early: map[string]process.Result{}, unconfirmed: map[string]bool{}}
	probe := s.iso.commandFn
	s.iso.commandFn = func(ctx context.Context, call commandCall) (process.Result, error) {
		switch {
		case isHookRunner(call.argv):
			s.mu.Lock()
			s.hooks = append(s.hooks, call)
			s.mu.Unlock()
			return s.iso.host(ctx, call)
		case call.argv[0] == s.mise:
			return s.iso.host(ctx, call)
		case call.argv[0] == "bash" && len(call.opts.ExtraFiles) == 2:
			return s.side(call), nil
		}
		return probe(ctx, call)
	}
	return s
}

func (s *uiStand) side(call commandCall) process.Result {
	side := "base"
	if strings.HasPrefix(filepath.Base(filepath.Dir(call.workspace)), "ui-candidate-") {
		side = "candidate"
	}
	record := uiSideCall{
		side: side, workspace: call.workspace, opts: call.opts,
		prepared: exists(filepath.Join(call.workspace, "hook-ran")),
		changed:  exists(filepath.Join(call.workspace, "ledger/extra.md")),
	}
	if s.started != nil {
		s.started(side)
	}
	if result, ok := s.early[side]; ok {
		for _, f := range call.opts.ExtraFiles {
			f.Close()
		}
		s.mu.Lock()
		s.sides = append(s.sides, record)
		s.mu.Unlock()
		return result
	}
	record.browser = &browsertest.Browser{App: uiShop(side == "candidate"), Port: uiPort, Product: "HeadlessChrome/stand-in", Fail: s.fail[side]}
	if s.capture != nil {
		record.browser.Capture = func(route string) []byte { return s.capture(side, route) }
	}
	s.mu.Lock()
	s.sides = append(s.sides, record)
	s.mu.Unlock()
	record.browser.Serve(call.opts.ExtraFiles[0], call.opts.ExtraFiles[1])
	return process.Result{Code: pointer(0), Terminated: !s.unconfirmed[side], Stdout: s.seedLog}
}

func (s *uiStand) sideCalls() []uiSideCall {
	s.mu.Lock()
	defer s.mu.Unlock()
	return slices.Clone(s.sides)
}

func (s *uiStand) hookCalls() []commandCall {
	s.mu.Lock()
	defer s.mu.Unlock()
	return slices.Clone(s.hooks)
}

// testStatuses are each result's status on one side, in order.
func testStatuses(report *contract.RuntimeWorkResultUIReport, candidate bool) []string {
	out := []string{}
	for _, result := range report.Results {
		if candidate {
			out = append(out, string(result.Candidate.Status))
		} else {
			out = append(out, string(result.Base.Status))
		}
	}
	return out
}

func uiReportOf(t *testing.T, result *contract.RuntimeWorkResult) *contract.RuntimeWorkResultUIReport {
	t.Helper()
	if result.UIReport == nil {
		t.Fatalf("no UI test report: %s", text(t, result))
	}
	return result.UIReport
}

// lane are the facts of an evaluation that the lane must never change: what the writer was asked, which
// commands ran and the result itself.
type lane struct {
	prompts  []string
	commands []string
	result   string
}

func observeLane(t *testing.T, work contract.RuntimeWorkInput, files map[string]string) (lane, *uiStand) {
	t.Helper()
	node := nodePath(t)
	var judged []string
	s := newUIStand(t, []modelAction{writeUI(t, node, files), func(call modelCall) any {
		judged = call.files
		return map[string]any{"next": "rebuild", "feedback": "The balance still reads before; store after."}
	}})
	result := s.perform(work)
	observed := lane{result: text(t, result)}
	for _, call := range s.calls {
		observed.prompts = append(observed.prompts, call.opts.opts.Input)
	}
	for _, command := range s.commands {
		observed.commands = append(observed.commands, strings.Join(command.argv, " "))
	}
	// Without the lane the judge's workspace keeps whatever the writer left below the UI test directory.
	for name := range files {
		if !slices.Contains(judged, ".milo-evaluation/ui/"+name) {
			t.Fatalf("the UI test file %s was taken without the lane: %v", name, judged)
		}
	}
	return observed, s
}

func checkLaneOff(t *testing.T, change func(*contract.RuntimeWorkInput)) {
	t.Helper()
	node := nodePath(t)
	files := uiFiles(t)
	base := unchangedBalance(phaseWork(t, node, "evaluate"))
	want, _ := observeLane(t, base, files)
	work := unchangedBalance(uiWork(t, node))
	work.Run.Profile.Factory.Hooks = base.Run.Profile.Factory.Hooks
	change(&work)
	got, s := observeLane(t, work, files)
	equal(t, "writer and judge prompts", got.prompts, want.prompts)
	equal(t, "commands", got.commands, want.commands)
	if got.result != want.result {
		t.Fatalf("the result changed:\n got %s\nwant %s", got.result, want.result)
	}
	if len(s.sideCalls()) != 0 || len(s.hookCalls()) != 0 {
		t.Fatalf("a side or hook ran: %d sides, %d hooks", len(s.sideCalls()), len(s.hookCalls()))
	}
}

func TestUILaneIsOffWithoutPreviewOrUITestAndChangesNothing(t *testing.T) {
	t.Parallel()
	for name, change := range map[string]func(*contract.RuntimeWorkInput){
		"no preview": func(work *contract.RuntimeWorkInput) { work.Run.Profile.Factory.Preview = nil },
		"no UI test": func(work *contract.RuntimeWorkInput) { work.Run.Profile.Factory.UITest = nil },
	} {
		t.Run(name, func(t *testing.T) {
			t.Parallel()
			checkLaneOff(t, change)
		})
	}
}

func TestBenchmarkReplaysRunNoUITests(t *testing.T) {
	t.Parallel()
	checkLaneOff(t, func(work *contract.RuntimeWorkInput) {
		// A replay keeps the preview of its own definition, which its build captures; its evaluation still
		// compares arms by their assessments alone.
		work.Run.Profile.Factory.Preview = nil
		work.Run.Benchmark = &contract.RuntimeWorkInputRunBenchmark{Arm: contract.Current, CaseKey: "case", ID: "benchmark"}
	})
	// The same lane without the benchmark does run: the replay alone turned it off.
	node := nodePath(t)
	work := uiWork(t, node)
	work.Run.Benchmark = &contract.RuntimeWorkInputRunBenchmark{Arm: contract.Current, CaseKey: "case", ID: "benchmark"}
	s := newUIStand(t, []modelAction{writeUI(t, node, uiFiles(t))})
	result := s.perform(work)
	absent(t, result, "uiReport")
	notContains(t, "writer prompt", s.calls[0].opts.opts.Input, `"ui":`, "Also write UI tests")
	if len(s.sideCalls()) != 0 {
		t.Fatal("a benchmark replay ran a UI test side")
	}
}

func TestTheSameProbesAndReceiptsGiveTheSameAssessmentWhateverTheUIResult(t *testing.T) {
	t.Parallel()
	node := nodePath(t)
	malformed := map[string]string{"broken.json": `{"scenarioId":"balance-after","steps":[{"action":"hover"}]}`}
	for _, judged := range []bool{false, true} {
		name := "proven"
		if judged {
			name = "accepted by the judge"
		}
		t.Run(name, func(t *testing.T) {
			t.Parallel()
			// A judged evaluation's balance probe passes on both sides: it proves nothing, and the judge accepts.
			actions := func(files map[string]string) []modelAction {
				writer := writeUI(t, node, files)
				if !judged {
					return []modelAction{writer}
				}
				return []modelAction{func(call modelCall) any {
					answer := writer(call)
					write(t, filepath.Join(call.workspace, ".milo-evaluation/balance.cjs"), "process.exit(0)\n")
					return answer
				}, func(modelCall) any { return map[string]any{"next": "accept", "feedback": "The balance reads after."} }}
			}
			off := newPhaseHarness(t, actions(uiFiles(t)), "")
			offWork := phaseWork(t, node, "evaluate")
			want := text(t, off.perform(offWork).BusinessAssessment)

			for _, variant := range []string{"all pass", "the candidate fails", "only a malformed file", "a side that cannot start"} {
				files := uiFiles(t)
				if variant == "only a malformed file" {
					files = malformed
				}
				s := newUIStand(t, actions(files))
				switch variant {
				case "the candidate fails":
					s.fail["candidate"] = map[string]bool{"Page.navigate": true}
				case "a side that cannot start":
					s.early["base"] = process.Result{Code: pointer(64), Terminated: true}
				}
				result := s.perform(uiWork(t, node))
				if got := text(t, result.BusinessAssessment); got != want {
					t.Fatalf("%s: the assessment changed:\n got %s\nwant %s", variant, got, want)
				}
				absent(t, result, "interrupted", "stalled")
				report := uiReportOf(t, result)
				switch variant {
				case "all pass":
					equal(t, variant, [][]string{testStatuses(report, false), testStatuses(report, true)}, [][]string{{"passed", "passed"}, {"passed", "passed"}})
				case "the candidate fails":
					equal(t, variant, [][]string{testStatuses(report, false), testStatuses(report, true)}, [][]string{{"passed", "passed"}, {"failed", "failed"}})
				case "only a malformed file":
					matches(t, variant, report, map[string]any{"status": "skipped", "skipReason": "no_tests", "tests": []any{},
						"refused": []any{map[string]any{"file": ".milo-evaluation/ui/broken.json", "reason": "malformed"}}})
				case "a side that cannot start":
					matches(t, variant, report.Sides, map[string]any{"base": map[string]any{"ran": false, "reason": "not_ready"}, "candidate": map[string]any{"ran": true}})
				}
			}
		})
	}
}

func TestEachSidePreparesItsOwnWorkspaceWithAfterCreateOutsideTheRoundHooks(t *testing.T) {
	t.Parallel()
	node := nodePath(t)
	s := newUIStand(t, []modelAction{writeUI(t, node, uiFiles(t))})
	result := s.perform(uiWork(t, node))
	report := uiReportOf(t, result)
	matches(t, "report", report, map[string]any{
		"planRevision": 2, "status": "ran", "skipReason": nil, "tests": uiTests(), "refused": []any{},
		"sides": map[string]any{
			"base":      map[string]any{"ran": true, "reason": nil, "preparation": map[string]any{"status": "passed"}, "browser": "HeadlessChrome/stand-in"},
			"candidate": map[string]any{"ran": true, "reason": nil, "preparation": map[string]any{"status": "passed"}, "browser": "HeadlessChrome/stand-in"},
		},
	})
	sides, hookCalls := s.sideCalls(), s.hookCalls()
	if len(sides) != 2 || sides[0].side != "base" || sides[1].side != "candidate" {
		t.Fatalf("sides = %+v", sides)
	}
	// Only `afterCreate` ran, once in each side's own workspace, before the side's command.
	if len(hookCalls) != 2 {
		t.Fatalf("hooks = %d", len(hookCalls))
	}
	for i, call := range hookCalls {
		if call.argv[4] != "touch hook-ran" || call.workspace != sides[i].workspace || !call.opts.DependencyCache {
			t.Fatalf("hook %d = %v in %s", i, call.argv[4], call.workspace)
		}
		// The hook's proxy socket is where a round hook's is, in the task's root beside the side's directory, so
		// its path stays as short as the round's (a Unix socket path holds at most 107 bytes).
		socket := call.opts.Mounts[0]
		if socket.Target != hooks.ProxySocket || filepath.Dir(filepath.Dir(socket.Source)) != filepath.Dir(filepath.Dir(call.workspace)) {
			t.Fatalf("hook %d socket %s for workspace %s", i, socket.Source, call.workspace)
		}
	}
	if sides[0].workspace == sides[1].workspace || sandbox.DependencyCacheOf(sides[0].workspace) == sandbox.DependencyCacheOf(sides[1].workspace) {
		t.Fatalf("the sides share %s", sides[0].workspace)
	}
	for _, side := range sides {
		if !side.prepared || side.changed != (side.side == "candidate") || exists(side.workspace) {
			t.Fatalf("%s side: prepared %v, changed %v, left behind %v", side.side, side.prepared, side.changed, exists(side.workspace))
		}
		opts := side.opts
		if !opts.Loopback || !opts.DependencyCache || len(opts.Mounts) != 0 || opts.Input != domain.AccountsJSON([]domain.UIAccountValue{{Name: "member", Username: uiUsername, Password: uiPassword}}) {
			t.Fatalf("%s side options = %+v", side.side, opts)
		}
	}
	// The round's hooks record nothing of the sides.
	absent(t, result, "hooks")
	equal(t, "root", entries(t, s.root), []string{})
	// The candidate signed in with the declared login before its own steps.
	phases := []string{}
	for _, step := range report.Results[0].Candidate.Steps {
		phases = append(phases, string(step.Phase)+":"+string(step.Status))
	}
	equal(t, "signed-in steps", phases, []string{"login:passed", "login:passed", "login:passed", "login:passed", "login:passed", "test:passed", "test:passed"})
	// Both sides captured the same pages: each capture is carried once.
	if len(report.Screens) != 2 {
		t.Fatalf("screens = %d", len(report.Screens))
	}
}

func TestEachSideRunsWithTheDeclaredToolsAndTheSeedsDefaultTimeLimit(t *testing.T) {
	t.Parallel()
	node := nodePath(t)
	work := uiWork(t, node)
	tools := contract.Record[string]{{Key: "fakepy", Value: "3.13"}}
	work.Run.Profile.Factory.Tools = tools
	s := newUIStandWith(t, []modelAction{writeUI(t, node, uiFiles(t))}, harnessOptions{mise: true})
	if report := uiReportOf(t, s.perform(work)); report.Status != contract.Ran {
		t.Fatalf("report = %s", text(t, report))
	}
	want := &sandbox.Tools{Source: s.toolsRoot(), Path: []string{binPath("fakepy", "3.13")}}
	sides := s.sideCalls()
	if len(sides) != 2 {
		t.Fatalf("sides = %d", len(sides))
	}
	for _, side := range sides {
		equal(t, side.side+" tools", side.opts.Tools, want)
	}
	prepared := 0
	for _, call := range s.hookCalls() {
		if call.argv[4] == "touch hook-ran" {
			prepared++
			equal(t, "afterCreate tools", call.opts.Tools, want)
		}
	}
	if prepared != 2 {
		t.Fatalf("afterCreate ran %d times", prepared)
	}

	settings := *work.Run.Profile.Factory.UITest
	settings.SeedSeconds = nil
	lane := uiLane{preview: *work.Run.Profile.Factory.Preview, test: settings}
	if seconds := lane.launch().SeedSeconds; seconds != 60 {
		t.Fatalf("a seed without a time limit gets %d seconds", seconds)
	}
	// A side's steps take at most five minutes.
	if uitest.SideSteps != 5*time.Minute {
		t.Fatalf("side steps = %v", uitest.SideSteps)
	}
}

func TestAFailedAfterCreateLeavesOnlyThatSideNotRun(t *testing.T) {
	t.Parallel()
	node := nodePath(t)
	work := uiWork(t, node)
	work.Run.Profile.Factory.Hooks.AfterCreate = pointer("test ! -e ledger/extra.md && touch hook-ran")
	s := newUIStand(t, []modelAction{writeUI(t, node, uiFiles(t))})
	result := s.perform(work)
	absent(t, result, "interrupted", "hooks")
	report := uiReportOf(t, result)
	matches(t, "sides", report.Sides, map[string]any{
		"base":      map[string]any{"ran": true, "preparation": map[string]any{"status": "passed"}},
		"candidate": map[string]any{"ran": false, "reason": "preparation_failed", "preparation": map[string]any{"status": "failed"}, "log": "", "browser": nil},
	})
	equal(t, "base", testStatuses(report, false), []string{"passed", "passed"})
	for _, r := range report.Results {
		matches(t, "candidate", r.Candidate, map[string]any{"status": "not_run", "reason": "side_not_run", "steps": []any{}})
	}
	if sides := s.sideCalls(); len(sides) != 1 || sides[0].side != "base" {
		t.Fatalf("sides = %+v", sides)
	}
}

func TestAShortBudgetSkipsTheLaneAndTheEvaluationStillReturns(t *testing.T) {
	t.Parallel()
	node := nodePath(t)
	t.Run("before either side", func(t *testing.T) {
		t.Parallel()
		clock := &fakeClock{}
		s := newUIStand(t, []modelAction{func(call modelCall) any {
			// The writer leaves 100 seconds: past the reserve, too little for a side to start.
			clock.set(500_000)
			return writeUI(t, node, uiFiles(t))(call)
		}})
		s.runner.now = clock.now
		result := s.perform(uiWork(t, node))
		absent(t, result, "interrupted")
		if result.BusinessAssessment == nil || len(result.BusinessAssessment.Receipts) != 2 {
			t.Fatalf("assessment = %s", text(t, result.BusinessAssessment))
		}
		matches(t, "report", uiReportOf(t, result), map[string]any{
			"status": "skipped", "skipReason": "time_exhausted", "sides": nil, "tests": uiTests(), "results": []any{}, "screens": []any{},
		})
		if len(s.sideCalls()) != 0 || len(s.hookCalls()) != 0 {
			t.Fatal("a side started")
		}
	})
	t.Run("after the base", func(t *testing.T) {
		t.Parallel()
		clock := &fakeClock{}
		s := newUIStand(t, []modelAction{writeUI(t, node, uiFiles(t))})
		s.runner.now = clock.now
		s.started = func(side string) {
			if side == "base" {
				clock.set(500_000)
			}
		}
		result := s.perform(uiWork(t, node))
		absent(t, result, "interrupted")
		report := uiReportOf(t, result)
		matches(t, "sides", report.Sides, map[string]any{
			"base": map[string]any{"ran": true}, "candidate": map[string]any{"ran": false, "reason": "time_exhausted", "preparation": nil},
		})
		equal(t, "candidate", testStatuses(report, true), []string{"not_run", "not_run"})
		if len(s.sideCalls()) != 1 || len(s.hookCalls()) != 1 {
			t.Fatalf("%d sides, %d hooks", len(s.sideCalls()), len(s.hookCalls()))
		}
	})
}

func TestAFailedOrUnprovenEvaluationSkipsTheLaneButKeepsItsTests(t *testing.T) {
	t.Parallel()
	node := nodePath(t)
	// A balance probe that passes on both sides proves nothing of the changed balance.
	unproven := fixedProbes(node)
	first := merge(unproven[0].(map[string]any))
	first["files"] = []any{map[string]any{"path": ".milo-evaluation/balance.cjs", "content": "process.exit(0)\n"}}
	unproven[0] = first
	for _, c := range []struct {
		name    string
		failed  bool
		verdict any
		skip    any
	}{
		{"a failed scenario the judge accepts", true, map[string]any{"next": "accept", "feedback": "Fine."}, "scenario_failed"},
		{"an unproven scenario without a choice", false, map[string]any{"next": "pass", "feedback": "Fine."}, "unproven"},
		{"an unproven scenario to rebuild", false, map[string]any{"next": "rebuild", "feedback": "Store after."}, "unproven"},
		{"an unproven scenario the judge accepts", false, map[string]any{"next": "accept", "feedback": "Fine."}, nil},
	} {
		t.Run(c.name, func(t *testing.T) {
			t.Parallel()
			work := uiWork(t, node)
			if c.failed {
				work = unchangedBalance(work)
				work.EvaluationProbes = decode[[]contract.EvaluationProbe](t, fixedProbes(node))
			} else {
				work.EvaluationProbes = decode[[]contract.EvaluationProbe](t, unproven)
			}
			work.EvaluationUITests = uiTests()
			s := newUIStand(t, []modelAction{func(modelCall) any { return c.verdict }})
			result := s.perform(work)
			report := uiReportOf(t, result)
			if c.skip != nil {
				matches(t, "report", report, map[string]any{"status": "skipped", "skipReason": c.skip, "sides": nil, "tests": uiTests(), "results": []any{}})
				if len(s.sideCalls()) != 0 {
					t.Fatal("a side ran")
				}
				return
			}
			matches(t, "report", report, map[string]any{"status": "ran", "skipReason": nil, "tests": uiTests()})
			if len(s.sideCalls()) != 2 {
				t.Fatalf("sides = %d", len(s.sideCalls()))
			}
		})
	}
}

func TestAStalledJudgeStillReportsTheWrittenUITests(t *testing.T) {
	t.Parallel()
	node := nodePath(t)
	files := uiFiles(t)
	files["zz-broken.json"] = "not json"
	s := newUIStand(t, []modelAction{writeUI(t, node, files), func(modelCall) any { return stalledProcess }})
	result := s.perform(unchangedBalance(uiWork(t, node)))
	matches(t, "result", result, map[string]any{"stalled": true, "stalledProcess": "evaluating"})
	equal(t, "report", uiReportOf(t, result), map[string]any{
		"planRevision": 2, "status": "skipped", "skipReason": "not_run", "sides": nil, "tests": uiTests(),
		"refused": []any{map[string]any{"file": ".milo-evaluation/ui/zz-broken.json", "scenarioId": nil, "reason": "malformed"}},
		"results": []any{}, "screens": []any{},
	})
	if len(s.sideCalls()) != 0 || len(s.hookCalls()) != 0 {
		t.Fatal("a side ran for a stalled judge")
	}
}

func TestFixedUITestsRunWithoutTheWriter(t *testing.T) {
	t.Parallel()
	node := nodePath(t)
	work := uiWork(t, node)
	work.EvaluationProbes = decode[[]contract.EvaluationProbe](t, fixedProbes(node))
	work.EvaluationUITests = uiTests()
	s := newUIStand(t, nil)
	result := s.perform(work)
	if len(s.iso.codexes()) != 0 {
		t.Fatal("a model ran")
	}
	report := uiReportOf(t, result)
	matches(t, "report", report, map[string]any{"status": "ran", "tests": uiTests(), "refused": []any{}})
	for i, r := range report.Results {
		if r.ScenarioID != uiTests()[i].ScenarioID || r.Digest != fingerprint(t, uiTests()[i]) {
			t.Fatalf("result %d = %s/%s", i, r.ScenarioID, r.Digest)
		}
	}
	equal(t, "candidate", testStatuses(report, true), []string{"passed", "passed"})
}

func TestTheJudgeNeverSeesUITestFiles(t *testing.T) {
	t.Parallel()
	node := nodePath(t)
	var judged []string
	s := newUIStand(t, []modelAction{func(call modelCall) any {
		for name, content := range uiFiles(t) {
			write(t, filepath.Join(call.workspace, ".milo-evaluation/ui", name), content)
		}
		write(t, filepath.Join(call.workspace, ".milo-evaluation/balance.cjs"), balanceProbe)
		// The notes probe keeps its file below the UI test directory: it belongs to the probe.
		write(t, filepath.Join(call.workspace, ".milo-evaluation/ui/notes.cjs"), notesProbe)
		return map[string]any{"probes": []any{
			map[string]any{"scenarioId": "balance-after", "paths": []any{".milo-evaluation/balance.cjs"}, "command": probeCommand(node, "balance.cjs")},
			map[string]any{"scenarioId": "notes-kept", "paths": []any{".milo-evaluation/ui/notes.cjs"}, "command": probeCommand(node, "ui/notes.cjs")},
		}}
	}, func(call modelCall) any {
		judged = call.files
		return map[string]any{"next": "rebuild", "feedback": "Store after."}
	}})
	result := s.perform(unchangedBalance(uiWork(t, node)))
	equal(t, "judge files", judged, []string{".milo-evaluation/balance.cjs", ".milo-evaluation/ui/notes.cjs", "PLAN.json"})
	matches(t, "report", uiReportOf(t, result), map[string]any{
		"tests":   uiTests(),
		"refused": []any{map[string]any{"file": ".milo-evaluation/ui/notes.cjs", "reason": "probe_file"}},
	})
	matches(t, "receipts", result.BusinessAssessment.Receipts[1], map[string]any{"scenarioId": "notes-kept", "candidate": map[string]any{"status": "passed"}})
}

func TestNoAccountValueLeavesTheEvaluation(t *testing.T) {
	t.Parallel()
	node := nodePath(t)
	files := uiFiles(t)
	// The signed-in dashboard shows the username; a test that expects other text reports what it showed.
	files["balance.json"] = text(t, contract.UITest{ScenarioID: "balance-after", Account: pointer("member"), Steps: []contract.UIStep{uiShows("Goodbye")}})
	s := newUIStand(t, []modelAction{writeUI(t, node, files)})
	s.seedLog = "created " + uiUsername + " with password " + uiPassword + "\n"
	result := s.perform(uiWork(t, node))
	report := uiReportOf(t, result)
	encoded, err := json.Marshal(result)
	if err != nil {
		t.Fatal(err)
	}
	for _, value := range []string{uiUsername, uiPassword} {
		if bytes.Contains(encoded, []byte(value)) {
			t.Fatalf("the result holds an account value: %s", encoded)
		}
	}
	notContains(t, "writer prompt", s.calls[0].opts.opts.Input, uiUsername, uiPassword)
	contains(t, "base log", report.Sides.Base.Log, "[account:member.password]", "[account:member.username]")
	failed := report.Results[0].Candidate.Steps[contract.UILoginStepsMax]
	if failed.Observed == nil || !strings.Contains(*failed.Observed, "Welcome, [account:member.username]") {
		t.Fatalf("the failed step = %s", text(t, failed))
	}
}

func TestAnUnconfirmedUIProcessEndIsOutcomeUnknown(t *testing.T) {
	t.Parallel()
	node := nodePath(t)
	s := newUIStand(t, []modelAction{writeUI(t, node, uiFiles(t))})
	s.unconfirmed["candidate"] = true
	if code := s.performErr(nil, uiWork(t, node)); code != contract.RuntimeErrorOutcomeUnknown {
		t.Fatalf("code = %s", code)
	}
}

func TestTheReportCarriesEachCaptureOnceAndAtMostSixteen(t *testing.T) {
	t.Parallel()
	node := nodePath(t)
	work := uiWork(t, node)
	work.EvaluationProbes = decode[[]contract.EvaluationProbe](t, fixedProbes(node))
	tests := []contract.UITest{}
	for range contract.UITestsMax {
		tests = append(tests, contract.UITest{ScenarioID: "notes-kept", Steps: []contract.UIStep{uiGoto("/"), uiShot("a"), uiShot("b"), uiShot("c")}})
	}
	work.EvaluationUITests = tests
	s := newUIStand(t, nil)
	var mu sync.Mutex
	taken := 0
	// Every capture differs from every other.
	s.capture = func(side, route string) []byte {
		mu.Lock()
		defer mu.Unlock()
		taken++
		return append(slices.Clone(browsertest.PNG), []byte(side+route+strings.Repeat("x", taken))...)
	}
	report := uiReportOf(t, s.perform(work))
	if len(report.Screens) != contract.UIScreensMax {
		t.Fatalf("screens = %d", len(report.Screens))
	}
	carried := map[string]bool{}
	for _, screen := range report.Screens {
		carried[screen.Digest] = true
	}
	captured, omitted := 0, 0
	for _, r := range report.Results {
		for _, steps := range [][]contract.RuntimeWorkResultUIReportResultBaseStep{r.Base.Steps, decode[[]contract.RuntimeWorkResultUIReportResultBaseStep](t, r.Candidate.Steps)} {
			for _, step := range steps {
				if step.Status != contract.RuntimeWorkResultUIReportResultEStepStatusPassed {
					t.Fatalf("a step failed: %s", text(t, step))
				}
				switch {
				case step.Screen == nil:
				case step.Screen.Status == contract.RuntimeWorkResultUIReportResultEStepScreenStatusCaptured && step.Screen.Digest != nil && carried[*step.Screen.Digest]:
					captured++
				case step.Screen.Status == contract.Omitted && step.Screen.Digest == nil:
					omitted++
				default:
					t.Fatalf("a screen = %s", text(t, step.Screen))
				}
			}
		}
	}
	if captured != contract.UIScreensMax || omitted != 2*contract.UITestsMax*3-contract.UIScreensMax {
		t.Fatalf("captured %d, omitted %d", captured, omitted)
	}
}
