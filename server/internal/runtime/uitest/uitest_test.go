package uitest

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"io"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"testing"
	"time"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/runtime/process"
	"github.com/haandol/milo/server/internal/runtime/sandbox"
	"github.com/haandol/milo/server/internal/runtime/uitest/browsertest"
)

// quick are short step limits, so a step that waits for its whole time does not slow the tests.
var quick = timing{
	find: 300 * time.Millisecond, waitFor: 300 * time.Millisecond, load: time.Second, start: 5 * time.Second,
	poll: 10 * time.Millisecond, close: 2 * time.Second, now: time.Now,
}

const port = 4100

var member = domain.UIAccountValue{Name: "member", Username: "member@example.test", Password: "s3cret-local-pass"}

// --- stand-ins ---------------------------------------------------------------------------------------------

// stand runs a side's command as a stand-in browser on the command's descriptors, or returns early as a side
// whose application or seed failed.
type stand struct {
	browser *browsertest.Browser
	// early, when it returns a result, ends the command with it before the browser starts.
	early func() *process.Result
	// after is the result once the browser ended; nil is a confirmed exit 0.
	after *process.Result
	log   string

	mu    sync.Mutex
	calls []call
}

type call struct {
	workspace string
	command   []string
	opts      sandbox.CommandOptions
}

func (s *stand) Command(ctx context.Context, workspace string, command []string, opts sandbox.CommandOptions) (process.Result, error) {
	s.mu.Lock()
	s.calls = append(s.calls, call{workspace, command, opts})
	s.mu.Unlock()
	if s.early != nil {
		if result := s.early(); result != nil {
			for _, f := range opts.ExtraFiles {
				f.Close()
			}
			return *result, nil
		}
	}
	s.browser.Serve(opts.ExtraFiles[0], opts.ExtraFiles[1])
	if s.after != nil {
		return *s.after, nil
	}
	return process.Result{Code: pointer(0), Terminated: true, Stdout: s.log}, nil
}

func (s *stand) commands() []call {
	s.mu.Lock()
	defer s.mu.Unlock()
	return slices.Clone(s.calls)
}

// host runs a side's command with bash on this host, in the workspace, with bin first on its PATH.
type host struct{ bin string }

func (h host) Command(ctx context.Context, workspace string, command []string, opts sandbox.CommandOptions) (process.Result, error) {
	return process.Run(ctx, command[0], command[1:], process.Options{
		Dir: workspace, Timeout: opts.Timeout, Input: opts.Input, ExtraFiles: opts.ExtraFiles,
		Env: map[string]string{"PATH": h.bin + ":" + os.Getenv("PATH")},
	})
}

func bashAndNode(t *testing.T) string {
	t.Helper()
	if _, err := exec.LookPath("bash"); err != nil {
		t.Skip("the side's script runs with bash, which this host lacks")
	}
	node, err := exec.LookPath("node")
	if err != nil {
		t.Skip("the stand-in application runs with Node.js, which this host lacks")
	}
	return node
}

func freePort(t *testing.T) int64 {
	t.Helper()
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer listener.Close()
	return int64(listener.Addr().(*net.TCPAddr).Port)
}

// closedPort is a loopback port bound for the test's duration but never listening, so nothing answers on it.
func closedPort(t *testing.T) int64 {
	t.Helper()
	fd, err := syscall.Socket(syscall.AF_INET, syscall.SOCK_STREAM, 0)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { syscall.Close(fd) })
	if err := syscall.Bind(fd, &syscall.SockaddrInet4{Addr: [4]byte{127, 0, 0, 1}}); err != nil {
		t.Fatal(err)
	}
	bound, err := syscall.Getsockname(fd)
	if err != nil {
		t.Fatal(err)
	}
	return int64(bound.(*syscall.SockaddrInet4).Port)
}

func executable(t *testing.T, path, content string) {
	t.Helper()
	if err := os.WriteFile(path, []byte(content), 0o755); err != nil {
		t.Fatal(err)
	}
}

func read(t *testing.T, path string) string {
	t.Helper()
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatalf("read %s: %v", filepath.Base(path), err)
	}
	return string(data)
}

func lines(text string) []string { return strings.Fields(text) }

// server is a Node.js application that answers on port after delay milliseconds.
func server(node string, port int64, delay int) []string {
	return []string{node, "-e", "setTimeout(()=>require('http').createServer((q,r)=>r.end('ok')).listen(" +
		strconv.FormatInt(port, 10) + ",'127.0.0.1')," + strconv.Itoa(delay) + ")"}
}

