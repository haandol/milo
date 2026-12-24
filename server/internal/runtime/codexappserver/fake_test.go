package codexappserver

import (
	"bufio"
	"context"
	"encoding/json"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/haandol/milo/server/internal/runtime/process"
)

// The test binary doubles as the stand-ins the tests start: with one of these variables set it runs that
// stand-in instead of the tests.
const (
	fakeServerVariable     = "MILO_FAKE_APP_SERVER_PLAN"
	fakeBackgroundVariable = "MILO_FAKE_BACKGROUND"
	fakeExitVariable       = "MILO_FAKE_EXIT"
)

func TestMain(m *testing.M) {
	if plan := os.Getenv(fakeServerVariable); plan != "" {
		runFakeServer(plan)
		return
	}
	if path := os.Getenv(fakeBackgroundVariable); path != "" {
		for {
			if file, err := os.OpenFile(path, os.O_APPEND|os.O_CREATE|os.O_WRONLY, 0o644); err == nil {
				file.WriteString("x")
				file.Close()
			}
			time.Sleep(5 * time.Millisecond)
		}
	}
	if os.Getenv(fakeExitVariable) != "" {
		// Ends at once, printing a secret-looking line, before answering anything.
		os.Stderr.WriteString("token=secret-value\n")
		os.Exit(3)
	}
	os.Exit(m.Run())
}

// fakePlan drives the stand-in app-server; every message it receives is logged for assertions.
type fakePlan struct {
	Log               string     `json:"log"`
	Silent            bool       `json:"silent,omitempty"`
	InitializeDelayMs int        `json:"initializeDelayMs,omitempty"`
	Turns             []planTurn `json:"turns"`
}

type planTurn struct {
	Write      [][2]string `json:"write,omitempty"`
	Answer     any         `json:"answer,omitempty"`
	Usage      [][2]int64  `json:"usage,omitempty"`
	Request    string      `json:"request,omitempty"`
	Stall      bool        `json:"stall,omitempty"`
	Background string      `json:"background,omitempty"`
	RateLimits any         `json:"rateLimits,omitempty"`
	// Flood writes one line longer than the message bound instead of answering.
	Flood bool `json:"flood,omitempty"`
}

