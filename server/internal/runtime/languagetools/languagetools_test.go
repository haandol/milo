package languagetools

import (
	"context"
	"errors"
	"os"
	"path/filepath"
	"reflect"
	"regexp"
	"slices"
	"strings"
	"testing"
	"time"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/runtime/hooks"
	"github.com/haandol/milo/server/internal/runtime/process"
	"github.com/haandol/milo/server/internal/runtime/sandbox"
)

func install(t *testing.T, h *hostIsolation, tools []Tool, timeout time.Duration) Installed {
	t.Helper()
	installed, err := Install(context.Background(), h, Installation{Root: h.root, Tools: tools, Timeout: timeout})
	if err != nil {
		t.Fatalf("Install: %v", err)
	}
	return installed
}

func entries(t *testing.T, path string) []string {
	t.Helper()
	list, err := os.ReadDir(path)
	if err != nil {
		t.Fatal(err)
	}
	var names []string
	for _, entry := range list {
		names = append(names, entry.Name())
	}
	return names
}

func TestInstallsExactlyTheDeclaredToolsAndLaterHooksRunWithThem(t *testing.T) {
	scripts := map[string]string{"fakepy > tool-version.txt": "afterCreate", "fakejava >> tool-version.txt": "beforeRun"}
	h := harness(t, scripts)
	installed := install(t, h, []Tool{{"fakepy", "3.13"}, {"fakejava", "21"}}, 10*time.Second)
	path := []string{binPath("fakepy", "3.13"), binPath("fakejava", "21")}
	if installed.Result.Hook != contract.HookResultHookInstallTools || installed.Result.Status != contract.HookResultStatusPassed {
		t.Fatalf("result = %+v", installed.Result)
	}
	// The record names the installed versions by their bin directories.
	lines := strings.Split(strings.TrimRight(installed.Result.Output, "\n"), "\n")
	if !slices.Equal(lines[len(lines)-2:], path) {
		t.Fatalf("output = %q", installed.Result.Output)
	}
	want := &sandbox.Tools{Source: h.toolsRoot(), Path: path}
	if !reflect.DeepEqual(installed.Tools, want) {
		t.Fatalf("tools = %+v", installed.Tools)
	}
	workspace := filepath.Join(h.root, "workspace")
	mkdir(t, workspace)
	for _, script := range []string{"fakepy > tool-version.txt", "fakejava >> tool-version.txt"} {
		result, err := hooks.RunHook(context.Background(), h, hooks.Hook{
			Root: h.root, Workspace: workspace, Hook: contract.HookResultHook(scripts[script]), Script: script,
			Timeout: 10 * time.Second, Tools: installed.Tools,
		})
		if err != nil || result.Status != contract.HookResultStatusPassed {
			t.Fatalf("%s = %+v, %v", scripts[script], result, err)
		}
	}
	if got := h.events(); !slices.Equal(got, []string{"install", "bin-paths", "hook:afterCreate", "hook:beforeRun"}) {
		t.Fatalf("events = %q", got)
	}
	// Both hooks found the declared tools on PATH.
	if got := read(t, filepath.Join(workspace, "tool-version.txt")); got != "fakepy 3.13\nfakejava 21\n" {
		t.Fatalf("tool versions = %q", got)
	}
	for _, kind := range []string{"hook:afterCreate", "hook:beforeRun"} {
		if got := h.find(kind).opts.Tools; !reflect.DeepEqual(got, want) {
			t.Fatalf("%s tools = %+v", kind, got)
		}
	}
	// The tools stay outside the workspace.
	if got := entries(t, filepath.Join(h.toolsRoot(), "installs")); !slices.Equal(got, []string{"fakejava", "fakepy"}) {
		t.Fatalf("installs = %q", got)
	}
	calls := h.miseCalls(t)
	if len(calls) != 2 || calls[0].Command != "install" || calls[1].Command != "bin-paths" ||
		!slices.Equal(calls[0].Requests, []string{"fakepy@3.13", "fakejava@21"}) ||
		!slices.Equal(calls[1].Requests, []string{"fakepy@3.13", "fakejava@21"}) {
		t.Fatalf("mise calls = %+v", calls)
	}
}

