package worker

import (
	"bufio"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"net"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"syscall"
	"testing"
	"time"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/runtime/hooks"
	"github.com/haandol/milo/server/internal/runtime/task"
)

// standInName is the name of the isolation launcher stand-in: the test binary started under this name records
// its arguments beside itself and answers as the command it was asked to run inside the isolation would,
// instead of entering namespaces. It stands in for both bubblewrap and unshare.
const standInName = "milo-stand-in-launcher"

// holdMarker is a check command argument that makes the stand-in record its process and wait until it is
// stopped.
const holdMarker = "milo-stand-in-hold"

// hookOutput is what the stand-in writes for a workspace hook.
const hookOutput = "before_remove ran"

func TestMain(m *testing.M) {
	if filepath.Base(os.Args[0]) == standInName {
		os.Exit(standIn())
	}
	os.Exit(m.Run())
}

func standIn() int {
	dir := filepath.Dir(os.Args[0])
	args := os.Args[1:]
	line, _ := json.Marshal(args)
	file, err := os.OpenFile(filepath.Join(dir, "launch.jsonl"), os.O_APPEND|os.O_CREATE|os.O_WRONLY, 0o644)
	if err != nil {
		return 70
	}
	file.Write(append(line, '\n'))
	file.Close()
	switch {
	case slices.Contains(args, "app-server"):
		return appServer()
	case slices.Contains(args, "--version"):
		os.Stdout.WriteString(contract.CodexVersion + "\n")
	case slices.Contains(args, holdMarker):
		os.WriteFile(filepath.Join(dir, "held"), []byte(strconv.Itoa(os.Getpid())), 0o644)
		time.Sleep(time.Hour)
	case slices.Contains(args, hooks.ProxySocket):
		os.Stdout.WriteString(hookOutput)
	default:
		// The readiness probe's isolation checks, Codex's own sandbox and the library check.
		os.Stdout.WriteString("milo-sandbox-ok")
	}
	return 0
}

// appServer answers the handshake the readiness probe opens a thread with, until its input ends.
func appServer() int {
	scanner := bufio.NewScanner(os.Stdin)
	scanner.Buffer(make([]byte, 1<<20), 1<<24)
	for scanner.Scan() {
		var message map[string]any
		if json.Unmarshal(scanner.Bytes(), &message) != nil {
			continue
		}
		var result map[string]any
		switch message["method"] {
		case "initialize":
			result = map[string]any{"userAgent": "stand-in", "codexHome": "/codex-state", "platformFamily": "unix", "platformOs": "linux"}
		case "thread/start":
			result = map[string]any{"thread": map[string]any{"id": "thread-1"}}
		default:
			continue
		}
		reply, _ := json.Marshal(map[string]any{"id": message["id"], "result": result})
		os.Stdout.Write(append(reply, '\n'))
	}
	return 0
}

// fixture is a sandbox configuration whose launchers are the stand-in, with the pinned tools installed.
type fixture struct {
	root     string
	launcher string
	sandbox  task.LaunchSandbox
}