// runFakeServer is a stand-in for the pinned `codex app-server` speaking its newline-delimited JSON-RPC:
// initialize, thread/start, turn/start and turn/interrupt, server requests, and the item, token usage, rate
// limit and turn notifications. Each turn follows the plan. Like the single-threaded server it stands in for,
// it handles one event at a time: an input line or a delayed reply.
func runFakeServer(planPath string) {
	data, err := os.ReadFile(planPath)
	if err != nil {
		os.Exit(70)
	}
	var plan fakePlan
	if json.Unmarshal(data, &plan) != nil {
		os.Exit(70)
	}
	logEntry := func(entry any) {
		line, _ := json.Marshal(entry)
		file, err := os.OpenFile(plan.Log, os.O_APPEND|os.O_CREATE|os.O_WRONLY, 0o644)
		if err != nil {
			return
		}
		file.Write(append(line, '\n'))
		file.Close()
	}
	logEntry(map[string]any{"pid": os.Getpid()})
	out := bufio.NewWriter(os.Stdout)
	send := func(message any) {
		line, _ := json.Marshal(message)
		out.Write(append(line, '\n'))
		out.Flush()
	}
	notify := func(method string, params map[string]any) {
		params["threadId"] = "thread-1"
		send(map[string]any{"method": method, "params": params})
	}
	events := make(chan func(), 16)
	lines := make(chan string)
	go func() {
		scanner := bufio.NewScanner(os.Stdin)
		scanner.Buffer(make([]byte, 1024*1024), 64*1024*1024)
		for scanner.Scan() {
			lines <- scanner.Text()
		}
		close(lines)
	}()
	turns := 0
	current := ""
	var answer func(message map[string]any)
	finish := func(step planTurn, id string) {
		for _, usage := range step.Usage {
			notify("thread/tokenUsage/updated", map[string]any{"turnId": id, "tokenUsage": map[string]any{
				"total": map[string]any{"inputTokens": usage[0], "outputTokens": usage[1], "totalTokens": usage[0] + usage[1], "cachedInputTokens": usage[0] / 5, "reasoningOutputTokens": 0},
				"last":  map[string]any{"inputTokens": 1, "outputTokens": 1, "totalTokens": 2, "cachedInputTokens": 0, "reasoningOutputTokens": 0},
			}})
		}
		if step.RateLimits != nil {
			send(map[string]any{"method": "account/rateLimits/updated", "params": map[string]any{"rateLimits": step.RateLimits}})
		}
		notify("item/completed", map[string]any{"turnId": id, "item": map[string]any{"type": "reasoning", "id": "reasoning-" + id, "summary": []string{"private-reasoning-marker"}, "content": []any{}}})
		text, _ := json.Marshal(step.Answer)
		notify("item/completed", map[string]any{"turnId": id, "item": map[string]any{"type": "agentMessage", "id": "message-" + id, "text": string(text), "phase": "final_answer"}})
		notify("turn/completed", map[string]any{"turn": map[string]any{"id": id, "status": "completed", "items": []any{}}})
		current = ""
	}
	start := func(message map[string]any) {
		index := min(turns, len(plan.Turns)-1)
		step := plan.Turns[index]
		turns++
		id := "turn-" + itoa(turns)
		current = id
		notify("turn/started", map[string]any{"turn": map[string]any{"id": id, "status": "inProgress", "items": []any{}}})
		send(map[string]any{"id": message["id"], "result": map[string]any{"turn": map[string]any{"id": id, "status": "inProgress", "items": []any{}}}})
		for _, write := range step.Write {
			os.WriteFile(write[0], []byte(write[1]), 0o644)
		}
		if step.Background != "" {
			self, _ := os.Executable()
			child := exec.Command(self)
			child.Env = append(os.Environ(), fakeBackgroundVariable+"="+step.Background)
			child.Env = without(child.Env, fakeServerVariable)
			if child.Start() == nil {
				logEntry(map[string]any{"background": child.Process.Pid})
			}
		}
		if step.Stall {
			return
		}
		if step.Flood {
			out.WriteString(strings.Repeat("x", messageMaxBytes+1))
			out.Flush()
			return
		}
		if step.Request != "" {
			methods := map[string]string{"userInput": "item/tool/requestUserInput", "approval": "item/commandExecution/requestApproval", "tool": "item/tool/call"}
			answer = func(response map[string]any) {
				answer = nil
				logEntry(map[string]any{"response": response})
				if step.Request == "tool" {
					finish(step, id)
				}
			}
			send(map[string]any{"id": "server-1", "method": methods[step.Request], "params": map[string]any{
				"threadId": "thread-1", "turnId": id, "itemId": "item-1", "callId": "call-1", "tool": "lookup",
				"arguments": map[string]any{}, "isBlocking": true,
				"questions": []any{map[string]any{"id": "q", "header": "Choice", "question": "Which file?"}},
				"command":   "rm -rf /",
			}})
			return
		}
		finish(step, id)
	}
	receive := func(message map[string]any) {
		logEntry(map[string]any{"received": message})
		method, hasMethod := message["method"].(string)
		switch {
		case method == "initialize":
			reply := func() {
				send(map[string]any{"id": message["id"], "result": map[string]any{"userAgent": "stub", "codexHome": "/codex-state", "platformFamily": "unix", "platformOs": "linux"}})
			}
			if plan.InitializeDelayMs > 0 {
				time.AfterFunc(time.Duration(plan.InitializeDelayMs)*time.Millisecond, func() { events <- reply })
			} else {
				reply()
			}
		case method == "thread/start":
			send(map[string]any{"id": message["id"], "result": map[string]any{"thread": map[string]any{"id": "thread-1"}}})
		case method == "turn/interrupt":
			send(map[string]any{"id": message["id"], "result": map[string]any{}})
			if current != "" {
				notify("turn/completed", map[string]any{"turn": map[string]any{"id": current, "status": "interrupted", "items": []any{}}})
			}
			current = ""
		case method == "turn/start":
			if !plan.Silent {
				start(message)
			}
		case !hasMethod && answer != nil:
			answer(message)
		}
	}
	for {
		select {
		case line, open := <-lines:
			if !open {
				logEntry(map[string]any{"end": true})
				os.Exit(0)
			}
			if strings.TrimSpace(line) == "" {
				continue
			}
			var message map[string]any
			if json.Unmarshal([]byte(line), &message) != nil {
				os.Exit(71)
			}
			receive(message)
		case event := <-events:
			event()
		}
	}
}