func TestInstallsWithTheHooksProxyOutsideTheRepositoryAndWithNoConfigurationThatCouldNameAnotherTool(t *testing.T) {
	h := harness(t, nil)
	install(t, h, []Tool{{"fakepy", "3.13"}}, 10*time.Second)
	installation := h.find("install")
	if !installation.opts.Loopback {
		t.Fatal("the installation has no proxy loopback")
	}
	if !slices.ContainsFunc(installation.opts.Mounts, func(m sandbox.Mount) bool { return m.Target == hooks.ProxySocket && m.Writable }) {
		t.Fatalf("mounts = %+v", installation.opts.Mounts)
	}
	if !slices.Contains(installation.opts.Mounts, sandbox.Mount{Source: h.toolsRoot(), Target: sandbox.LanguageToolsRoot, Writable: true}) {
		t.Fatalf("mounts = %+v", installation.opts.Mounts)
	}
	if !slices.Equal(installation.opts.Env, MiseEnvironment()) {
		t.Fatalf("env = %+v", installation.opts.Env)
	}
	// mise's data is the tools mount; its global and system files are paths that hold nothing, and it neither
	// reads the user's home configuration nor searches above its own empty directory.
	env := map[string]string{}
	for _, variable := range installation.opts.Env {
		if !strings.HasPrefix(variable.Name, "MISE_") {
			t.Fatalf("variable %s", variable.Name)
		}
		env[variable.Name] = variable.Value
	}
	if env["MISE_DATA_DIR"] != sandbox.LanguageToolsRoot || env["MISE_CEILING_PATHS"] != "/workspace" {
		t.Fatalf("env = %v", env)
	}
	if !strings.HasPrefix(env["MISE_GLOBAL_CONFIG_FILE"], "/tmp/task/") || !strings.HasPrefix(env["MISE_SYSTEM_CONFIG_FILE"], "/tmp/task/") {
		t.Fatalf("env = %v", env)
	}
	// It ran in an empty directory made for it, never in a workspace with the repository's tool version files.
	if !strings.HasPrefix(installation.workspace, filepath.Join(h.root, "tools-")) {
		t.Fatalf("installed in %s", installation.workspace)
	}
	calls := h.miseCalls(t)
	if len(calls) != 2 || calls[0].Command != "install" || calls[1].Command != "bin-paths" ||
		!slices.Equal(calls[0].Requests, []string{"fakepy@3.13"}) || !slices.Equal(calls[1].Requests, []string{"fakepy@3.13"}) ||
		len(calls[0].Entries) != 0 || len(calls[1].Entries) != 0 {
		t.Fatalf("mise calls = %+v", calls)
	}
	if got := entries(t, filepath.Join(h.toolsRoot(), "installs")); !slices.Equal(got, []string{"fakepy"}) {
		t.Fatalf("installs = %q", got)
	}
}

func TestReturnsNoToolsWhenTheInstallationFailsWithItsEvidence(t *testing.T) {
	h := harness(t, nil)
	installed := install(t, h, []Tool{{"fakepy", "3-unreachable"}}, 10*time.Second)
	if got := h.events(); !slices.Equal(got, []string{"install"}) {
		t.Fatalf("events = %q", got)
	}
	if installed.Tools != nil || installed.Result.Hook != contract.HookResultHookInstallTools ||
		installed.Result.Status != contract.HookResultStatusFailed ||
		installed.Result.Output != "mise ERROR failed to fetch fakepy@3-unreachable\n" {
		t.Fatalf("installed = %+v", installed)
	}
}

func TestTimesOutAnInstallationThatExceedsTheHookTimeLimit(t *testing.T) {
	h := harness(t, nil)
	started := time.Now()
	installed := install(t, h, []Tool{{"fakepy", "3-slow"}}, 300*time.Millisecond)
	if elapsed := time.Since(started); elapsed >= 10*time.Second {
		t.Fatalf("took %v", elapsed)
	}
	if got := h.events(); !slices.Equal(got, []string{"install"}) {
		t.Fatalf("events = %q", got)
	}
	if installed.Tools != nil || installed.Result.Status != contract.HookResultStatusTimedOut {
		t.Fatalf("installed = %+v", installed)
	}
}