// --- steps and pages ---------------------------------------------------------------------------------------

func route(r string) contract.UIStep { return contract.UIStep{Action: contract.Goto, Route: &r} }
func byRole(role, name string) *contract.UITarget {
	return &contract.UITarget{By: contract.Role, Role: &role, Name: &name}
}
func byName(name string) *contract.UITarget {
	return &contract.UITarget{By: contract.Name, Name: &name}
}
func byTestID(id string) *contract.UITarget {
	return &contract.UITarget{By: contract.TestID, TestID: &id}
}
func click(target *contract.UITarget) contract.UIStep {
	return contract.UIStep{Action: contract.Click, Target: target}
}
func fill(target *contract.UITarget, text string) contract.UIStep {
	return contract.UIStep{Action: contract.Fill, Target: target, Value: &contract.UIValue{From: contract.FromText, Text: &text}}
}
func visible(target *contract.UITarget) contract.UIStep {
	return contract.UIStep{Action: contract.Expect, Assert: &contract.UIAssert{Kind: contract.UIAssertKindVisible, Target: target}}
}
func hidden(target *contract.UITarget) contract.UIStep {
	return contract.UIStep{Action: contract.Expect, Assert: &contract.UIAssert{Kind: contract.UIAssertKindHidden, Target: target}}
}
func shows(text string) contract.UIStep {
	return contract.UIStep{Action: contract.Expect, Assert: &contract.UIAssert{Kind: contract.UIAssertKindText, Text: &text}}
}
func at(r string) contract.UIStep {
	return contract.UIStep{Action: contract.Expect, Assert: &contract.UIAssert{Kind: contract.Path, Route: &r}}
}
func press(key contract.UIStepKey) contract.UIStep {
	return contract.UIStep{Action: contract.Press, Key: &key}
}
func waitFor(target *contract.UITarget, state contract.UIStepState) contract.UIStep {
	return contract.UIStep{Action: contract.WaitFor, Target: target, State: &state}
}
func screenshot(label string) contract.UIStep {
	return contract.UIStep{Action: contract.Screenshot, Label: &label}
}
func uiTest(scenario string, steps ...contract.UIStep) contract.UITest {
	return contract.UITest{ScenarioID: scenario, Steps: steps}
}

// shop is an application with an order list and a sign-in that only member's values pass.
func shop(route string, state *browsertest.State) browsertest.Page {
	path, _, _ := strings.Cut(route, "?")
	switch path {
	case "/":
		return browsertest.Page{Texts: []string{"Orders"}, Elements: []browsertest.Element{
			{Role: "button", Name: "New order", TestID: "new-order", Click: func(map[string]string, *browsertest.State) string { return "/orders/new" }},
			{Role: "button", Name: "Delete"},
			{Role: "button", Name: "Delete"},
			{Role: "button", Name: "Archive", TestID: "archive", Hidden: true},
			{Role: "link", Name: "Elsewhere", Click: func(map[string]string, *browsertest.State) string { return "/elsewhere?from=home" }},
		}}
	case "/orders/new":
		return browsertest.Page{Texts: []string{"New order", "Saved draft"}, Elements: []browsertest.Element{
			{Role: "textbox", Name: "Item"},
		}}
	case "/login":
		return browsertest.Page{Elements: []browsertest.Element{
			{Role: "textbox", Name: "Email"},
			{Role: "textbox", Name: "Password"},
			{Role: "button", Name: "Sign in", Click: func(typed map[string]string, state *browsertest.State) string {
				if typed["Email"] != member.Username || typed["Password"] != member.Password {
					return "/login?failed=1"
				}
				state.Cookies["user"] = typed["Email"]
				return "/dashboard"
			}},
		}}
	case "/dashboard":
		user := state.Cookies["user"]
		if user == "" {
			signIn := shop("/login", state)
			signIn.Route = "/login"
			return signIn
		}
		// The application shows the signed-in user's name, also in its address.
		return browsertest.Page{Route: "/dashboard?user=" + user, Texts: []string{"Welcome, " + user}}
	}
	return browsertest.Page{Texts: []string{"Not found"}}
}

func newStand(app browsertest.App) *stand {
	return &stand{browser: &browsertest.Browser{App: app, Port: port, Product: "HeadlessChrome/stand-in"}}
}

func launch() Launch {
	return Launch{Command: []string{"node", "app.mjs"}, Port: port, Accounts: []domain.UIAccountValue{member}}
}

