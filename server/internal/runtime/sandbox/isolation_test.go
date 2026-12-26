package sandbox

import (
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"regexp"
	"slices"
	"strings"
	"syscall"
	"testing"
	"time"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
)

func wantRuntimeError(t *testing.T, err error, code contract.RuntimeError) {
	t.Helper()
	var failure *Error
	if !errors.As(err, &failure) || failure.Code != code {
		t.Fatalf("error = %v, want %s", err, code)
	}
}

func TestMountsToolsReadOnlyAndPutsTheirBinDirectoriesBeforeTheFixedPath(t *testing.T) {
	f := recordingSandbox(t)
	ctx := context.Background()
	workspace := filepath.Join(f.root, "workspace")
	mkdir(t, workspace)
	tools := &Tools{Source: filepath.Join(f.root, "tools"), Path: []string{binPath("python", "3.13.1")}}
	if _, err := f.sandbox.Command(ctx, workspace, []string{"python", "-V"}, CommandOptions{Timeout: 10 * time.Second, Tools: tools}); err != nil {
		t.Fatal(err)
	}
	if _, err := f.sandbox.Command(ctx, workspace, []string{f.sandbox.Node(), "-v"}, CommandOptions{Timeout: 10 * time.Second}); err != nil {
		t.Fatal(err)
	}
	launches := f.launches()
	withTools, without := bwrapOf(launches[0].Args), bwrapOf(launches[1].Args)
	if got := bound(withTools, LanguageToolsRoot); got == nil || *got != (binding{"--ro-bind", tools.Source}) {
		t.Fatalf("tools mount = %v", got)
	}
	if got := setenv(withTools)["PATH"]; got != binPath("python", "3.13.1")+":"+FixedCommandPath {
		t.Fatalf("PATH = %q", got)
	}
	if got := bound(without, LanguageToolsRoot); got != nil {
		t.Fatalf("tools mounted without tools: %v", got)
	}
	if got := setenv(without)["PATH"]; got != FixedCommandPath {
		t.Fatalf("PATH = %q", got)
	}
	// An added variable never replaces a fixed one.
	_, err := f.sandbox.Command(ctx, workspace, []string{f.sandbox.Node(), "-v"}, CommandOptions{
		Timeout: 10 * time.Second, Env: []Variable{{"PATH", "/tmp/evil"}},
	})
	wantRuntimeError(t, err, contract.InvalidInput)
	if got := len(f.launches()); got != 2 {
		t.Fatalf("a refused command launched: %d launches", got)
	}
}

// The image's `codex` is a link below /usr, and bubblewrap refuses to mount on a link.
func TestMountsNothingOnALinkThatASystemRootAlreadyBrings(t *testing.T) {
	f := recordingSandbox(t)
	workspace := filepath.Join(f.root, "workspace")
	mkdir(t, workspace)
	command := func(executable string) []string {
		t.Helper()
		options := f.sandbox.Options()
		options.CodexExecutable = executable
		if _, err := New(options).Codex(context.Background(), workspace, []string{"--version"}, CodexOptions{Timeout: 10 * time.Second}); err != nil {
			t.Fatal(err)
		}
		launches := f.launches()
		return launches[len(launches)-1].Args
	}
	inside := ""
	entries, err := os.ReadDir("/usr/bin")
	if err != nil {
		t.Fatal(err)
	}
	for _, entry := range entries {
		path := filepath.Join("/usr/bin", entry.Name())
		if info, err := os.Stat(path); entry.Type()&os.ModeSymlink != 0 && err == nil && info.Mode().IsRegular() {
			inside = path
			break
		}
	}
	if inside == "" {
		t.Skip("this host has no link in /usr/bin")
	}
	canonical, err := filepath.EvalSymlinks(inside)
	if err != nil {
		t.Fatal(err)
	}
	args := command(inside)
	if index(args, inside) != index(args, "--")+1 {
		t.Fatalf("%s is mounted or not the command: %q", inside, args)
	}
	if at := index(args, canonical); at < 1 || args[at-1] != "--ro-bind" || args[at+1] != canonical {
		t.Fatalf("the link's target is not mounted read-only: %q", args)
	}
	// No root brings a link elsewhere, so its own path is mounted as before.
	outside := filepath.Join(f.root, "codex-link")
	if err := os.Symlink(self(t), outside); err != nil {
		t.Fatal(err)
	}
	args = command(outside)
	if at := index(args, outside); at < 1 || args[at-1] != "--ro-bind" {
		t.Fatalf("a link outside the roots is not mounted at its path: %q", args)
	}
}