func TestRefusesAToolThatWouldStandInForTheSandboxHelperOfCodexCommands(t *testing.T) {
	h := harness(t, nil)
	installed := install(t, h, []Tool{{"fakepy", "3-helper"}}, 10*time.Second)
	if installed.Tools != nil || installed.Result.Status != contract.HookResultStatusFailed ||
		!strings.Contains(installed.Result.Output, "codex-linux-sandbox") {
		t.Fatalf("installed = %+v", installed)
	}
}

func TestRefusesBinDirectoriesOutsideTheToolsRootThatMiseReports(t *testing.T) {
	code := 0
	for name, stdout := range map[string]string{
		"outside the tools root": "/workspace/.venv/bin\n",
		"a parent step":          sandbox.LanguageToolsRoot + "/installs/../../usr/bin\n",
		"a current step":         sandbox.LanguageToolsRoot + "/./bin\n",
		"a space":                sandbox.LanguageToolsRoot + "/installs/a b/bin\n",
		"a PATH separator":       sandbox.LanguageToolsRoot + "/installs/a:/bin\n",
		"the root itself":        sandbox.LanguageToolsRoot + "/\n",
		"no directory":           "",
		"too many directories":   strings.Repeat(binPath("fakepy", "3.13")+"\n", 51),
	} {
		t.Run(name, func(t *testing.T) {
			h := harness(t, nil)
			h.binPaths = &process.Result{Code: &code, Stdout: stdout, Terminated: true}
			installed := install(t, h, []Tool{{"fakepy", "3.13"}}, 10*time.Second)
			if installed.Tools != nil || installed.Result.Status != contract.HookResultStatusFailed {
				t.Fatalf("installed = %+v", installed)
			}
		})
	}
	h := harness(t, nil)
	h.binPaths = &process.Result{Code: &code, Stdout: strings.Repeat(binPath("fakepy", "3.13")+"\n", 50), Terminated: true}
	if installed := install(t, h, []Tool{{"fakepy", "3.13"}}, 10*time.Second); installed.Result.Status != contract.HookResultStatusPassed {
		t.Fatalf("fifty directories = %+v", installed)
	}
}

// unconfirmed is an isolation whose process end is never confirmed.
type unconfirmed struct{ root string }

func (unconfirmed) Bun(args ...string) []string {
	return sandbox.BunCommand("/usr/local/bin/bun", args...)
}

func (u unconfirmed) Options() sandbox.Options { return sandbox.Options{WorkRoot: u.root} }

func (unconfirmed) Command(context.Context, string, []string, sandbox.CommandOptions) (process.Result, error) {
	return process.Result{TimedOut: true}, nil
}

func TestTreatsAnUnconfirmedInstallationEndAsAnUnknownOutcome(t *testing.T) {
	root := directory(t)
	_, err := Install(context.Background(), unconfirmed{root}, Installation{Root: root, Tools: []Tool{{"python", "3.13"}}, Timeout: time.Second})
	var failure *hooks.Error
	if !errors.As(err, &failure) || failure.Code != contract.RuntimeErrorOutcomeUnknown {
		t.Fatalf("err = %v", err)
	}
	// The empty directory goes with the installation; the tools directory stays for later sessions.
	if got := entries(t, root); !slices.Equal(got, []string{"language-tools"}) {
		t.Fatalf("left behind %q", got)
	}
}

func TestInstallsTheToolsFirstAndRunsTheRemovalHookWithThemOnPath(t *testing.T) {
	script := "fakepy > removed-with.txt"
	h := harness(t, map[string]string{script: "beforeRemove"})
	workspace, err := os.MkdirTemp(h.root, "cached-")
	if err != nil {
		t.Fatal(err)
	}
	result, err := RunRemovalHook(context.Background(), h, Removal{
		Root: h.root, Workspace: workspace, Script: script, Timeout: 10 * time.Second, Tools: []Tool{{"fakepy", "3.13"}},
	})
	if err != nil || result.Hook != contract.BeforeRemove || result.Status != contract.HookResultStatusPassed {
		t.Fatalf("result = %+v, %v", result, err)
	}
	if got := h.events(); !slices.Equal(got, []string{"install", "bin-paths", "hook:beforeRemove"}) {
		t.Fatalf("events = %q", got)
	}
	if got := read(t, filepath.Join(workspace, "removed-with.txt")); got != "fakepy 3.13\n" {
		t.Fatalf("removed with = %q", got)
	}
}