func login(success *contract.UIAssert) *contract.FactorySettingsUITestLogin {
	return &contract.FactorySettingsUITestLogin{
		Route: "/login", Username: *byName("Email"), Password: *byName("Password"),
		Submit: *byRole("button", "Sign in"), Success: success,
	}
}

func run(t *testing.T, iso Commander, l Launch, tests []contract.UITest, limit time.Duration) Side {
	t.Helper()
	side, err := runSide(context.Background(), iso, t.TempDir(), l, nil, tests, limit, quick)
	if err != nil {
		t.Fatalf("the side failed: %v", err)
	}
	return side
}

type expected struct {
	phase, status, failure string
	shot                   bool
	// anyShot leaves out whether the step kept a capture.
	anyShot bool
}

func checkSteps(t *testing.T, name string, got []StepRun, want []expected) {
	t.Helper()
	if len(got) != len(want) {
		t.Fatalf("%s: %d steps, want %d: %+v", name, len(got), len(want), got)
	}
	for i, w := range want {
		g := got[i]
		failure := ""
		if g.Failure != nil {
			failure = *g.Failure
		}
		if g.Phase != w.phase || g.Status != w.status || failure != w.failure || (!w.anyShot && (g.Screen != nil) != w.shot) {
			t.Fatalf("%s: step %d = %s/%s/%s screen %v, want %+v", name, i+1, g.Phase, g.Status, failure, g.Screen, w)
		}
	}
}

func passed(phase string, n int) []expected {
	steps := make([]expected, n)
	for i := range steps {
		steps[i] = expected{phase: phase, status: StatusPassed}
	}
	return steps
}

func skipped(phase string, n int) []expected {
	steps := make([]expected, n)
	for i := range steps {
		steps[i] = expected{phase: phase, status: StatusSkipped}
	}
	return steps
}

func count(methods []string, method string) int {
	n := 0
	for _, m := range methods {
		if m == method {
			n++
		}
	}
	return n
}

// --- the script ------------------------------------------------------------------------------------------

func TestScriptStartsTheBrowserItselfUnlessTheLaunchNamesOne(t *testing.T) {
	t.Parallel()
	// Debian's launcher reads /etc/chromium.d, which the isolation does not show, so a side starts the browser.
	starts := func(script, browser string) bool {
		for _, line := range strings.Split(script, "\n") {
			if strings.HasPrefix(line, browser+" ") && strings.Contains(line, "--remote-debugging-pipe") {
				return true
			}
		}
		return false
	}
	launch := Launch{Command: []string{"node", "app.mjs"}, Port: 4100}
	if script := Script(launch); !starts(script, "'"+BrowserExecutable+"'") || starts(script, "chromium") {
		t.Fatalf("the default browser:\n%s", script)
	}
	launch.Browser = "/opt/other browser"
	if script := Script(launch); !starts(script, "'/opt/other browser'") {
		t.Fatalf("the named browser:\n%s", script)
	}
}

