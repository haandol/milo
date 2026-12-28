package languagetools

import (
	"context"
	"encoding/json"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"testing"

	"github.com/haandol/milo/server/internal/runtime/hooks"
	"github.com/haandol/milo/server/internal/runtime/process"
	"github.com/haandol/milo/server/internal/runtime/sandbox"
)

// recorderName is the name of the launcher stand-in: the test binary started under this name records its
// arguments and environment beside itself instead of entering namespaces, and writes the content of the
// `stdout` file beside it, if any, to its standard output.
const recorderName = "milo-recording-launcher"

func TestMain(m *testing.M) {
	if filepath.Base(os.Args[0]) == recorderName {
		record()
		return
	}
	os.Exit(m.Run())
}

// launch is one recorded launcher invocation.
type launch struct {
	Args []string          `json:"args"`
	Env  map[string]string `json:"env"`
}

func record() {
	dir := filepath.Dir(os.Args[0])
	env := map[string]string{}
	for _, entry := range os.Environ() {
		key, value, _ := strings.Cut(entry, "=")
		env[key] = value
	}
	line, _ := json.Marshal(launch{Args: os.Args[1:], Env: env})
	file, err := os.OpenFile(filepath.Join(dir, "launch.jsonl"), os.O_APPEND|os.O_CREATE|os.O_WRONLY, 0o644)
	if err != nil {
		os.Exit(70)
	}
	file.Write(append(line, '\n'))
	file.Close()
	if stdout, err := os.ReadFile(filepath.Join(dir, "stdout")); err == nil {
		os.Stdout.Write(stdout)
	}
	os.Exit(0)
}