func TestAnswersWithTheFailedInstallationAndDoesNotRunTheRemovalHookWithoutItsTools(t *testing.T) {
	script := "fakepy > removed-with.txt"
	h := harness(t, map[string]string{script: "beforeRemove"})
	workspace, err := os.MkdirTemp(h.root, "cached-")
	if err != nil {
		t.Fatal(err)
	}
	result, err := RunRemovalHook(context.Background(), h, Removal{
		Root: h.root, Workspace: workspace, Script: script, Timeout: 10 * time.Second, Tools: []Tool{{"fakepy", "3-unreachable"}},
	})
	if err != nil || result.Hook != contract.HookResultHookInstallTools || result.Status != contract.HookResultStatusFailed ||
		!strings.Contains(result.Output, "fakepy@3-unreachable") {
		t.Fatalf("result = %+v, %v", result, err)
	}
	if got := h.events(); !slices.Equal(got, []string{"install"}) {
		t.Fatalf("events = %q", got)
	}
}

func TestRunsTheRemovalHookAsBeforeWithoutDeclaredTools(t *testing.T) {
	script := "fakepy > removed-with.txt"
	h := harness(t, map[string]string{script: "beforeRemove"})
	workspace, err := os.MkdirTemp(h.root, "cached-")
	if err != nil {
		t.Fatal(err)
	}
	result, err := RunRemovalHook(context.Background(), h, Removal{
		Root: h.root, Workspace: workspace, Script: script, Timeout: 10 * time.Second,
	})
	if got := h.events(); !slices.Equal(got, []string{"hook:beforeRemove"}) {
		t.Fatalf("events = %q", got)
	}
	// Without the tools the hook's command is not found.
	if err != nil || result.Hook != contract.BeforeRemove || result.Status != contract.HookResultStatusFailed {
		t.Fatalf("result = %+v, %v", result, err)
	}
	if h.calls[0].opts.Tools != nil {
		t.Fatalf("tools = %+v", h.calls[0].opts.Tools)
	}
}