func TestScriptGivesTheAccountsOnlyToTheSeedAfterTheAppIsReady(t *testing.T) {
	t.Parallel()
	node := bashAndNode(t)
	bin, workspace := t.TempDir(), t.TempDir()
	// The stand-in browser lists its descriptors and echoes what the runner writes on 3 to 4.
	executable(t, filepath.Join(bin, "chromium"), "#!/bin/bash\nls /proc/$$/fd > chromium.fd\nhead -c 5 <&3 >&4\n")
	appPort := freePort(t)
	admin := domain.UIAccountValue{Name: "admin", Username: "admin@example.test", Password: "admin-local-pass"}
	l := Launch{
		Browser: "chromium",
		// The application records its environment and descriptors, and answers on its port only after a second.
		Command: append([]string{"bash", "-c", `env > app.env; ls /proc/$$/fd > app.fd; exec "$0" "$@"`}, server(node, appPort, 1000)...),
		Port:    appPort, ReadySeconds: 10,
		// The seed records what it received, its descriptors, and whether the application already answered.
		Seed: []string{"bash", "-c", `printf '%s' "$MILO_UI_ACCOUNTS" > seed.json; ls /proc/$$/fd > seed.fd; ` +
			`if (exec 9<>/dev/tcp/127.0.0.1/` + strconv.FormatInt(appPort, 10) + `) 2>/dev/null; then echo open > seed.port; else echo closed > seed.port; fi`},
		Accounts: []domain.UIAccountValue{member, admin},
	}
	script := Script(l)
	for _, account := range l.Accounts {
		if strings.Contains(script, account.Username) || strings.Contains(script, account.Password) {
			t.Fatal("the script's arguments hold an account value")
		}
	}

	cmdR, cmdW, err := os.Pipe()
	if err != nil {
		t.Fatal(err)
	}
	respR, respW, err := os.Pipe()
	if err != nil {
		t.Fatal(err)
	}
	defer cmdW.Close()
	defer respR.Close()
	if _, err := cmdW.Write([]byte("hello")); err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	result, err := host{bin: bin}.Command(ctx, workspace, []string{"bash", "-c", script}, sandbox.CommandOptions{
		Timeout: 30 * time.Second, Input: domain.AccountsJSON(l.Accounts), ExtraFiles: []*os.File{cmdR, respW},
	})
	if err != nil || !result.Terminated || result.Code == nil || *result.Code != 0 {
		t.Fatalf("the script ended %+v, %v", result, err)
	}
	echoed, err := io.ReadAll(respR)
	if err != nil || string(echoed) != "hello" {
		t.Fatalf("the browser's descriptors carried %q, %v", echoed, err)
	}

	if env := read(t, filepath.Join(workspace, "app.env")); strings.Contains(env, "MILO_UI_ACCOUNTS") ||
		strings.Contains(env, member.Password) || strings.Contains(env, admin.Password) {
		t.Fatal("the application's environment holds the accounts")
	}
	for _, name := range []string{"app.fd", "seed.fd"} {
		if fds := lines(read(t, filepath.Join(workspace, name))); slices.Contains(fds, "3") || slices.Contains(fds, "4") {
			t.Fatalf("%s lists the browser's descriptors: %v", name, fds)
		}
	}
	if fds := lines(read(t, filepath.Join(workspace, "chromium.fd"))); !slices.Contains(fds, "3") || !slices.Contains(fds, "4") {
		t.Fatalf("the browser lacks its descriptors: %v", fds)
	}
	var seeded []map[string]string
	if err := json.Unmarshal([]byte(read(t, filepath.Join(workspace, "seed.json"))), &seeded); err != nil {
		t.Fatalf("the seed's accounts are not JSON: %v", err)
	}
	if len(seeded) != 2 || seeded[0]["name"] != "admin" || seeded[1]["name"] != "member" ||
		seeded[1]["username"] != member.Username || seeded[1]["password"] != member.Password {
		t.Fatalf("the seed received %v", seeded)
	}
	if got := strings.TrimSpace(read(t, filepath.Join(workspace, "seed.port"))); got != "open" {
		t.Fatalf("the seed ran before the application answered: %s", got)
	}
}