func itoa(n int) string {
	line, _ := json.Marshal(n)
	return string(line)
}

func without(env []string, name string) []string {
	kept := env[:0:0]
	for _, entry := range env {
		if !strings.HasPrefix(entry, name+"=") {
			kept = append(kept, entry)
		}
	}
	return kept
}

// fixture is one stand-in server with its plan, log and workspace.
type fixture struct {
	t         *testing.T
	workspace string
	plan      string
	log       string
	opened    int
}

type fixtureOptions struct {
	silent            bool
	initializeDelayMs int
}

func newFixture(t *testing.T, turns []planTurn, options fixtureOptions) *fixture {
	t.Helper()
	root := t.TempDir()
	f := &fixture{t: t, workspace: filepath.Join(root, "workspace"), plan: filepath.Join(root, "plan.json"), log: filepath.Join(root, "server.log")}
	if err := os.Mkdir(f.workspace, 0o755); err != nil {
		t.Fatal(err)
	}
	for i := range turns {
		if turns[i].Answer == nil {
			turns[i].Answer = change
		}
	}
	data, err := json.Marshal(fakePlan{Log: f.log, Silent: options.silent, InitializeDelayMs: options.initializeDelayMs, Turns: turns})
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(f.plan, data, 0o644); err != nil {
		t.Fatal(err)
	}
	return f
}

// change is the answer a turn gives unless its plan names another.
var change = map[string]any{"kind": "change", "changes": []any{}, "checks": []any{}, "summary": "Answer updated.", "scopeChanged": false}

// open starts the stand-in in the workspace under the same process rules as the real server.
func (f *fixture) open(ctx context.Context, onStdout func([]byte)) (Session, error) {
	f.opened++
	return startSelf(ctx, f.workspace, map[string]string{fakeServerVariable: f.plan}, onStdout)
}

func startSelf(ctx context.Context, dir string, env map[string]string, onStdout func([]byte)) (Session, error) {
	self, err := os.Executable()
	if err != nil {
		return nil, err
	}
	handle, err := process.Start(ctx, self, nil, process.Options{
		Dir:           dir,
		Timeout:       60 * time.Second,
		Env:           env,
		OnStdout:      onStdout,
		DiscardStderr: true,
	})
	if err != nil {
		return nil, err
	}
	return handle, nil
}

func (f *fixture) entries() []map[string]any {
	f.t.Helper()
	data, err := os.ReadFile(f.log)
	if err != nil {
		f.t.Fatal(err)
	}
	var entries []map[string]any
	for _, line := range strings.Split(strings.TrimSpace(string(data)), "\n") {
		var entry map[string]any
		if err := json.Unmarshal([]byte(line), &entry); err != nil {
			f.t.Fatal(err)
		}
		entries = append(entries, entry)
	}
	return entries
}

func (f *fixture) received() []map[string]any {
	var messages []map[string]any
	for _, entry := range f.entries() {
		if message, ok := entry["received"].(map[string]any); ok {
			messages = append(messages, message)
		}
	}
	return messages
}

func (f *fixture) withMethod(method string) []map[string]any {
	var messages []map[string]any
	for _, message := range f.received() {
		if message["method"] == method {
			messages = append(messages, message)
		}
	}
	return messages
}

func (f *fixture) turnInputs() []string {
	var inputs []string
	for _, message := range f.withMethod("turn/start") {
		input := message["params"].(map[string]any)["input"].([]any)
		inputs = append(inputs, input[0].(map[string]any)["text"].(string))
	}
	return inputs
}

// logged is the first value of the log entries under key.
func (f *fixture) logged(key string) any {
	for _, entry := range f.entries() {
		if value, ok := entry[key]; ok {
			return value
		}
	}
	f.t.Fatalf("no %s in the server log", key)
	return nil
}