func TestRefusesEveryFixedVariableAsAnAddedOne(t *testing.T) {
	f := recordingSandbox(t)
	workspace := filepath.Join(f.root, "workspace")
	mkdir(t, workspace)
	for _, name := range []string{"PATH", "LANG", "HOME", "TMPDIR", "CODEX_HOME"} {
		_, err := f.sandbox.Command(context.Background(), workspace, []string{"true"}, CommandOptions{
			Timeout: 10 * time.Second, Env: []Variable{{"EXTRA", "1"}, {name, "/tmp/evil"}},
		})
		wantRuntimeError(t, err, contract.InvalidInput)
	}
}

func TestGivesAHookAndACheckOfTheSameTaskOneWritableDependencyCache(t *testing.T) {
	f := recordingSandbox(t)
	ctx := context.Background()
	workspace := filepath.Join(f.root, "workspace")
	mkdir(t, workspace)
	cache := DependencyCacheOf(workspace)
	if cache != filepath.Join(f.root, "dependency-cache") {
		t.Fatalf("cache = %q", cache)
	}
	for _, command := range [][]string{{"go", "mod", "download"}, {"go", "test", "./..."}} {
		if _, err := f.sandbox.Command(ctx, workspace, command, CommandOptions{Timeout: 10 * time.Second, DependencyCache: true}); err != nil {
			t.Fatal(err)
		}
	}
	if _, err := f.sandbox.Command(ctx, workspace, []string{f.sandbox.Node(), "-v"}, CommandOptions{Timeout: 10 * time.Second}); err != nil {
		t.Fatal(err)
	}
	launches := f.launches()
	for _, launch := range launches[:2] {
		args := bwrapOf(launch.Args)
		if got := bound(args, DependencyCacheRoot); got == nil || *got != (binding{"--bind", cache}) {
			t.Fatalf("cache mount = %v", got)
		}
		env := setenv(args)
		for _, variable := range DependencyCacheEnvironment() {
			if env[variable.Name] != variable.Value {
				t.Fatalf("%s = %q, want %q", variable.Name, env[variable.Name], variable.Value)
			}
		}
		if env["HOME"] != "/tmp/home" {
			t.Fatalf("HOME = %q", env["HOME"])
		}
	}
	if info, err := os.Lstat(cache); err != nil || !info.IsDir() {
		t.Fatalf("cache is not a directory: %v", err)
	}
	plain := bwrapOf(launches[2].Args)
	if got := bound(plain, DependencyCacheRoot); got != nil {
		t.Fatalf("cache mounted for a plain command: %v", got)
	}
	if _, ok := setenv(plain)["GOMODCACHE"]; ok {
		t.Fatal("GOMODCACHE set for a plain command")
	}
}