// directory is a fresh temporary directory by its canonical path, as the isolation mounts it. It is short, so
// a proxy socket inside it stays within the Unix socket path limit.
func directory(t *testing.T) string {
	t.Helper()
	path, err := os.MkdirTemp("", "milo-tools-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { os.RemoveAll(path) })
	root, err := filepath.EvalSymlinks(path)
	if err != nil {
		t.Fatal(err)
	}
	return root
}

func mkdir(t *testing.T, path string) {
	t.Helper()
	if err := os.MkdirAll(path, 0o755); err != nil {
		t.Fatal(err)
	}
}

func read(t *testing.T, path string) string {
	t.Helper()
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	return string(data)
}

func self(t *testing.T) string {
	t.Helper()
	path, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	return path
}

type recording struct {
	root     string
	sandbox  *sandbox.Sandbox
	launches func() []launch
}

// recordingSandbox is a sandbox whose launchers are both the stand-in, which writes stdout on every launch.
func recordingSandbox(t *testing.T, stdout string) recording {
	t.Helper()
	root := directory(t)
	tools := filepath.Join(root, "tools")
	mkdir(t, tools)
	dir := filepath.Join(root, "launcher")
	mkdir(t, dir)
	launcher := filepath.Join(dir, recorderName)
	if err := os.Symlink(self(t), launcher); err != nil {
		t.Fatal(err)
	}
	if stdout != "" {
		if err := os.WriteFile(filepath.Join(dir, "stdout"), []byte(stdout), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	s := sandbox.New(sandbox.Options{
		CodexExecutable:    self(t),
		BunExecutable:      self(t),
		ADRWriterPath:      tools,
		OntologyWriterPath: tools,
		WorkRoot:           root,
		UnshareExecutable:  launcher,
		BwrapExecutable:    launcher,
	})
	return recording{root: root, sandbox: s, launches: func() []launch {
		t.Helper()
		data, err := os.ReadFile(filepath.Join(dir, "launch.jsonl"))
		if err != nil {
			t.Fatal(err)
		}
		var launches []launch
		for _, line := range strings.Split(string(data), "\n") {
			if line == "" {
				continue
			}
			var entry launch
			if err := json.Unmarshal([]byte(line), &entry); err != nil {
				t.Fatal(err)
			}
			launches = append(launches, entry)
		}
		return launches
	}}
}

// bwrapOf is bubblewrap's part of an unshare launch.
func bwrapOf(args []string) []string {
	return args[index(args, "--")+2:]
}

func index(values []string, value string) int {
	for i, v := range values {
		if v == value {
			return i
		}
	}
	return -1
}

func lastIndex(values []string, value string) int {
	for i := len(values) - 1; i >= 0; i-- {
		if values[i] == value {
			return i
		}
	}
	return -1
}

// setenv is the environment bubblewrap sets.
func setenv(bwrap []string) map[string]string {
	env := map[string]string{}
	for i, value := range bwrap {
		if value == "--setenv" && i+2 < len(bwrap) {
			env[bwrap[i+1]] = bwrap[i+2]
		}
	}
	return env
}

type binding struct{ flag, source string }

// bound is the mount of target: the first place it appears, before the environment and the command.
func bound(bwrap []string, target string) *binding {
	i := index(bwrap, target)
	if i <= 1 {
		return nil
	}
	return &binding{flag: bwrap[i-2], source: bwrap[i-1]}
}

func binPath(name, version string) string {
	return sandbox.LanguageToolsRoot + "/installs/" + name + "/" + version + "/bin"
}

// bun is the host's Bun, which runs the real in-sandbox hook runner and the stand-in mise.
func bun(t *testing.T) string {
	t.Helper()
	path, err := exec.LookPath("bun")
	if err != nil {
		t.Skip("the host stand-in runs the hook runner and mise with Bun, which this host lacks")
	}
	return path
}

// fakeMise is a stand-in for the pinned mise: `install` makes each requested `name@version` under the data
// directory with an executable `name` (it prints its name and version, or runs Node with its arguments), and
// `bin-paths` prints the bin directory of each one as the isolation sees it. A version naming `unreachable`
// fails as an unreachable registry does; one naming `slow` takes 20 seconds; one naming `helper` also brings a
// `codex-linux-sandbox`. Each invocation is logged with the entries of its working directory.
func fakeMise(t *testing.T, bin, bun string) string {
	t.Helper()
	path := filepath.Join(bin, "mise")
	script := `#!` + bun + `
const fs = require('node:fs')
const path = require('node:path')
const [command, ...requests] = process.argv.slice(2)
const data = process.env.MISE_DATA_DIR
fs.mkdirSync(data, { recursive: true })
fs.appendFileSync(path.join(data, 'calls.jsonl'), JSON.stringify({ command, requests, entries: fs.readdirSync(process.cwd()) }) + '\n')
for (const request of requests) {
  const [name, version] = request.split('@')
  if (command === 'install') {
    if (version.includes('unreachable')) { console.error('mise ERROR failed to fetch ' + request); process.exit(1) }
    if (version.includes('slow')) Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 20000)
    const dir = path.join(data, 'installs', name, version, 'bin')
    fs.mkdirSync(dir, { recursive: true })
    fs.writeFileSync(path.join(dir, name), '#!/bin/sh\nif [ "$#" -gt 0 ]; then exec ` + bun + ` "$@"; fi\necho "' + name + ' ' + version + '"\n', { mode: 0o755 })
    if (version.includes('helper')) fs.writeFileSync(path.join(dir, 'codex-linux-sandbox'), '#!/bin/sh\n', { mode: 0o755 })
    console.error('mise ' + request + ' installed')
  } else if (command === 'bin-paths') {
    if (!fs.existsSync(path.join(data, 'installs', name, version))) process.exit(1)
    console.log(` + strconv.Quote(sandbox.LanguageToolsRoot) + ` + '/installs/' + name + '/' + version + '/bin')
  } else process.exit(2)
}
`
	if err := os.WriteFile(path, []byte(script), 0o755); err != nil {
		t.Fatal(err)
	}
	return path
}

// call is one command the host stand-in ran.
type call struct {
	kind      string
	workspace string
	argv      []string
	opts      sandbox.CommandOptions
}

// hostIsolation runs commands on the host instead of in bubblewrap: the hook runner with the real supervisor
// proxy, everything else as it is. What the isolation maps is mapped here too: the tools mount to its host
// directory, in the mise data directory and in the PATH entries a command runs with.
type hostIsolation struct {
	root    string
	bun     string
	mise    string
	scripts map[string]string
	// binPaths replaces the result of mise's resolution when set.
	binPaths *process.Result
	mu       sync.Mutex
	calls    []call
}

// harness is a host stand-in with the stand-in mise; scripts names the hooks a test runs, by script.
func harness(t *testing.T, scripts map[string]string) *hostIsolation {
	t.Helper()
	root := directory(t)
	bin, err := os.MkdirTemp(root, "bin-")
	if err != nil {
		t.Fatal(err)
	}
	n := bun(t)
	return &hostIsolation{root: root, bun: n, mise: fakeMise(t, bin, n), scripts: scripts}
}

func (h *hostIsolation) toolsRoot() string { return filepath.Join(h.root, "language-tools") }

func (h *hostIsolation) Bun(args ...string) []string { return sandbox.BunCommand(h.bun, args...) }

func (h *hostIsolation) Options() sandbox.Options {
	return sandbox.Options{WorkRoot: h.root, MiseExecutable: h.mise}
}

func (h *hostIsolation) events() []string {
	h.mu.Lock()
	defer h.mu.Unlock()
	var events []string
	for _, c := range h.calls {
		events = append(events, c.kind)
	}
	return events
}

func (h *hostIsolation) find(kind string) call {
	h.mu.Lock()
	defer h.mu.Unlock()
	for _, c := range h.calls {
		if c.kind == kind {
			return c
		}
	}
	return call{}
}

func (h *hostIsolation) Command(ctx context.Context, workspace string, command []string, opts sandbox.CommandOptions) (process.Result, error) {
	toolsMount := ""
	for _, mount := range opts.Mounts {
		if mount.Target == sandbox.LanguageToolsRoot {
			toolsMount = mount.Source
		}
	}
	if toolsMount == "" && opts.Tools != nil {
		toolsMount = opts.Tools.Source
	}
	var path []string
	if opts.Tools != nil {
		for _, entry := range opts.Tools.Path {
			path = append(path, toolsMount+strings.TrimPrefix(entry, sandbox.LanguageToolsRoot))
		}
	}
	env := map[string]string{"PATH": strings.Join(append(path, os.Getenv("PATH")), ":")}
	if opts.Env != nil {
		for _, variable := range opts.Env {
			env[variable.Name] = variable.Value
		}
		env["MISE_DATA_DIR"] = toolsMount
	}
	options := process.Options{Dir: workspace, Timeout: opts.Timeout, Env: env}
	var kind string
	argv := command
	switch {
	case len(command) == 7 && command[4] == hooks.Runner:
		if strings.HasPrefix(command[6], "exec '"+h.mise+"' 'install'") {
			kind = "install"
		} else {
			kind = "hook:" + h.scripts[command[6]]
		}
		socket := ""
		for _, mount := range opts.Mounts {
			if mount.Target == hooks.ProxySocket {
				socket = mount.Source
			}
		}
		argv = []string{command[0], command[1], command[2], command[3], command[4], socket, command[6]}
	case command[0] == h.mise:
		kind = "bin-paths"
	default:
		kind = "command"
	}
	h.mu.Lock()
	h.calls = append(h.calls, call{kind: kind, workspace: workspace, argv: command, opts: opts})
	h.mu.Unlock()
	if kind == "bin-paths" && h.binPaths != nil {
		return *h.binPaths, nil
	}
	return process.Run(ctx, argv[0], argv[1:], options)
}

// miseCall is what the stand-in mise was asked, with the entries of the directory it ran in.
type miseCall struct {
	Command  string   `json:"command"`
	Requests []string `json:"requests"`
	Entries  []string `json:"entries"`
}

func (h *hostIsolation) miseCalls(t *testing.T) []miseCall {
	t.Helper()
	data, _ := os.ReadFile(filepath.Join(h.toolsRoot(), "calls.jsonl"))
	var calls []miseCall
	for _, line := range strings.Split(string(data), "\n") {
		if line == "" {
			continue
		}
		var entry miseCall
		if err := json.Unmarshal([]byte(line), &entry); err != nil {
			t.Fatal(err)
		}
		calls = append(calls, entry)
	}
	return calls
}