func TestUnreadyAppAndFailedOrSlowSeedEndTheSideWithTheirReason(t *testing.T) {
	t.Parallel()
	node := bashAndNode(t)
	// A value with a quote and a backslash, which the seed's JSON input escapes.
	quoted := domain.UIAccountValue{Name: "member", Username: `m"e\m@example.test`, Password: `pa"ss\w0rd`}
	cases := []struct {
		name     string
		launch   func(t *testing.T) Launch
		reason   string
		accounts []domain.UIAccountValue
	}{
		{"an application that never answers", func(t *testing.T) Launch {
			return Launch{Command: []string{"sleep", "30"}, Port: closedPort(t), ReadySeconds: 2}
		}, ReasonNotReady, nil},
		{"an application that exits", func(t *testing.T) Launch {
			return Launch{Command: []string{"true"}, Port: closedPort(t), ReadySeconds: 20}
		}, ReasonNotReady, nil},
		{"an application that never answers and ignores the request to end", func(t *testing.T) Launch {
			return Launch{Command: []string{"bash", "-c", `trap "" TERM; while :; do sleep 1; done`}, Port: closedPort(t), ReadySeconds: 2}
		}, ReasonNotReady, nil},
		{"a seed that fails", func(t *testing.T) Launch {
			port := freePort(t)
			return Launch{Command: server(node, port, 0), Port: port, ReadySeconds: 10,
				Seed: []string{"bash", "-c", `echo "seeding with $MILO_UI_ACCOUNTS"; exit 3`}}
		}, ReasonSeedFailed, nil},
		{"a seed that fails after it echoes a value its input escapes", func(t *testing.T) Launch {
			port := freePort(t)
			return Launch{Command: server(node, port, 0), Port: port, ReadySeconds: 10,
				Seed: []string{"bash", "-c", `echo "seeding with $MILO_UI_ACCOUNTS"; exit 3`}}
		}, ReasonSeedFailed, []domain.UIAccountValue{quoted}},
		{"a seed past its time", func(t *testing.T) Launch {
			port := freePort(t)
			return Launch{Command: server(node, port, 0), Port: port, ReadySeconds: 10, Seed: []string{"sleep", "30"}, SeedSeconds: 1}
		}, ReasonSeedTimedOut, nil},
		{"a browser that ends before it answers", func(t *testing.T) Launch {
			port := freePort(t)
			return Launch{Command: server(node, port, 0), Port: port, ReadySeconds: 10}
		}, ReasonBrowserFailed, nil},
		// The process the seed leaves outlives the side's start window: the browser still starts once the seed ended.
		{"a browser after a seed that leaves a process running", func(t *testing.T) Launch {
			port := freePort(t)
			return Launch{Command: server(node, port, 0), Port: port, ReadySeconds: 10, SeedSeconds: 1,
				Seed: []string{"bash", "-c", `sleep 20 & echo seeded`}}
		}, ReasonBrowserFailed, nil},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			t.Parallel()
			bin := t.TempDir()
			executable(t, filepath.Join(bin, "chromium"), "#!/bin/bash\ntouch browser.started\n")
			l := c.launch(t)
			l.Accounts, l.Browser = c.accounts, "chromium"
			if l.Accounts == nil {
				l.Accounts = []domain.UIAccountValue{member}
			}
			workspace := t.TempDir()
			tests := []contract.UITest{uiTest("s1", route("/")), uiTest("s2", route("/"))}
			side, err := runSide(context.Background(), host{bin: bin}, workspace, l, nil, tests, time.Minute, quick)
			if err != nil {
				t.Fatalf("the side failed: %v", err)
			}
			if side.Ran || side.Reason != c.reason {
				t.Fatalf("the side ran %v for %q, want %q", side.Ran, side.Reason, c.reason)
			}
			for i, test := range side.Tests {
				if test.Status != StatusNotRun || test.Reason != TestSideNotRun || len(test.Steps) != 0 {
					t.Fatalf("test %d = %+v", i+1, test)
				}
			}
			_, err = os.Stat(filepath.Join(workspace, "browser.started"))
			if started := err == nil; started != (c.reason == ReasonBrowserFailed) {
				t.Fatalf("the browser started: %v", started)
			}
			if c.reason == ReasonSeedFailed {
				for _, account := range l.Accounts {
					for _, v := range append(domain.AccountValueForms(account.Username), domain.AccountValueForms(account.Password)...) {
						if strings.Contains(side.Log, v) {
							t.Fatalf("the seed's log keeps %q: %q", v, side.Log)
						}
					}
				}
				if !strings.Contains(side.Log, "[account:member.password]") {
					t.Fatalf("the seed's log names no account value: %q", side.Log)
				}
			}
		})
	}
}

// --- driving the browser --------------------------------------------------------------------------------

func TestRunsTheStepsInOrderAndStopsAtTheFirstFailureWithItsCapture(t *testing.T) {
	t.Parallel()
	s := newStand(shop)
	tests := []contract.UITest{
		uiTest("orders",
			route("/"), visible(byRole("button", "New order")), hidden(byTestID("archive")), shows("Orders"),
			click(byTestID("new-order")), at("/orders/new"), waitFor(byName("Item"), contract.UIStepStateVisible),
			fill(byName("Item"), "Tea"), press(contract.Enter), shows("Saved draft"), screenshot("draft")),
		uiTest("missing", route("/"), click(byRole("button", "Refund")), screenshot("never")),
	}
	l := launch()
	side := run(t, s, l, tests, time.Minute)
	if !side.Ran || side.Reason != "" || side.Browser != "HeadlessChrome/stand-in" {
		t.Fatalf("side = ran %v, reason %q, browser %q", side.Ran, side.Reason, side.Browser)
	}
	first := side.Tests[0]
	if first.Status != StatusPassed {
		t.Fatalf("the first test = %+v", first)
	}
	checkSteps(t, "orders", first.Steps, append(passed(PhaseTest, 10), expected{phase: PhaseTest, status: StatusPassed, shot: true}))
	draft := first.Steps[10].Screen
	if draft.Status != ShotCaptured || draft.Digest == nil || value(draft.Path) != "/orders/new" ||
		!browsertest.Shown(side.Shots[*draft.Digest], "/orders/new") {
		t.Fatalf("the draft capture = %+v", draft)
	}

	second := side.Tests[1]
	if second.Status != StatusFailed || second.Reason != "" {
		t.Fatalf("the second test = %+v", second)
	}
	checkSteps(t, "missing", second.Steps, []expected{
		{phase: PhaseTest, status: StatusPassed},
		{phase: PhaseTest, status: StatusFailed, failure: FailureNotFound, shot: true},
		{phase: PhaseTest, status: StatusSkipped},
	})
	if shot := second.Steps[1].Screen; shot.Status != ShotCaptured || !browsertest.Shown(side.Shots[*shot.Digest], "/") {
		t.Fatalf("the failure capture = %+v", shot)
	}

	methods := s.browser.Methods()
	if slices.Contains(methods, "Runtime.evaluate") {
		t.Fatal("a step evaluated script in the page")
	}
	if count(methods, "Target.createBrowserContext") != 2 || count(methods, "Target.disposeBrowserContext") != 2 || methods[len(methods)-1] != "Browser.close" {
		t.Fatalf("the browser contexts were not one per test: %v", methods)
	}
	calls := s.commands()
	if len(calls) != 1 {
		t.Fatalf("%d commands", len(calls))
	}
	opts := calls[0].opts
	if !slices.Equal(calls[0].command, []string{"bash", "-c", Script(l)}) || !opts.Loopback || !opts.DependencyCache ||
		len(opts.ExtraFiles) != 2 || opts.Input != domain.AccountsJSON(l.Accounts) || opts.Timeout <= 0 || len(opts.Mounts) != 0 {
		t.Fatalf("the side's command = %v with %+v", calls[0].command, opts)
	}
}

