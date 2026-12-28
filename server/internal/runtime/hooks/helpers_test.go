package hooks

import (
	"context"
	"encoding/json"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"testing"

	"github.com/haandol/milo/server/internal/runtime/process"
	"github.com/haandol/milo/server/internal/runtime/sandbox"
)

// recorderName is the name of the launcher stand-in: the test binary started under this name records its
// arguments and environment beside itself instead of entering namespaces.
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
	os.Exit(0)
}

// directory is a fresh temporary directory by its canonical path, as the isolation mounts it. It is short, so
// a proxy socket inside it stays within the Unix socket path limit.
func directory(t *testing.T) string {
	t.Helper()
	path, err := os.MkdirTemp("", "milo-hooks-")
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

func self(t *testing.T) string {
	t.Helper()
	path, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	return path
}

// recordingSandbox is a sandbox whose launchers are both the stand-in, with the invocations it recorded.
func recordingSandbox(t *testing.T) (string, *sandbox.Sandbox, func() []launch) {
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
	s := sandbox.New(sandbox.Options{
		CodexExecutable:    self(t),
		BunExecutable:      self(t),
		ADRWriterPath:      tools,
		OntologyWriterPath: tools,
		WorkRoot:           root,
		UnshareExecutable:  launcher,
		BwrapExecutable:    launcher,
	})
	return root, s, func() []launch {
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
	}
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

// bun is the host's Bun, which runs the real in-sandbox hook runner in the host stand-in.
func bun(t *testing.T) string {
	t.Helper()
	path, err := exec.LookPath("bun")
	if err != nil {
		t.Skip("the host stand-in runs the hook runner with Bun, which this host lacks")
	}
	return path
}

// hostIsolation runs commands on the host instead of in bubblewrap: a hook through the real in-sandbox runner
// and the real supervisor proxy, its socket path mapped from the bind mount.
type hostIsolation struct {
	bun   string
	mu    sync.Mutex
	calls []sandbox.CommandOptions
}

func (h *hostIsolation) Bun(args ...string) []string { return sandbox.BunCommand(h.bun, args...) }

func (h *hostIsolation) Command(ctx context.Context, workspace string, command []string, opts sandbox.CommandOptions) (process.Result, error) {
	h.mu.Lock()
	h.calls = append(h.calls, opts)
	h.mu.Unlock()
	options := process.Options{Dir: workspace, Timeout: opts.Timeout}
	if len(command) == 7 && command[4] == Runner {
		socket := ""
		for _, mount := range opts.Mounts {
			if mount.Target == ProxySocket {
				socket = mount.Source
			}
		}
		return process.Run(ctx, command[0], []string{command[1], command[2], command[3], command[4], socket, command[6]}, options)
	}
	return process.Run(ctx, command[0], command[1:], options)
}