func TestInstallsInAnEmptyDirectoryBehindTheProxyWithMisesOwnEnvironmentAndNoCredentials(t *testing.T) {
	f := recordingSandbox(t, "")
	t.Setenv("AWS_SECRET_ACCESS_KEY", "never-in-an-install")
	t.Setenv("MILO_MODEL_KEY", "never-in-an-install")
	outcome, err := Install(context.Background(), f.sandbox, Installation{
		Root: f.root, Tools: []Tool{{"python", "3.13"}}, Timeout: 10 * time.Second,
	})
	if err != nil {
		t.Fatal(err)
	}
	// The stand-in reports no bin directory, so nothing resolved and no tools are returned.
	if outcome.Tools != nil || outcome.Result.Hook != contract.HookResultHookInstallTools || outcome.Result.Status != contract.HookResultStatusFailed {
		t.Fatalf("outcome = %+v", outcome)
	}
	launches := f.launches()
	installation, resolution := launches[0], launches[1]
	installArgs := bwrapOf(installation.Args)
	if installArgs[0] != "--unshare-net" {
		t.Fatalf("install = %q", installArgs)
	}
	if b := bound(installArgs, hooks.ProxySocket); b == nil || b.flag != "--bind" {
		t.Fatalf("proxy socket = %+v", b)
	}
	toolsRoot := filepath.Join(f.root, "language-tools")
	if b := bound(installArgs, sandbox.LanguageToolsRoot); b == nil || *b != (binding{"--bind", toolsRoot}) {
		t.Fatalf("tools mount = %+v", b)
	}
	// The directory it ran in was made for it and is gone; it was never a workspace.
	cwd := bound(installArgs, sandbox.WorkspaceRoot).source
	if !strings.HasPrefix(cwd, filepath.Join(f.root, "tools-")) {
		t.Fatalf("installed in %s", cwd)
	}
	if _, err := os.Lstat(cwd); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("the empty directory stayed: %v", err)
	}
	want := map[string]string{
		"PATH":       sandbox.FixedCommandPath,
		"LANG":       "C.UTF-8",
		"HOME":       "/tmp/home",
		"TMPDIR":     "/tmp/task",
		"CODEX_HOME": "/codex-state",
	}
	for _, variable := range MiseEnvironment() {
		want[variable.Name] = variable.Value
	}
	if got := setenv(installArgs); !reflect.DeepEqual(got, want) {
		t.Fatalf("environment = %v", got)
	}
	if got := installArgs[lastIndex(installArgs, "--")+1:]; !slices.Equal(got, f.sandbox.Bun("-e", hooks.Runner, hooks.ProxySocket,
		`exec '/usr/local/libexec/milo/mise' 'install' 'python@3.13'`)) {
		t.Fatalf("install command = %q", got)
	}
	// The resolution has no network at all, not even the proxy.
	resolveArgs := bwrapOf(resolution.Args)
	if slices.Contains(resolveArgs, "--unshare-net") || bound(resolveArgs, hooks.ProxySocket) != nil {
		t.Fatalf("resolution = %q", resolveArgs)
	}
	if got := resolveArgs[lastIndex(resolveArgs, "--")+1:]; !slices.Equal(got, []string{"/usr/local/libexec/milo/mise", "bin-paths", "python@3.13"}) {
		t.Fatalf("resolution command = %q", got)
	}
	credential := regexp.MustCompile(`^(AWS_|MILO_|OPENAI_|CODEX_)`)
	for _, launch := range launches[:2] {
		if strings.Contains(strings.Join(launch.Args, "\x00"), "never-in-an-install") {
			t.Fatal("a credential reached the arguments")
		}
		for name := range launch.Env {
			if credential.MatchString(name) {
				t.Fatalf("launcher environment has %s", name)
			}
		}
	}
}

func TestReturnsTheResolvedBinDirectoriesWhenMiseNamesThemUnderTheToolsRoot(t *testing.T) {
	f := recordingSandbox(t, binPath("python", "3.13.1")+"\n")
	outcome, err := Install(context.Background(), f.sandbox, Installation{
		Root: f.root, Tools: []Tool{{"python", "3.13"}}, Timeout: 10 * time.Second,
	})
	if err != nil {
		t.Fatal(err)
	}
	want := &sandbox.Tools{Source: filepath.Join(f.root, "language-tools"), Path: []string{binPath("python", "3.13.1")}}
	if !reflect.DeepEqual(outcome.Tools, want) {
		t.Fatalf("tools = %+v", outcome.Tools)
	}
	if outcome.Result.Status != contract.HookResultStatusPassed || !strings.HasSuffix(outcome.Result.Output, binPath("python", "3.13.1")+"\n") {
		t.Fatalf("result = %+v", outcome.Result)
	}
}

func TestRequestsEachDeclaredToolByNameAndVersion(t *testing.T) {
	if got := Requests([]Tool{{"python", "3.13"}, {"java", "temurin-21"}}); !slices.Equal(got, []string{"python@3.13", "java@temurin-21"}) {
		t.Fatalf("requests = %q", got)
	}
	// The definition's order is kept: it is the order on PATH.
	if got := Declared(contract.Record[string]{{Key: "python", Value: "3.13"}, {Key: "java", Value: "temurin-21"}}); !slices.Equal(got, []Tool{{"python", "3.13"}, {"java", "temurin-21"}}) {
		t.Fatalf("declared = %+v", got)
	}
	if got := Directory(sandbox.Options{ToolsRoot: "/srv/tools", WorkRoot: "/srv/work"}); got != "/srv/tools" {
		t.Fatalf("explicit = %s", got)
	}
	if got := Directory(sandbox.Options{WorkRoot: "/srv/work"}); got != "/srv/work/language-tools" {
		t.Fatalf("under the work root = %s", got)
	}
	if got := Directory(sandbox.Options{}); got != filepath.Join(os.TempDir(), "language-tools") {
		t.Fatalf("default = %s", got)
	}
}
