package sandbox

import (
	"context"
	"encoding/json"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"testing"

	"github.com/haandol/milo/server/internal/runtime/process"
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
	// Descriptors are what the launcher's open descriptors from 3 on refer to, by number.
	Descriptors map[int]string `json:"descriptors"`
}

func record() {
	// Read before anything here opens a descriptor of its own; reading a link opens none.
	descriptors := map[int]string{}
	for fd := 3; fd < 32; fd++ {
		if target, err := os.Readlink("/proc/self/fd/" + strconv.Itoa(fd)); err == nil {
			descriptors[fd] = target
		}
	}
	dir := filepath.Dir(os.Args[0])
	env := map[string]string{}
	for _, entry := range os.Environ() {
		key, value, _ := strings.Cut(entry, "=")
		env[key] = value
	}
	line, _ := json.Marshal(launch{Args: os.Args[1:], Env: env, Descriptors: descriptors})
	file, err := os.OpenFile(filepath.Join(dir, "launch.jsonl"), os.O_APPEND|os.O_CREATE|os.O_WRONLY, 0o644)
	if err != nil {
		os.Exit(70)
	}
	file.Write(append(line, '\n'))
	file.Close()
	os.Exit(0)
}

// directory is a fresh temporary directory by its canonical path, as the isolation mounts it.
func directory(t *testing.T) string {
	t.Helper()
	root, err := filepath.EvalSymlinks(t.TempDir())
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

func writeFile(t *testing.T, path, content string) {
	t.Helper()
	mkdir(t, filepath.Dir(path))
	if err := os.WriteFile(path, []byte(content), 0o644); err != nil {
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

// recorder installs the launcher stand-in in its own directory under root and returns its path and the
// invocations it recorded so far.
func recorder(t *testing.T, root string) (string, func() []launch) {
	t.Helper()
	dir := filepath.Join(root, "launcher")
	mkdir(t, dir)
	path := filepath.Join(dir, recorderName)
	if err := os.Symlink(self(t), path); err != nil {
		t.Fatal(err)
	}
	return path, func() []launch {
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

type recording struct {
	root     string
	sandbox  *Sandbox
	launches func() []launch
}

// recordingSandbox is a sandbox whose launchers are both the stand-in.
func recordingSandbox(t *testing.T) recording {
	t.Helper()
	root := directory(t)
	tools := filepath.Join(root, "tools")
	mkdir(t, tools)
	launcher, launches := recorder(t, root)
	sandbox := New(Options{
		CodexExecutable:    self(t),
		NodeExecutable:     self(t),
		ADRWriterPath:      tools,
		OntologyWriterPath: tools,
		WorkRoot:           root,
		UnshareExecutable:  launcher,
		BwrapExecutable:    launcher,
	})
	return recording{root: root, sandbox: sandbox, launches: launches}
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

// setting is the value a `-c` option of Codex's configuration sets for key.
func setting(args []string, key string) string {
	for i, value := range args {
		if i > 0 && args[i-1] == "-c" && strings.HasPrefix(value, key+"=") {
			return value
		}
	}
	return ""
}

func binPath(name, version string) string {
	return LanguageToolsRoot + "/installs/" + name + "/" + version + "/bin"
}

func intp(v int) *int { return &v }

// fakeAppServer is an in-process stand-in for the pinned `codex app-server` speaking the handshake the
// readiness probe uses: initialize and thread/start.
type fakeAppServer struct {
	mu      sync.Mutex
	open    bool
	pending string
	out     chan []byte
	done    chan struct{}
	result  process.Result
}

func inProcessAppServer(ctx context.Context, onStdout func([]byte)) *fakeAppServer {
	f := &fakeAppServer{open: true, out: make(chan []byte, 64), done: make(chan struct{})}
	go func() {
		for {
			select {
			case chunk := <-f.out:
				f.mu.Lock()
				open := f.open
				f.mu.Unlock()
				if open {
					onStdout(chunk)
				}
			case <-f.done:
				return
			}
		}
	}()
	go func() {
		select {
		case <-ctx.Done():
			f.finish(nil, true)
		case <-f.done:
		}
	}()
	return f
}

func (f *fakeAppServer) finish(code *int, aborted bool) {
	f.mu.Lock()
	defer f.mu.Unlock()
	if !f.open {
		return
	}
	f.open = false
	f.result = process.Result{Code: code, Terminated: true, Aborted: aborted}
	close(f.done)
}

func (f *fakeAppServer) emit(message map[string]any) {
	line, _ := json.Marshal(message)
	f.out <- append(line, '\n')
}

func (f *fakeAppServer) Pid() int { return 0 }

func (f *fakeAppServer) Write(data string) bool {
	f.mu.Lock()
	if !f.open {
		f.mu.Unlock()
		return false
	}
	f.pending += data
	var messages []map[string]any
	for {
		end := strings.IndexByte(f.pending, '\n')
		if end < 0 {
			break
		}
		line := f.pending[:end]
		f.pending = f.pending[end+1:]
		var message map[string]any
		if strings.TrimSpace(line) != "" && json.Unmarshal([]byte(line), &message) == nil {
			messages = append(messages, message)
		}
	}
	f.mu.Unlock()
	for _, message := range messages {
		switch message["method"] {
		case "initialize":
			f.emit(map[string]any{"id": message["id"], "result": map[string]any{
				"userAgent": "stub", "codexHome": "/codex-state", "platformFamily": "unix", "platformOs": "linux",
			}})
		case "thread/start":
			f.emit(map[string]any{"id": message["id"], "result": map[string]any{"thread": map[string]any{"id": "thread-1"}}})
		case "turn/interrupt":
			f.emit(map[string]any{"id": message["id"], "result": map[string]any{}})
		}
	}
	return true
}

func (f *fakeAppServer) End()  { f.finish(intp(0), false) }
func (f *fakeAppServer) Stop() { f.finish(nil, false) }

func (f *fakeAppServer) Wait() process.Result {
	<-f.done
	f.mu.Lock()
	defer f.mu.Unlock()
	return f.result
}