// directory is a fresh temporary directory by its canonical path, as the isolation mounts it. Its path stays
// short: a hook's egress proxy socket lives below it, within a Unix socket path's limit.
func directory(t *testing.T) string {
	t.Helper()
	dir, err := os.MkdirTemp("", "milo-worker-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { os.RemoveAll(dir) })
	root, err := filepath.EvalSymlinks(dir)
	if err != nil {
		t.Fatal(err)
	}
	return root
}

func writeFile(t *testing.T, path, content string) {
	t.Helper()
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		t.Fatal(err)
	}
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

func newFixture(t *testing.T) *fixture {
	t.Helper()
	root := directory(t)
	tools := filepath.Join(root, "tools")
	for _, skill := range []string{"adr-import", "adr-new", "ontology-build"} {
		writeFile(t, filepath.Join(tools, "skills", skill, "SKILL.md"), "fixture skill")
	}
	writeFile(t, filepath.Join(tools, ".codex-plugin", "plugin.json"), `{"version":"`+contract.ToolVersion+`"}`)
	dir := filepath.Join(root, "launcher")
	if err := os.MkdirAll(dir, 0o755); err != nil {
		t.Fatal(err)
	}
	launcher := filepath.Join(dir, standInName)
	if err := os.Symlink(self(t), launcher); err != nil {
		t.Fatal(err)
	}
	return &fixture{root: root, launcher: dir, sandbox: task.LaunchSandbox{
		CodexExecutable:    self(t),
		NodeExecutable:     self(t),
		ADRWriterPath:      tools,
		OntologyWriterPath: tools,
		WorkRoot:           filepath.Join(root, "work"),
		BwrapExecutable:    launcher,
		UnshareExecutable:  launcher,
	}}
}

// launches are the stand-in's recorded invocations.
func (f *fixture) launches(t *testing.T) [][]string {
	t.Helper()
	data, err := os.ReadFile(filepath.Join(f.launcher, "launch.jsonl"))
	if errors.Is(err, os.ErrNotExist) {
		return nil
	}
	if err != nil {
		t.Fatal(err)
	}
	var launches [][]string
	for _, line := range strings.Split(string(data), "\n") {
		if line == "" {
			continue
		}
		var args []string
		if err := json.Unmarshal([]byte(line), &args); err != nil {
			t.Fatal(err)
		}
		launches = append(launches, args)
	}
	return launches
}

// held waits until a held check runs and answers its process.
func (f *fixture) held(t *testing.T) int {
	t.Helper()
	deadline := time.Now().Add(30 * time.Second)
	for time.Now().Before(deadline) {
		data, err := os.ReadFile(filepath.Join(f.launcher, "held"))
		if err == nil && len(data) > 0 {
			pid, err := strconv.Atoi(string(data))
			if err != nil {
				t.Fatal(err)
			}
			return pid
		}
		time.Sleep(10 * time.Millisecond)
	}
	t.Fatal("the held check never ran")
	return 0
}

// gone reports whether no process pid exists any more.
func gone(pid int) bool {
	return errors.Is(syscall.Kill(pid, 0), syscall.ESRCH)
}

// cache is session storage with a cached workspace and its manifest.
func (f *fixture) cache(t *testing.T) string {
	t.Helper()
	cache := filepath.Join(f.root, "cache")
	writeFile(t, filepath.Join(cache, "workspace", "answer.txt"), "cached")
	writeFile(t, filepath.Join(cache, "milo-workspace.json"), "{}")
	return cache
}

func digest(value string) string {
	sum := sha256.Sum256([]byte(value))
	return hex.EncodeToString(sum[:])
}

// checkInput is a head re-check of a one-file snapshot running command, within remainingMs.
func checkInput(command []string, remainingMs int) map[string]any {
	return map[string]any{
		"kind": "check",
		"snapshot": map[string]any{"sha": strings.Repeat("a", 40), "complete": true, "files": []any{map[string]any{
			"path": "answer.txt", "content": "before", "digest": digest("before"), "encoding": "utf8", "kind": "text",
			"reason": nil, "mode": "100644",
		}}},
		"checks":      []any{map[string]any{"name": "answer", "command": command}},
		"remainingMs": remainingMs,
	}
}

func decodeInput(t *testing.T, input map[string]any) contract.RuntimeInput {
	t.Helper()
	data, err := json.Marshal(input)
	if err != nil {
		t.Fatal(err)
	}
	var parsed contract.RuntimeInput
	if err := contract.Decode("runtimeInput", data, &parsed); err != nil {
		t.Fatalf("the fixture input breaks the contract: %v", err)
	}
	return parsed
}

// peer is the task's end of an in-process worker's channel.
type peer struct {
	t      *testing.T
	conn   *net.UnixConn
	reader *bufio.Reader
	cancel context.CancelFunc
	done   chan struct{}
}

func socketPair(t *testing.T) (*net.UnixConn, *net.UnixConn) {
	t.Helper()
	fds, err := syscall.Socketpair(syscall.AF_UNIX, syscall.SOCK_STREAM|syscall.SOCK_CLOEXEC, 0)
	if err != nil {
		t.Fatal(err)
	}
	conns := make([]*net.UnixConn, 2)
	for i, fd := range fds {
		file := os.NewFile(uintptr(fd), "channel")
		conn, err := net.FileConn(file)
		file.Close()
		if err != nil {
			t.Fatal(err)
		}
		conns[i] = conn.(*net.UnixConn)
	}
	return conns[0], conns[1]
}

// serve runs a worker in this process on one end of a channel and answers the other end.
func serve(t *testing.T, opts Options) *peer {
	t.Helper()
	own, other := socketPair(t)
	ctx, cancel := context.WithCancel(context.Background())
	p := &peer{t: t, conn: own, reader: bufio.NewReader(own), cancel: cancel, done: make(chan struct{})}
	go func() {
		defer close(p.done)
		Serve(ctx, other, opts)
	}()
	t.Cleanup(func() {
		cancel()
		own.Close()
		select {
		case <-p.done:
		case <-time.After(60 * time.Second):
			t.Error("the worker never ended")
		}
	})
	return p
}

func (p *peer) send(message any) {
	p.t.Helper()
	data, err := json.Marshal(message)
	if err != nil {
		p.t.Fatal(err)
	}
	p.sendLine(string(data))
}

func (p *peer) sendLine(line string) {
	p.t.Helper()
	if _, err := p.conn.Write([]byte(line + "\n")); err != nil {
		p.t.Fatal(err)
	}
}

// next is the worker's next message; io.EOF once the worker closed the channel.
func (p *peer) next() (map[string]json.RawMessage, error) {
	p.t.Helper()
	p.conn.SetReadDeadline(time.Now().Add(60 * time.Second))
	line, err := p.reader.ReadBytes('\n')
	if err != nil {
		return nil, err
	}
	var message map[string]json.RawMessage
	if err := json.Unmarshal(line, &message); err != nil {
		p.t.Fatalf("message %q is no JSON object", line)
	}
	return message, nil
}

// expect is the worker's next message, which must be of kind.
func (p *peer) expect(kind string) map[string]json.RawMessage {
	p.t.Helper()
	message, err := p.next()
	if err != nil {
		p.t.Fatalf("waiting for %s: %v", kind, err)
	}
	if got := text(message["type"]); got != `"`+kind+`"` {
		p.t.Fatalf("message = %s, want %s", encode(p.t, message), kind)
	}
	return message
}

// ended checks that the worker closed the channel after its last message and returned.
func (p *peer) ended() {
	p.t.Helper()
	if message, err := p.next(); !errors.Is(err, io.EOF) {
		p.t.Fatalf("after the last message: %s, %v", encode(p.t, message), err)
	}
	select {
	case <-p.done:
	case <-time.After(30 * time.Second):
		p.t.Fatal("the worker did not return after closing its channel")
	}
}

// boot waits for the worker's boot and launches it.
func (p *peer) boot(launch map[string]any) {
	p.t.Helper()
	p.expect(task.MessageBoot)
	launch["type"] = task.MessageLaunch
	p.send(launch)
}

func text(raw json.RawMessage) string { return string(raw) }

func encode(t *testing.T, value any) string {
	t.Helper()
	data, err := json.Marshal(value)
	if err != nil {
		t.Fatal(err)
	}
	return string(data)
}

// equalJSON compares raw with the JSON encoding of want, as values.
func equalJSON(t *testing.T, label string, raw json.RawMessage, want any) {
	t.Helper()
	var got, expected any
	if err := json.Unmarshal(raw, &got); err != nil {
		t.Fatalf("%s: %v", label, err)
	}
	if err := json.Unmarshal([]byte(encode(t, want)), &expected); err != nil {
		t.Fatal(err)
	}
	if encode(t, got) != encode(t, expected) {
		t.Fatalf("%s = %s, want %s", label, encode(t, got), encode(t, expected))
	}
}

// field is key of value, a JSON object or a decoded message.
func field(t *testing.T, value any, key string) json.RawMessage {
	t.Helper()
	raw, ok := value.(json.RawMessage)
	if !ok {
		raw = json.RawMessage(encode(t, value))
	}
	var fields map[string]json.RawMessage
	if err := json.Unmarshal(raw, &fields); err != nil {
		t.Fatalf("%s is no object", raw)
	}
	found, ok := fields[key]
	if !ok {
		t.Fatalf("%s has no %s", raw, key)
	}
	return found
}

// pinnedReadiness is the readiness the stand-in isolation proves.
func pinnedReadiness() map[string]any {
	return map[string]any{
		"runtime": true, "codex": contract.CodexVersion, "adrWriter": contract.ToolVersion,
		"ontologyWriter": contract.ToolVersion, "modelConfigured": false,
	}
}

// containsArgument reports whether a launch passed value as one of its arguments.
func containsArgument(launches [][]string, value string) bool {
	for _, args := range launches {
		if slices.Contains(args, value) {
			return true
		}
	}
	return false
}