func TestATargetOfNoElementIsNotFoundAndOfManyIsAmbiguous(t *testing.T) {
	t.Parallel()
	side := run(t, newStand(shop), launch(), []contract.UITest{
		uiTest("many", route("/"), click(byRole("button", "Delete"))),
		uiTest("hidden", route("/"), click(byTestID("archive"))),
		uiTest("waiting", route("/"), waitFor(byRole("button", "Delete"), contract.UIStepStateVisible)),
		uiTest("shown", route("/"), hidden(byRole("button", "New order"))),
	}, time.Minute)
	for i, want := range []string{FailureAmbiguous, FailureNotFound, FailureAmbiguous, FailureMismatch} {
		checkSteps(t, "test "+strconv.Itoa(i+1), side.Tests[i].Steps, []expected{
			{phase: PhaseTest, status: StatusPassed}, {phase: PhaseTest, status: StatusFailed, failure: want, shot: true},
		})
	}
}

func TestAPathMismatchShowsThePathTheApplicationShowed(t *testing.T) {
	t.Parallel()
	side := run(t, newStand(shop), launch(), []contract.UITest{
		uiTest("path", route("/"), click(byRole("link", "Elsewhere")), at("/orders")),
		uiTest("query", route("/"), click(byRole("link", "Elsewhere")), at("/elsewhere?from=home"), at("/elsewhere")),
	}, time.Minute)
	step := side.Tests[0].Steps[2]
	if step.Status != StatusFailed || value(step.Failure) != FailureMismatch || value(step.Observed) != "/elsewhere?from=home" {
		t.Fatalf("the path step = %+v (observed %q)", step, value(step.Observed))
	}
	if side.Tests[1].Status != StatusPassed {
		t.Fatalf("a path with and without its query = %+v", side.Tests[1])
	}
}

func TestATestPastTheSideTimeIsNotRunForTimeExhausted(t *testing.T) {
	t.Parallel()
	s := newStand(shop)
	// The page never answers what it shows, so the first test's text step outlasts the side's time.
	s.browser.Hang = map[string]bool{"Accessibility.getFullAXTree": true}
	side := run(t, s, launch(), []contract.UITest{
		uiTest("slow", route("/"), shows("Orders"), screenshot("never")),
		uiTest("later", route("/")),
	}, 200*time.Millisecond)
	slow := side.Tests[0]
	if slow.Status != StatusNotRun || slow.Reason != TestTimeExhausted {
		t.Fatalf("the slow test = %+v", slow)
	}
	checkSteps(t, "slow", slow.Steps, []expected{
		{phase: PhaseTest, status: StatusPassed},
		{phase: PhaseTest, status: StatusFailed, failure: FailureTimeout, anyShot: true},
		{phase: PhaseTest, status: StatusSkipped},
	})
	if later := side.Tests[1]; later.Status != StatusNotRun || later.Reason != TestTimeExhausted || len(later.Steps) != 0 {
		t.Fatalf("the later test = %+v", later)
	}
	if !side.Ran || side.Reason != "" {
		t.Fatalf("the side = ran %v for %q", side.Ran, side.Reason)
	}
}