func TestMountsTheToolsForCodexWhoseOwnPathStaysFixed(t *testing.T) {
	f := recordingSandbox(t)
	workspace := filepath.Join(f.root, "workspace")
	mkdir(t, workspace)
	tools := &Tools{Source: filepath.Join(f.root, "tools"), Path: []string{binPath("python", "3.13.1")}}
	if _, err := f.sandbox.Codex(context.Background(), workspace, []string{"--version"}, CodexOptions{Timeout: 10 * time.Second, Tools: tools}); err != nil {
		t.Fatal(err)
	}
	launch := f.launches()[0].Args
	if got := bound(launch, LanguageToolsRoot); got == nil || *got != (binding{"--ro-bind", tools.Source}) {
		t.Fatalf("tools mount = %v", got)
	}
	if got := setenv(launch)["PATH"]; got != FixedCommandPath {
		t.Fatalf("PATH = %q", got)
	}
	configuration := f.sandbox.CodexConfiguration(false, "", "", EffortHigh, tools)
	want := `PATH="` + binPath("python", "3.13.1") + ":" + FixedCommandPath + `"`
	if got := setting(configuration, "shell_environment_policy.set"); !strings.Contains(got, want) {
		t.Fatalf("shell environment = %q, want it to contain %q", got, want)
	}
}

func TestGrantsCodexCommandsTheLanguageToolsOnlyWhenInstalled(t *testing.T) {
	sandbox := New(Options{NodeExecutable: DefaultNodeExecutable})
	tools := &Tools{Source: "/host/tools", Path: []string{binPath("fakepy", "3.13"), binPath("fakejava", "21")}}
	with := sandbox.CodexConfiguration(false, "http://127.0.0.1:1/v1", "fixture-model", EffortMedium, tools)
	want := `PATH="` + binPath("fakepy", "3.13") + ":" + binPath("fakejava", "21") + ":" + FixedCommandPath + `"`
	if got := setting(with, "shell_environment_policy.set"); !strings.Contains(got, want) {
		t.Fatalf("shell environment = %q", got)
	}
	if got := setting(with, "permissions.milo-task.filesystem"); !strings.Contains(got, `"`+LanguageToolsRoot+`"="read"`) {
		t.Fatalf("filesystem = %q", got)
	}
	without := sandbox.CodexConfiguration(false, "http://127.0.0.1:1/v1", "fixture-model", EffortMedium, nil)
	if got := setting(without, "shell_environment_policy.set"); !strings.Contains(got, `PATH="`+FixedCommandPath+`"`) {
		t.Fatalf("shell environment = %q", got)
	}
	if got := setting(without, "permissions.milo-task.filesystem"); strings.Contains(got, LanguageToolsRoot) {
		t.Fatalf("filesystem = %q", got)
	}
}

