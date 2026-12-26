package runner

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"reflect"
	"sort"
	"strings"
	"sync"
	"testing"
	"time"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/runtime/codexappserver"
	"github.com/haandol/milo/server/internal/runtime/hooks"
	"github.com/haandol/milo/server/internal/runtime/process"
	"github.com/haandol/milo/server/internal/runtime/sandbox"
	"github.com/haandol/milo/server/internal/runtime/watch"
)

const (
	codexVersion = contract.CodexVersion
	toolVersion  = contract.ToolVersion
	gatewayURL   = "http://127.0.0.1:1/v1"
)

func digest(value string) string {
	sum := sha256.Sum256([]byte(value))
	return hex.EncodeToString(sum[:])
}

// nodePath is the host's Node.js, which the checks, probes and the hook runner of these tests run with, as
// the TypeScript tests run them with process.execPath.
func nodePath(t *testing.T) string {
	t.Helper()
	path, err := exec.LookPath("node")
	if err != nil {
		t.Skip("the runner's checks, probes and hooks run with Node.js on the host stand-in, which this host lacks")
	}
	return path
}

// directory is a fresh short temporary directory by its canonical path, so a proxy socket inside it stays
// within the Unix socket path limit.
func directory(t *testing.T) string {
	t.Helper()
	path, err := os.MkdirTemp("", "milo-runner-")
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

func write(t *testing.T, path, content string) {
	t.Helper()
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(path, []byte(content), 0o644); err != nil {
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

func exists(path string) bool {
	_, err := os.Lstat(path)
	return err == nil
}

func entries(t *testing.T, dir string) []string {
	t.Helper()
	list, err := os.ReadDir(dir)
	if err != nil {
		t.Fatal(err)
	}
	names := []string{}
	for _, entry := range list {
		names = append(names, entry.Name())
	}
	sort.Strings(names)
	return names
}

// listing is every file below dir outside its top-level .git, as sorted relative paths.
func listing(t *testing.T, dir string) []string {
	t.Helper()
	paths := []string{}
	filepath.WalkDir(dir, func(path string, entry os.DirEntry, err error) error {
		if err != nil {
			return err
		}
		relative, _ := filepath.Rel(dir, path)
		if relative == ".git" && entry.IsDir() {
			return filepath.SkipDir
		}
		if !entry.IsDir() {
			paths = append(paths, filepath.ToSlash(relative))
		}
		return nil
	})
	sort.Strings(paths)
	return paths
}

// tree is a JSON value as encoding/json reads it.
func tree(t *testing.T, value any) any {
	t.Helper()
	raw, err := json.Marshal(value)
	if err != nil {
		t.Fatal(err)
	}
	var out any
	if err := json.Unmarshal(raw, &out); err != nil {
		t.Fatal(err)
	}
	return out
}

// decode is value's JSON form read as T, as a fixture literal becomes a contract value.
func decode[T any](t *testing.T, value any) T {
	t.Helper()
	raw, err := json.Marshal(value)
	if err != nil {
		t.Fatal(err)
	}
	var out T
	if err := json.Unmarshal(raw, &out); err != nil {
		t.Fatal(err)
	}
	return out
}

func text(t *testing.T, value any) string {
	t.Helper()
	raw, err := json.Marshal(value)
	if err != nil {
		t.Fatal(err)
	}
	return string(raw)
}

// equal asserts that got and want have the same JSON form.
func equal(t *testing.T, label string, got, want any) {
	t.Helper()
	if g, w := tree(t, got), tree(t, want); !reflect.DeepEqual(g, w) {
		t.Fatalf("%s:\n got %s\nwant %s", label, text(t, g), text(t, w))
	}
}

// subset reports whether got holds want as Jest's toMatchObject does: every key of a wanted object with a
// matching value, and arrays of the same length matched item by item.
func subset(got, want any) bool {
	switch w := want.(type) {
	case map[string]any:
		g, ok := got.(map[string]any)
		if !ok {
			return false
		}
		for key, value := range w {
			item, present := g[key]
			if !present || !subset(item, value) {
				return false
			}
		}
		return true
	case []any:
		g, ok := got.([]any)
		if !ok || len(g) != len(w) {
			return false
		}
		for i := range w {
			if !subset(g[i], w[i]) {
				return false
			}
		}
		return true
	}
	return reflect.DeepEqual(got, want)
}

// matches asserts that got holds want (see subset).
func matches(t *testing.T, label string, got, want any) {
	t.Helper()
	if g, w := tree(t, got), tree(t, want); !subset(g, w) {
		t.Fatalf("%s does not match:\n got %s\nwant %s", label, text(t, g), text(t, w))
	}
}

// absent asserts that the JSON object of value has none of the keys.
func absent(t *testing.T, value any, keys ...string) {
	t.Helper()
	object, _ := tree(t, value).(map[string]any)
	for _, key := range keys {
		if _, ok := object[key]; ok {
			t.Fatalf("%s is present: %s", key, text(t, object[key]))
		}
	}
}

func field(t *testing.T, value any, path ...string) any {
	t.Helper()
	current := tree(t, value)
	for _, key := range path {
		object, ok := current.(map[string]any)
		if !ok {
			return nil
		}
		current = object[key]
	}
	return current
}

func notContains(t *testing.T, label, haystack string, needles ...string) {
	t.Helper()
	for _, needle := range needles {
		if strings.Contains(haystack, needle) {
			t.Fatalf("%s contains %q", label, needle)
		}
	}
}

func contains(t *testing.T, label, haystack string, needles ...string) {
	t.Helper()
	for _, needle := range needles {
		if !strings.Contains(haystack, needle) {
			t.Fatalf("%s lacks %q", label, needle)
		}
	}
}

func after(text, marker string) string {
	_, rest, _ := strings.Cut(text, marker)
	return rest
}

// parsed is a JSON text read as a value; a test fails on anything else.
func parsed(t *testing.T, value string) any {
	t.Helper()
	var out any
	if err := json.Unmarshal([]byte(value), &out); err != nil {
		t.Fatalf("not JSON: %v: %q", err, value)
	}
	return out
}

// codeOfError is the runtime error code a round failed with.
func codeOfError(t *testing.T, err error) contract.RuntimeError {
	t.Helper()
	var failed *Error
	if !errors.As(err, &failed) {
		t.Fatalf("not a runner error: %v", err)
	}
	return failed.Code
}

// workResult is the round's work result after it passed the runtime contract, as the TypeScript tests parse
// it with runtimeWorkResultSchema.
func workResult(t *testing.T, result Result, err error) *contract.RuntimeWorkResult {
	t.Helper()
	if err != nil {
		t.Fatalf("run: %v", err)
	}
	if result.Work == nil {
		t.Fatalf("no work result: %s", text(t, result))
	}
	raw, err := json.Marshal(result.Work)
	if err != nil {
		t.Fatal(err)
	}
	if err := contract.Validate("runtimeWorkResult", raw); err != nil {
		t.Fatalf("the work result breaks the contract: %v\n%s", err, raw)
	}
	return result.Work
}

// completed is a process that ended on its own with exit code 0.
func completed(stdout string) process.Result {
	return process.Result{Code: pointer(0), Stdout: stdout, Terminated: true}
}

// stalledProcess is a model process stopped by a stall order: no output, killed, its end confirmed.
var stalledProcess = process.Result{Terminated: true, Stalled: true}

// oneShot is a one-shot Codex invocation's event stream answering value with the given usage.
func oneShot(t *testing.T, value any, input, output int) process.Result {
	t.Helper()
	answer := value
	if _, ok := value.(string); !ok {
		answer = text(t, value)
	}
	return completed(text(t, map[string]any{"type": "item.completed", "item": map[string]any{"type": "agent_message", "text": answer}}) + "\n" +
		text(t, map[string]any{"type": "turn.completed", "usage": map[string]any{"input_tokens": input, "output_tokens": output}}))
}

// codexCall is one one-shot invocation the stand-in received.
type codexCall struct {
	workspace string
	args      []string
	opts      sandbox.CodexOptions
}

// sessionCall is one app-server session the stand-in started.
type sessionCall struct {
	workspace string
	args      []string
	opts      sandbox.SessionOptions
}

// commandCall is one command the stand-in ran.
type commandCall struct {
	kind      string
	workspace string
	argv      []string
	opts      sandbox.CommandOptions
}

// isolation stands in for the task session's sandbox: Codex's configuration, the Node.js it mounts and its
// options are the real sandbox's; one-shot invocations, sessions and commands are the test's.
type isolation struct {
	real *sandbox.Sandbox
	mu   sync.Mutex

	codexFn         func(ctx context.Context, call codexCall) (process.Result, error)
	sessionFn       func(ctx context.Context, call sessionCall) (codexappserver.Session, error)
	commandFn       func(ctx context.Context, call commandCall) (process.Result, error)
	configurationFn func(readOnly bool, gateway, model string, effort sandbox.Effort, tools *sandbox.Tools) []string

	codexCalls   []codexCall
	sessionCalls []sessionCall
	commandCalls []commandCall
	events       []string
}

func (s *isolation) event(name string) {
	s.mu.Lock()
	s.events = append(s.events, name)
	s.mu.Unlock()
}

func (s *isolation) recorded() []string {
	s.mu.Lock()
	defer s.mu.Unlock()
	return append([]string{}, s.events...)
}

func (s *isolation) Node() string             { return s.real.Node() }
func (s *isolation) Options() sandbox.Options { return s.real.Options() }

func (s *isolation) CodexConfiguration(readOnly bool, gateway, model string, effort sandbox.Effort, tools *sandbox.Tools) []string {
	if s.configurationFn != nil {
		return s.configurationFn(readOnly, gateway, model, effort, tools)
	}
	return s.real.CodexConfiguration(readOnly, gateway, model, effort, tools)
}

func (s *isolation) Codex(ctx context.Context, workspace string, args []string, opts sandbox.CodexOptions) (process.Result, error) {
	call := codexCall{workspace, args, opts}
	s.mu.Lock()
	s.codexCalls = append(s.codexCalls, call)
	fn := s.codexFn
	s.mu.Unlock()
	if fn == nil {
		return process.Result{}, errors.New("unexpected model invocation")
	}
	return fn(ctx, call)
}

func (s *isolation) CodexSession(ctx context.Context, workspace string, args []string, opts sandbox.SessionOptions) (codexappserver.Session, error) {
	call := sessionCall{workspace, args, opts}
	s.mu.Lock()
	s.sessionCalls = append(s.sessionCalls, call)
	fn := s.sessionFn
	s.mu.Unlock()
	if fn == nil {
		return nil, errors.New("unexpected session")
	}
	return fn(ctx, call)
}

func (s *isolation) Command(ctx context.Context, workspace string, command []string, opts sandbox.CommandOptions) (process.Result, error) {
	call := commandCall{workspace: workspace, argv: command, opts: opts}
	s.mu.Lock()
	fn := s.commandFn
	s.mu.Unlock()
	if fn == nil {
		fn = s.host
	}
	return fn(ctx, call)
}

func (s *isolation) record(call commandCall) {
	s.mu.Lock()
	s.commandCalls = append(s.commandCalls, call)
	s.mu.Unlock()
}

func (s *isolation) commands() []commandCall {
	s.mu.Lock()
	defer s.mu.Unlock()
	return append([]commandCall{}, s.commandCalls...)
}

func (s *isolation) codexes() []codexCall {
	s.mu.Lock()
	defer s.mu.Unlock()
	return append([]codexCall{}, s.codexCalls...)
}

func (s *isolation) sessions() []sessionCall {
	s.mu.Lock()
	defer s.mu.Unlock()
	return append([]sessionCall{}, s.sessionCalls...)
}

// isHookRunner reports whether argv is the in-sandbox hook runner of a hook or a tool installation.
func isHookRunner(argv []string) bool { return len(argv) == 5 && argv[2] == hooks.Runner }

// host runs a command on the host instead of in bubblewrap: the hook runner with the real supervisor proxy
// (its socket mapped from the bind mount), everything else as it is. The tools mount is mapped to its host
// directory, in the mise data directory and in the PATH entries a command runs with.
func (s *isolation) host(ctx context.Context, call commandCall) (process.Result, error) {
	opts := call.opts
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
	argv := call.argv
	if isHookRunner(argv) {
		socket := ""
		for _, mount := range opts.Mounts {
			if mount.Target == hooks.ProxySocket {
				socket = mount.Source
			}
		}
		argv = []string{argv[0], argv[1], argv[2], socket, argv[4]}
	}
	return process.Run(ctx, argv[0], argv[1:], process.Options{Dir: call.workspace, Timeout: opts.Timeout, Env: env})
}

// harnessOptions are what a test's runner is made with besides its isolation.
type harnessOptions struct {
	workspaceCache      string
	egress              hooks.Egress
	verificationTimeout time.Duration
	mise                bool
	workRoot            string
}

// harness is one runner over the stand-in isolation, in a root of its own.
type harness struct {
	t       *testing.T
	root    string
	iso     *isolation
	runner  *Runner
	watch   *watch.Watch
	mise    string
	started int
}

func newHarness(t *testing.T, options harnessOptions) *harness {
	t.Helper()
	root := directory(t)
	node := nodePath(t)
	validator := filepath.Join(t.TempDir(), "ontology-check.mjs")
	write(t, validator, "// The tests replace the validator's run.\n")
	workRoot := root
	if options.workRoot != "" {
		workRoot = filepath.Join(root, options.workRoot)
	}
	sandboxOptions := sandbox.Options{
		CodexExecutable:    "",
		NodeExecutable:     node,
		ADRWriterPath:      root,
		OntologyWriterPath: root,
		WorkRoot:           workRoot,
	}
	h := &harness{t: t, root: root, watch: watch.New(nil, nil)}
	if options.mise {
		bin, err := os.MkdirTemp(root, "bin-")
		if err != nil {
			t.Fatal(err)
		}
		h.mise = fakeMise(t, bin, node)
		sandboxOptions.MiseExecutable = h.mise
	}
	h.iso = &isolation{real: sandbox.New(sandboxOptions)}
	h.runner = New(Options{
		Isolation: h.iso,
		Readiness: contract.RuntimeProbeReadiness{
			Runtime: true, Codex: pointer(codexVersion), AdrWriter: pointer(toolVersion), OntologyWriter: pointer(toolVersion), ModelConfigured: true,
		},
		Model:                    "fixture-model",
		GatewayURL:               gatewayURL,
		Egress:                   options.egress,
		WorkspaceCache:           options.workspaceCache,
		VerificationCheckTimeout: options.verificationTimeout,
		OntologyValidator:        validator,
	})
	return h
}

// run carries one round of input with a fresh context, the harness's watch and a start counter.
func (h *harness) run(ctx context.Context, input contract.RuntimeInput) (Result, error) {
	if ctx == nil {
		ctx = context.Background()
	}
	return h.runner.Run(ctx, input, Hooks{
		Started: func(int64) { h.started++ },
		Watch:   h.watch,
	})
}

// perform carries a work input and returns its contract-valid work result.
func (h *harness) perform(work contract.RuntimeWorkInput) *contract.RuntimeWorkResult {
	h.t.Helper()
	result, err := h.run(nil, contract.RuntimeInput{Kind: contract.Perform, Work: &work})
	return workResult(h.t, result, err)
}

// performErr carries a work input that must fail, and returns the failure's code.
func (h *harness) performErr(ctx context.Context, work contract.RuntimeWorkInput) contract.RuntimeError {
	h.t.Helper()
	result, err := h.run(ctx, contract.RuntimeInput{Kind: contract.Perform, Work: &work})
	if err == nil {
		h.t.Fatalf("the round succeeded: %s", text(h.t, result))
	}
	return codeOfError(h.t, err)
}

// fakeMise is a stand-in for the pinned mise: `install` makes each requested `name@version` under the data
// directory with an executable `name` (it prints its name and version, or runs Node with its arguments), and
// `bin-paths` prints the bin directory of each one as the isolation sees it. A version naming `unreachable`
// fails as an unreachable registry does; one naming `slow` takes 20 seconds; one naming `helper` also brings a
// `codex-linux-sandbox`. Each invocation is logged with the entries of its working directory.
func fakeMise(t *testing.T, bin, node string) string {
	t.Helper()
	path := filepath.Join(bin, "mise")
	script := `#!` + node + `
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
    fs.writeFileSync(path.join(dir, name), '#!/bin/sh\nif [ "$#" -gt 0 ]; then exec ` + node + ` "$@"; fi\necho "' + name + ' ' + version + '"\n', { mode: 0o755 })
    if (version.includes('helper')) fs.writeFileSync(path.join(dir, 'codex-linux-sandbox'), '#!/bin/sh\n', { mode: 0o755 })
    console.error('mise ' + request + ' installed')
  } else if (command === 'bin-paths') {
    if (!fs.existsSync(path.join(data, 'installs', name, version))) process.exit(1)
    console.log(` + fmt.Sprintf("%q", sandbox.LanguageToolsRoot) + ` + '/installs/' + name + '/' + version + '/bin')
  } else process.exit(2)
}
`
	if err := os.WriteFile(path, []byte(script), 0o755); err != nil {
		t.Fatal(err)
	}
	return path
}

func binPath(name, version string) string {
	return sandbox.LanguageToolsRoot + "/installs/" + name + "/" + version + "/bin"
}

// miseCall is what the stand-in mise was asked, with the entries of the directory it ran in.
type miseCall struct {
	Command  string   `json:"command"`
	Requests []string `json:"requests"`
	Entries  []string `json:"entries"`
}

func (h *harness) toolsRoot() string { return filepath.Join(h.root, "language-tools") }

func (h *harness) miseCalls() []miseCall {
	h.t.Helper()
	data, _ := os.ReadFile(filepath.Join(h.toolsRoot(), "calls.jsonl"))
	var calls []miseCall
	for _, line := range strings.Split(string(data), "\n") {
		if line == "" {
			continue
		}
		var entry miseCall
		if err := json.Unmarshal([]byte(line), &entry); err != nil {
			h.t.Fatal(err)
		}
		calls = append(calls, entry)
	}
	return calls
}

// inProcessTurn is one turn the in-process app-server hands to the test.
type inProcessTurn struct {
	ctx       context.Context
	workspace string
	// text is the turn's input text.
	text    string
	timeout time.Duration
}

// inProcessAnswer is a turn's answer: the final answer (a string as is, anything else as its JSON), this turn's
// own tokens (the stand-in reports the thread's absolute totals), and streamed reasoning the runner must never
// keep.
type inProcessAnswer struct {
	answer    any
	usage     *[2]int64
	reasoning string
}

// inProcessAppServer is an in-process stand-in for the pinned `codex app-server` speaking the JSON-RPC subset
// the runner uses: initialize, thread/start, turn/start and turn/interrupt, with item, token usage and turn
// notifications. Each turn is answered by turn; an error fails that turn. It has no process of its own, so
// nothing is paused while checks run.
func inProcessAppServer(turn func(call inProcessTurn) (inProcessAnswer, error)) func(ctx context.Context, call sessionCall) (codexappserver.Session, error) {
	return func(ctx context.Context, call sessionCall) (codexappserver.Session, error) {
		s := &memorySession{
			ctx: ctx, workspace: call.workspace, timeout: call.opts.Timeout, turn: turn,
			out: make(chan []byte, 4096), done: make(chan struct{}), open: true,
		}
		go func() {
			for {
				select {
				case chunk := <-s.out:
					s.mu.Lock()
					open := s.open
					s.mu.Unlock()
					if open {
						call.opts.OnStdout(chunk)
					}
				case <-s.done:
					return
				}
			}
		}()
		go func() {
			select {
			case <-ctx.Done():
				s.finish(nil, true)
			case <-s.done:
			}
		}()
		return s, nil
	}
}

type memorySession struct {
	ctx       context.Context
	workspace string
	timeout   time.Duration
	turn      func(inProcessTurn) (inProcessAnswer, error)
	out       chan []byte
	done      chan struct{}

	mu      sync.Mutex
	open    bool
	result  process.Result
	pending string
	turns   int
	totals  [2]int64
}

func (s *memorySession) Pid() int { return 0 }

func (s *memorySession) emit(message map[string]any) {
	line, _ := json.Marshal(message)
	select {
	case s.out <- append(line, '\n'):
	default:
	}
}

func (s *memorySession) notify(method string, params map[string]any) {
	params["threadId"] = "thread-1"
	s.emit(map[string]any{"method": method, "params": params})
}

func (s *memorySession) Write(data string) bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	if !s.open {
		return false
	}
	s.pending += data
	for {
		line, rest, found := strings.Cut(s.pending, "\n")
		if !found {
			break
		}
		s.pending = rest
		if strings.TrimSpace(line) == "" {
			continue
		}
		var message map[string]any
		decoder := json.NewDecoder(bytes.NewReader([]byte(line)))
		decoder.UseNumber()
		if decoder.Decode(&message) != nil {
			continue
		}
		s.handle(message)
	}
	return true
}

func (s *memorySession) handle(message map[string]any) {
	id := message["id"]
	switch message["method"] {
	case "initialize":
		s.emit(map[string]any{"id": id, "result": map[string]any{"userAgent": "stub", "codexHome": "/codex-state", "platformFamily": "unix", "platformOs": "linux"}})
	case "thread/start":
		s.emit(map[string]any{"id": id, "result": map[string]any{"thread": map[string]any{"id": "thread-1"}}})
	case "turn/interrupt":
		s.emit(map[string]any{"id": id, "result": map[string]any{}})
	case "turn/start":
		s.turns++
		number := s.turns
		turnID := fmt.Sprintf("turn-%d", number)
		params, _ := message["params"].(map[string]any)
		inputs, _ := params["input"].([]any)
		input := ""
		if len(inputs) > 0 {
			first, _ := inputs[0].(map[string]any)
			input, _ = first["text"].(string)
		}
		s.emit(map[string]any{"id": id, "result": map[string]any{"turn": map[string]any{"id": turnID, "status": "inProgress", "items": []any{}}}})
		s.notify("turn/started", map[string]any{"turn": map[string]any{"id": turnID, "status": "inProgress", "items": []any{}}})
		go s.answer(number, turnID, input)
	}
}

func (s *memorySession) answer(number int, turnID, input string) {
	answered, err := s.turn(inProcessTurn{ctx: s.ctx, workspace: s.workspace, text: input, timeout: s.timeout})
	if err != nil {
		s.notify("turn/completed", map[string]any{"turn": map[string]any{"id": turnID, "status": "failed", "items": []any{}, "error": map[string]any{"message": "stub"}}})
		return
	}
	if answered.reasoning != "" {
		s.notify("item/completed", map[string]any{"turnId": turnID, "item": map[string]any{"type": "reasoning", "id": "r", "summary": []string{answered.reasoning}}})
	}
	answer, ok := answered.answer.(string)
	if !ok {
		raw, _ := json.Marshal(answered.answer)
		answer = string(raw)
	}
	s.notify("item/completed", map[string]any{"turnId": turnID, "item": map[string]any{"type": "agentMessage", "id": fmt.Sprintf("m-%d", number), "text": answer}})
	if answered.usage != nil {
		s.mu.Lock()
		s.totals[0] += answered.usage[0]
		s.totals[1] += answered.usage[1]
		total := map[string]any{"inputTokens": s.totals[0], "outputTokens": s.totals[1], "totalTokens": s.totals[0] + s.totals[1]}
		s.mu.Unlock()
		s.notify("thread/tokenUsage/updated", map[string]any{"turnId": turnID, "tokenUsage": map[string]any{"total": total, "last": total}})
	}
	s.notify("turn/completed", map[string]any{"turn": map[string]any{"id": turnID, "status": "completed", "items": []any{}}})
}

func (s *memorySession) finish(code *int, aborted bool) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if !s.open {
		return
	}
	s.open = false
	s.result = process.Result{Code: code, Terminated: true, Aborted: aborted}
	close(s.done)
}

func (s *memorySession) End()  { s.finish(pointer(0), false) }
func (s *memorySession) Stop() { s.finish(nil, false) }

func (s *memorySession) Wait() process.Result {
	<-s.done
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.result
}

// usage is a turn's own tokens.
func usage(input, output int64) *[2]int64 { return &[2]int64{input, output} }

// changeAnswer is a modifying turn's answer of a change of nothing claimed.
func changeAnswer(summary string) map[string]any {
	return map[string]any{"kind": "change", "changes": []any{}, "checks": []any{}, "summary": summary, "scopeChanged": false}
}

// entity is the shared identity fields of a fixture record.
func entity(id string) map[string]any {
	return map[string]any{"id": id, "projectId": "project", "revision": 1, "createdAt": 1, "updatedAt": 1}
}

func merge(maps ...map[string]any) map[string]any {
	out := map[string]any{}
	for _, m := range maps {
		for key, value := range m {
			out[key] = value
		}
	}
	return out
}

// snapshotFile is one text file of a fixture snapshot.
func snapshotFile(path, content string) map[string]any {
	return map[string]any{"path": path, "content": content, "digest": digest(content), "encoding": "utf8", "kind": "text", "reason": nil, "mode": "100644"}
}