func TestASignedInTestRunsTheDeclaredLoginBeforeItsSteps(t *testing.T) {
	t.Parallel()
	account := "member"
	steps := []contract.UIStep{at("/dashboard"), shows("Welcome")}
	for _, success := range []*contract.UIAssert{nil, {Kind: contract.Path, Route: pointer("/dashboard")}} {
		l := launch()
		l.Login = login(success)
		test := uiTest("dashboard", steps...)
		test.Account = &account
		side := run(t, newStand(shop), l, []contract.UITest{test, uiTest("anonymous", route("/dashboard"), at("/login"))}, time.Minute)
		if side.Tests[0].Status != StatusPassed {
			t.Fatalf("success %v: the signed-in test = %+v", success, side.Tests[0])
		}
		checkSteps(t, "signed in", side.Tests[0].Steps, append(passed(PhaseLogin, contract.UILoginStepsMax), passed(PhaseTest, 2)...))
		// Each test starts with no cookies: the next one is not signed in.
		if side.Tests[1].Status != StatusPassed {
			t.Fatalf("the next test kept the sign-in: %+v", side.Tests[1])
		}
	}
}

func TestAFailedLoginFailsTheTestAsLoginFailedAndSkipsItsSteps(t *testing.T) {
	t.Parallel()
	account := "member"
	l := launch()
	l.Login = login(nil)
	l.Login.Submit = *byRole("button", "Log in")
	test := uiTest("dashboard", at("/dashboard"), shows("Welcome"))
	test.Account = &account
	side := run(t, newStand(shop), l, []contract.UITest{test}, time.Minute)
	failed := side.Tests[0]
	if failed.Status != StatusFailed || failed.Reason != TestLoginFailed {
		t.Fatalf("the test = %+v", failed)
	}
	checkSteps(t, "login", failed.Steps, append(append(passed(PhaseLogin, 3),
		expected{phase: PhaseLogin, status: StatusFailed, failure: FailureNotFound, shot: true},
		expected{phase: PhaseLogin, status: StatusSkipped}), skipped(PhaseTest, 2)...))

	// A test whose account the side cannot sign in with fails the same way, with no step run.
	l.Login = nil
	side = run(t, newStand(shop), l, []contract.UITest{test}, time.Minute)
	if got := side.Tests[0]; got.Status != StatusFailed || got.Reason != TestLoginFailed {
		t.Fatalf("the test without a login = %+v", got)
	}
	checkSteps(t, "no login", side.Tests[0].Steps, skipped(PhaseTest, 2))
}

func TestNoAccountValueLeavesTheSide(t *testing.T) {
	t.Parallel()
	account := "member"
	s := newStand(shop)
	// The seed echoes both values, and the application shows the username in its text and its address.
	s.log = "created " + member.Username + " with password " + member.Password + "\n"
	l := launch()
	l.Login = login(nil)
	test := uiTest("dashboard", shows("Goodbye"))
	test.Account = &account
	placeholder := contract.UIValue{From: contract.Account, Account: &account, Field: pointer(contract.Password)}
	typed := uiTest("typed", route("/login"), contract.UIStep{Action: contract.Fill, Target: byName("Password"), Value: &placeholder}, screenshot("form"))
	side := run(t, s, l, []contract.UITest{test, typed}, time.Minute)

	if step := side.Tests[0].Steps[contract.UILoginStepsMax]; value(step.Failure) != FailureMismatch || !strings.Contains(value(step.Observed), "Welcome, [account:member.username]") ||
		!strings.Contains(value(step.Screen.Path), "[account:member.username]") {
		t.Fatalf("the failed step = %+v (observed %q)", step, value(step.Observed))
	}
	if side.Tests[1].Status != StatusPassed {
		t.Fatalf("the test that types a placeholder = %+v", side.Tests[1])
	}
	shots := side.Shots
	side.Shots = nil
	encoded, err := json.Marshal(side)
	if err != nil {
		t.Fatal(err)
	}
	for _, v := range []string{member.Username, member.Password} {
		if bytes.Contains(encoded, []byte(v)) {
			t.Fatalf("the side's result holds an account value: %s", encoded)
		}
	}
	if !bytes.Contains(encoded, []byte("[account:member.password]")) || !bytes.Contains(encoded, []byte("[account:member.username]")) {
		t.Fatalf("the side's result names no account value: %s", encoded)
	}
	if len(shots) == 0 {
		t.Fatal("no capture was kept")
	}
}

func TestTheSideIgnoresJunkTheBrowserSends(t *testing.T) {
	t.Parallel()
	s := newStand(shop)
	s.browser.Noise = true
	side := run(t, s, launch(), []contract.UITest{
		uiTest("orders", route("/"), click(byRole("button", "New order")), at("/orders/new"), shows("Saved draft")),
	}, time.Minute)
	if !side.Ran || side.Tests[0].Status != StatusPassed {
		t.Fatalf("the side = %+v", side)
	}
}