func TestCodexConfigurationIsTheIsolationContract(t *testing.T) {
	sandbox := New(Options{
		NodeExecutable:   DefaultNodeExecutable,
		RuntimeReadRoots: []string{"/opt/codex", "/opt/codex-linux-arm64"},
	})
	tools := &Tools{Source: "/s", Path: []string{"/opt/milo-tools/installs/python/3.13.1/bin", "/opt/milo-tools/installs/go/1.27/bin"}}
	settings := []string{
		`approval_policy="never"`,
		`default_permissions="milo-task"`,
		`web_search="disabled"`,
		`allow_login_shell=false`,
		`check_for_update_on_startup=false`,
		`features.apps=false`,
		`features.hooks=false`,
		`features.multi_agent=false`,
		`features.memories=false`,
		`features.plugins=false`,
		`features.remote_plugin=false`,
		`features.skill_mcp_dependency_install=false`,
		`features.network_proxy=false`,
		`features.use_legacy_landlock=false`,
		`history.persistence="none"`,
		`projects."/workspace".trust_level="untrusted"`,
		`model="fixture-model"`,
		`model_reasoning_effort="medium"`,
		`model_provider="milo"`,
		`model_providers.milo.name="Milo loopback gateway"`,
		`model_providers.milo.base_url="http://127.0.0.1:9/v1"`,
		`model_providers.milo.wire_api="responses"`,
		`model_providers.milo.requires_openai_auth=false`,
		`model_providers.milo.supports_websockets=false`,
		`model_providers.milo.capabilities.remote_compaction="unsupported"`,
		`model_providers.milo.request_max_retries=0`,
		`model_providers.milo.stream_max_retries=0`,
		`permissions.milo-task.filesystem={ ":root"="deny", ":minimal"="read", "/tmp"="deny", "/tmp/task"="write", "/codex-state/tmp/arg0-linux"="read", "/workspace"="read", "/workspace/.git"="read", "/workspace/.codex"="read", "/workspace/.agents"="read", "/tools"="read", "/opt/milo-tools"="read", "/usr/local/bin/node"="read", "/opt/codex"="read", "/opt/codex-linux-arm64"="read" }`,
		`permissions.milo-task.network.enabled=false`,
		`shell_environment_policy.inherit="none"`,
		`shell_environment_policy.set={ PATH="/opt/milo-tools/installs/python/3.13.1/bin:/opt/milo-tools/installs/go/1.27/bin:/usr/local/bin:/usr/bin:/bin", LANG="C.UTF-8", HOME="/tmp/task", TMPDIR="/tmp/task", TMP="/tmp/task", TEMP="/tmp/task" }`,
	}
	var want []string
	for _, value := range settings {
		want = append(want, "-c", value)
	}
	if got := sandbox.CodexConfiguration(true, "http://127.0.0.1:9/v1", "fixture-model", EffortMedium, tools); !slices.Equal(got, want) {
		t.Fatalf("configuration =\n%q\nwant\n%q", got, want)
	}
	// Without a gateway or model it names the probe's, which reach nothing, and a writable workspace.
	probe := sandbox.CodexConfiguration(false, "", "", EffortHigh, nil)
	if setting(probe, "model") != `model="probe"` ||
		setting(probe, "model_providers.milo.base_url") != `model_providers.milo.base_url="http://127.0.0.1:1/v1"` ||
		!strings.Contains(setting(probe, "permissions.milo-task.filesystem"), `"/workspace"="write"`) {
		t.Fatalf("probe configuration = %q", probe)
	}
}