func TestACaptureOverItsLimitOrNotAPNGLeavesTheStepPassed(t *testing.T) {
	t.Parallel()
	for _, c := range []struct {
		name    string
		capture []byte
		status  string
	}{
		{"over the limit", append(slices.Clone(browsertest.PNG), make([]byte, contract.PreviewMaxBytes)...), ShotOmitted},
		{"not a PNG", []byte("GIF89a"), ShotFailed},
		{"at the limit", append(slices.Clone(browsertest.PNG), make([]byte, contract.PreviewMaxBytes-len(browsertest.PNG))...), ShotCaptured},
	} {
		s := newStand(shop)
		s.browser.Capture = func(string) []byte { return c.capture }
		side := run(t, s, launch(), []contract.UITest{uiTest("shot", route("/"), screenshot("home"))}, time.Minute)
		step := side.Tests[0].Steps[1]
		if step.Status != StatusPassed || step.Screen == nil || step.Screen.Status != c.status {
			t.Fatalf("%s: the step = %+v, screen %+v", c.name, step, step.Screen)
		}
		if (c.status == ShotCaptured) != (len(side.Shots) == 1) {
			t.Fatalf("%s: %d captures kept", c.name, len(side.Shots))
		}
	}
}

func TestABrowserThatEndsMidwayLeavesTheRestNotRun(t *testing.T) {
	t.Parallel()
	s := newStand(shop)
	s.browser.Crash = map[string]bool{"Input.dispatchMouseEvent": true}
	side := run(t, s, launch(), []contract.UITest{
		uiTest("crash", route("/"), click(byRole("button", "New order")), shows("Saved draft")),
		uiTest("after", route("/")),
	}, time.Minute)
	if !side.Ran || side.Reason != ReasonBrowserFailed {
		t.Fatalf("the side = ran %v for %q", side.Ran, side.Reason)
	}
	checkSteps(t, "crash", side.Tests[0].Steps, []expected{
		{phase: PhaseTest, status: StatusPassed},
		{phase: PhaseTest, status: StatusFailed, failure: FailureUnavailable, anyShot: true},
		{phase: PhaseTest, status: StatusSkipped},
	})
	if after := side.Tests[1]; after.Status != StatusNotRun || after.Reason != TestSideNotRun {
		t.Fatalf("the test after = %+v", after)
	}
}

func TestASideCommandThatCannotRunIsClassifiedAndAnUnconfirmedEndIsAnError(t *testing.T) {
	t.Parallel()
	tests := []contract.UITest{uiTest("s1", route("/"))}
	for _, c := range []struct {
		name   string
		result process.Result
		reason string
	}{
		{"timed out", process.Result{TimedOut: true, Terminated: true}, ReasonTimedOut},
		{"exited", process.Result{Code: pointer(1), Terminated: true}, ReasonBrowserFailed},
	} {
		s := newStand(shop)
		s.early = func() *process.Result { return &c.result }
		side := run(t, s, launch(), tests, time.Minute)
		if side.Ran || side.Reason != c.reason || side.Tests[0].Reason != TestSideNotRun {
			t.Fatalf("%s: the side = %+v", c.name, side)
		}
	}

	// A command whose end is not confirmed, before or after the browser answered.
	before := newStand(shop)
	before.early = func() *process.Result { return &process.Result{} }
	after := newStand(shop)
	after.after = &process.Result{Code: pointer(0)}
	for name, s := range map[string]*stand{"before": before, "after": after} {
		_, err := runSide(context.Background(), s, t.TempDir(), launch(), nil, tests, time.Minute, quick)
		var failed *process.Error
		if !errors.As(err, &failed) || failed.Code != contract.RuntimeErrorOutcomeUnknown {
			t.Fatalf("%s: an unconfirmed end gave %v", name, err)
		}
	}

	// No time left: the side does not start its command.
	s := newStand(shop)
	ctx, cancel := context.WithDeadline(context.Background(), time.Now().Add(-time.Second))
	defer cancel()
	side, err := runSide(ctx, s, t.TempDir(), launch(), nil, tests, time.Minute, quick)
	if err != nil || side.Ran || side.Reason != ReasonTimeExhausted || len(s.commands()) != 0 {
		t.Fatalf("a side with no time = %+v, %v, %d commands", side, err, len(s.commands()))
	}
}