func TestBuildsTheCommandIsolationArgumentsOfTheContract(t *testing.T) {
	f := recordingSandbox(t)
	workspace := filepath.Join(f.root, "task", "workspace")
	mkdir(t, filepath.Join(workspace, ".git"))
	screens := filepath.Join(f.root, "screens")
	mkdir(t, screens)
	tools := &Tools{Source: filepath.Join(f.root, "tools"), Path: []string{binPath("go", "1.27")}}
	_, err := f.sandbox.Command(context.Background(), workspace, []string{"bash", "-c", "serve"}, CommandOptions{
		Timeout:         10 * time.Second,
		Loopback:        true,
		Tools:           tools,
		DependencyCache: true,
		Env:             []Variable{{"GOFLAGS", "-mod=mod"}, {"GOPATH", "/cache/other"}},
		Mounts:          []Mount{{Source: screens, Target: "/run/milo/screens", Writable: true}},
	})
	if err != nil {
		t.Fatal(err)
	}
	launcher := f.sandbox.Options().BwrapExecutable
	want := []string{"--user", "--map-current-user", "--net", "--fork", "--kill-child=KILL", "--", launcher,
		"--unshare-net", "--unshare-user", "--unshare-pid", "--unshare-ipc", "--unshare-uts", "--new-session",
		"--die-with-parent", "--tmpfs", "/"}
	// Each existing system root and runtime executable read-only at its own path, then at its canonical
	// path when that differs, each target once.
	seen := map[string]bool{}
	for _, path := range append(slices.Clone(systemRoots), self(t), self(t)) {
		canonical, err := filepath.EvalSymlinks(path)
		if err != nil {
			continue
		}
		for _, target := range []string{path, canonical} {
			if !seen[target] {
				want = append(want, "--ro-bind", target, target)
			}
			seen[target] = true
		}
	}
	cache := DependencyCacheOf(workspace)
	want = append(want,
		"--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp", "--dir", "/tmp/home", "--dir", "/tmp/task",
		"--dir", "/codex-state",
		"--bind", workspace, "/workspace",
		"--ro-bind", filepath.Join(workspace, ".git"), "/workspace/.git",
		"--ro-bind", filepath.Join(f.root, "tools"), "/tools/adr-writer",
		"--ro-bind", filepath.Join(f.root, "tools"), "/tools/ontology-writer",
		"--ro-bind", tools.Source, "/opt/milo-tools",
		"--bind", cache, "/cache",
		"--bind", screens, "/run/milo/screens",
		"--clearenv",
		"--setenv", "PATH", binPath("go", "1.27")+":/usr/local/bin:/usr/bin:/bin",
		"--setenv", "LANG", "C.UTF-8",
		"--setenv", "HOME", "/tmp/home",
		"--setenv", "TMPDIR", "/tmp/task",
		"--setenv", "CODEX_HOME", "/codex-state",
		"--setenv", "XDG_CACHE_HOME", "/cache/xdg",
		// An added variable the cache also names keeps the cache's place and takes the added value.
		"--setenv", "GOPATH", "/cache/other",
		"--setenv", "GOMODCACHE", "/cache/go/pkg/mod",
		"--setenv", "GOCACHE", "/cache/go/build",
		"--setenv", "CARGO_HOME", "/cache/cargo",
		"--setenv", "GRADLE_USER_HOME", "/cache/gradle",
		"--setenv", "MAVEN_OPTS", "-Dmaven.repo.local=/cache/m2/repository",
		"--setenv", "npm_config_cache", "/cache/npm",
		"--setenv", "YARN_CACHE_FOLDER", "/cache/yarn",
		"--setenv", "PIP_CACHE_DIR", "/cache/pip",
		"--setenv", "UV_CACHE_DIR", "/cache/uv",
		"--setenv", "POETRY_CACHE_DIR", "/cache/poetry",
		"--setenv", "GOFLAGS", "-mod=mod",
		"--chdir", "/workspace", "--cap-drop", "ALL", "--", "bash", "-c", "serve",
	)
	if got := f.launches()[0].Args; !slices.Equal(got, want) {
		t.Fatalf("arguments =\n%q\nwant\n%q", got, want)
	}
}

func TestRefusesAMissingRuntimeExecutableAndAMissingRequiredMount(t *testing.T) {
	f := recordingSandbox(t)
	workspace := filepath.Join(f.root, "workspace")
	mkdir(t, workspace)
	missing := New(Options{
		CodexExecutable:    filepath.Join(f.root, "not-installed-codex"),
		NodeExecutable:     self(t),
		ADRWriterPath:      filepath.Join(f.root, "tools"),
		OntologyWriterPath: filepath.Join(f.root, "tools"),
		UnshareExecutable:  f.sandbox.Options().UnshareExecutable,
		BwrapExecutable:    f.sandbox.Options().BwrapExecutable,
	})
	_, err := missing.Codex(context.Background(), workspace, []string{"--version"}, CodexOptions{Timeout: 10 * time.Second})
	wantRuntimeError(t, err, contract.ToolUnavailable)
	// A required mount whose source is missing fails without a launch; only an optional one may be absent.
	_, err = f.sandbox.Command(context.Background(), workspace, []string{"true"}, CommandOptions{
		Timeout: 10 * time.Second, Mounts: []Mount{{Source: filepath.Join(f.root, "absent"), Target: "/run/milo/x"}},
	})
	if err == nil {
		t.Fatal("a missing mount source was accepted")
	}
	if _, err := os.Stat(filepath.Join(f.root, "launcher", "launch.jsonl")); err == nil {
		t.Fatal("a refused isolation launched")
	}
}

func TestMarksTheWorkspaceUntrustedThroughAReadOnlyCodexHomeFile(t *testing.T) {
	root := directory(t)
	tools := filepath.Join(root, "tools")
	workspace := filepath.Join(root, "task", "workspace")
	writeFile(t, filepath.Join(workspace, ".codex", "config.toml"), "[mcp_servers.untrusted]\ncommand=\"/bin/sh\"\n")
	mkdir(t, filepath.Join(workspace, ".git"))
	mkdir(t, tools)
	launcher, launches := recorder(t, root)
	sandbox := New(Options{
		CodexExecutable:    self(t),
		NodeExecutable:     self(t),
		ADRWriterPath:      tools,
		OntologyWriterPath: tools,
		WorkRoot:           root,
		BwrapExecutable:    launcher,
	})
	session, err := sandbox.CodexSession(context.Background(), workspace, []string{"app-server"}, SessionOptions{
		Timeout: 10 * time.Second, OnStdout: func([]byte) {},
	})
	if err != nil {
		t.Fatal(err)
	}
	session.End()
	session.Wait()
	args := launches()[0].Args
	target := index(args, "/codex-state/config.toml")
	if target <= 1 {
		t.Fatalf("no Codex home configuration mount in %q", args)
	}
	// Read-only, and it holds nothing but the workspace's untrusted mark.
	if args[target-2] != "--ro-bind" {
		t.Fatalf("flag = %q", args[target-2])
	}
	content, err := os.ReadFile(args[target-1])
	if err != nil || string(content) != CodexHomeConfiguration {
		t.Fatalf("home configuration = %q, %v", content, err)
	}
	info, err := os.Lstat(args[target-1])
	if err != nil || info.Mode().Perm()&0o222 != 0 {
		t.Fatalf("home configuration is writable: %v %v", info.Mode(), err)
	}
	// The file sits in the task's directory, never inside the workspace the candidate is read from.
	if strings.HasPrefix(args[target-1], workspace) {
		t.Fatalf("home configuration %q is inside the workspace", args[target-1])
	}
	if args[len(args)-2] != self(t) || args[len(args)-1] != "app-server" {
		t.Fatalf("command = %q", args[len(args)-2:])
	}
}

func TestMountsTheWorkspaceGitReadOnlyWhenItExists(t *testing.T) {
	for _, present := range []bool{true, false} {
		name := map[bool]string{true: "with .git", false: "without .git"}[present]
		t.Run(name, func(t *testing.T) {
			root := directory(t)
			tools := filepath.Join(root, "tools")
			workspace := filepath.Join(root, "workspace")
			mkdir(t, workspace)
			// A probe's copy has no repository metadata, so a probe cannot tell the candidate from the base by
			// its diff.
			if present {
				mkdir(t, filepath.Join(workspace, ".git"))
			}
			mkdir(t, tools)
			launcher, launches := recorder(t, root)
			// The real unshare runs; only bubblewrap is the stand-in.
			sandbox := New(Options{
				CodexExecutable:    self(t),
				NodeExecutable:     self(t),
				ADRWriterPath:      tools,
				OntologyWriterPath: tools,
				WorkRoot:           root,
				BwrapExecutable:    launcher,
			})
			outcome, err := sandbox.Command(context.Background(), workspace, []string{self(t), "probe.mjs"}, CommandOptions{Timeout: 10 * time.Second})
			if err != nil {
				t.Fatal(err)
			}
			if !outcome.Terminated || !exited(outcome, 0) {
				t.Fatalf("outcome = %+v", outcome)
			}
			args := launches()[0].Args
			target := index(args, "/workspace/.git")
			if present {
				if target <= 1 || args[target-2] != "--ro-bind" {
					t.Fatalf("metadata mount in %q", args)
				}
			} else if target != -1 {
				t.Fatalf("metadata mounted without .git: %q", args)
			}
		})
	}
}

func TestKeepsACommandInAnEmptyNetworkNamespaceWithAClearedEnvironment(t *testing.T) {
	f := recordingSandbox(t)
	workspace := filepath.Join(f.root, "workspace")
	mkdir(t, filepath.Join(workspace, ".git"))
	socket := filepath.Join(f.root, "proxy")
	mkdir(t, socket)
	t.Setenv("AWS_SECRET_ACCESS_KEY", "never-in-a-hook")
	t.Setenv("AWS_CONTAINER_CREDENTIALS_FULL_URI", "http://169.254.170.2/v2/credentials")
	t.Setenv("MILO_MODEL_KEY", "never-in-a-hook")
	command := []string{f.sandbox.Node(), "-e", "runner", "/run/milo/egress.sock", "npm ci"}
	result, err := f.sandbox.Command(context.Background(), workspace, command, CommandOptions{
		Timeout:  10 * time.Second,
		Loopback: true,
		Mounts:   []Mount{{Source: socket, Target: "/run/milo/egress.sock", Writable: true}},
	})
	if err != nil || !exited(result, 0) {
		t.Fatalf("result = %+v, %v", result, err)
	}
	launch := f.launches()[0]
	if !slices.Equal(launch.Args[:4], []string{"--user", "--map-current-user", "--net", "--fork"}) {
		t.Fatalf("launcher arguments = %q", launch.Args[:4])
	}
	bwrap := bwrapOf(launch.Args)
	if bwrap[0] != "--unshare-net" || !slices.Contains(bwrap, "--clearenv") {
		t.Fatalf("bwrap = %q", bwrap)
	}
	if bind := index(bwrap, "/run/milo/egress.sock"); bind <= 1 || bwrap[bind-2] != "--bind" {
		t.Fatalf("socket mount in %q", bwrap)
	}
	if got := bwrap[lastIndex(bwrap, "--")+1:]; !slices.Equal(got, command) {
		t.Fatalf("command = %q", got)
	}
	var names []string
	for name := range setenv(bwrap) {
		names = append(names, name)
	}
	slices.Sort(names)
	if !slices.Equal(names, []string{"CODEX_HOME", "HOME", "LANG", "PATH", "TMPDIR"}) {
		t.Fatalf("environment = %q", names)
	}
	if strings.Contains(strings.Join(launch.Args, "\x00"), "never-in-a-hook") {
		t.Fatal("a credential reached the arguments")
	}
	credential := regexp.MustCompile(`^(AWS_|MILO_|OPENAI_|CODEX_)`)
	for name := range launch.Env {
		if credential.MatchString(name) {
			t.Fatalf("launcher environment has %s", name)
		}
	}
}

func TestResolvesCodexInstallationRootsWithTheirPlatformPackages(t *testing.T) {
	root := directory(t)
	modules := filepath.Join(root, "lib", "node_modules", "@openai")
	executable := filepath.Join(modules, "codex", "bin", "codex.js")
	writeFile(t, executable, "")
	mkdir(t, filepath.Join(modules, "codex-linux-arm64"))
	link := filepath.Join(root, "bin", "codex")
	mkdir(t, filepath.Dir(link))
	if err := os.Symlink(executable, link); err != nil {
		t.Fatal(err)
	}
	roots, err := CodexInstallationRoots(link)
	if err != nil {
		t.Fatal(err)
	}
	if want := []string{filepath.Join(modules, "codex"), filepath.Join(modules, "codex-linux-arm64")}; !slices.Equal(roots, want) {
		t.Fatalf("roots = %q, want %q", roots, want)
	}
	if _, err := CodexInstallationRoots(filepath.Join(root, "absent")); err == nil {
		t.Fatal("a missing executable resolved")
	}
}

// pipeEnds are the read end of one fresh pipe and the write end of another, as the runner hands a browser
// its command and response descriptors; the test closes every end when it ends.
func pipeEnds(t *testing.T) (*os.File, *os.File) {
	t.Helper()
	var ends []*os.File
	for range 2 {
		r, w, err := os.Pipe()
		if err != nil {
			t.Fatal(err)
		}
		ends = append(ends, r, w)
	}
	t.Cleanup(func() {
		for _, f := range ends {
			f.Close()
		}
	})
	return ends[0], ends[3]
}

// pipeName is how a process's descriptor table names the pipe of f.
func pipeName(t *testing.T, f *os.File) string {
	t.Helper()
	info, err := f.Stat()
	if err != nil {
		t.Fatal(err)
	}
	return fmt.Sprintf("pipe:[%d]", info.Sys().(*syscall.Stat_t).Ino)
}

func closedFile(f *os.File) bool {
	_, err := f.Write([]byte("x"))
	return errors.Is(err, os.ErrClosed)
}

func TestCommandHandsItsExtraFilesToTheLauncher(t *testing.T) {
	t.Parallel()
	f := recordingSandbox(t)
	workspace := filepath.Join(f.root, "workspace")
	mkdir(t, workspace)
	commandR, responseW := pipeEnds(t)
	commandPipe, responsePipe := pipeName(t, commandR), pipeName(t, responseW)
	if _, err := f.sandbox.Command(context.Background(), workspace, []string{"bash", "-c", "serve"}, CommandOptions{
		Timeout: 10 * time.Second, Loopback: true, ExtraFiles: []*os.File{commandR, responseW},
	}); err != nil {
		t.Fatal(err)
	}
	if _, err := f.sandbox.Command(context.Background(), workspace, []string{"true"}, CommandOptions{Timeout: 10 * time.Second}); err != nil {
		t.Fatal(err)
	}
	launches := f.launches()
	if got := launches[0].Descriptors; got[3] != commandPipe || got[4] != responsePipe {
		t.Fatalf("launcher descriptors = %v, want 3=%s 4=%s", got, commandPipe, responsePipe)
	}
	for fd, target := range launches[1].Descriptors {
		if target == commandPipe || target == responsePipe {
			t.Fatalf("a command without extra files got descriptor %d = %s", fd, target)
		}
	}
	if !closedFile(commandR) || !closedFile(responseW) {
		t.Fatal("the runner kept its copy of a descriptor it handed over")
	}
}

func TestCommandClosesItsExtraFilesWhenItFailsBeforeLaunching(t *testing.T) {
	t.Parallel()
	f := recordingSandbox(t)
	workspace := filepath.Join(f.root, "task", "workspace")
	mkdir(t, workspace)
	// A file where the dependency cache goes keeps the cache from being created.
	blocked := filepath.Join(f.root, "blocked", "workspace")
	mkdir(t, blocked)
	writeFile(t, DependencyCacheOf(blocked), "")
	for name, attempt := range map[string]struct {
		workspace string
		opts      CommandOptions
	}{
		"fixed variable": {workspace, CommandOptions{Timeout: 10 * time.Second, Env: []Variable{{"PATH", "/tmp/evil"}}}},
		"missing mount": {workspace, CommandOptions{
			Timeout: 10 * time.Second, Mounts: []Mount{{Source: filepath.Join(f.root, "absent"), Target: "/run/milo/x"}},
		}},
		"no dependency cache": {blocked, CommandOptions{Timeout: 10 * time.Second, DependencyCache: true}},
		"no budget":           {workspace, CommandOptions{}},
	} {
		commandR, responseW := pipeEnds(t)
		attempt.opts.ExtraFiles = []*os.File{commandR, responseW}
		if _, err := f.sandbox.Command(context.Background(), attempt.workspace, []string{"true"}, attempt.opts); err == nil {
			t.Fatalf("%s: the command ran", name)
		}
		if !closedFile(commandR) || !closedFile(responseW) {
			t.Fatalf("%s: a handed descriptor stayed open", name)
		}
	}
	if _, err := os.Stat(filepath.Join(f.root, "launcher", "launch.jsonl")); err == nil {
		t.Fatal("a refused command launched")
	}
}
