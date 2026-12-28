package runner

import (
	"context"
	"errors"
	"path/filepath"
	"strconv"
	"strings"
	"syscall"
	"testing"
	"time"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/runtime/codexappserver"
	"github.com/haandol/milo/server/internal/runtime/process"
	"github.com/haandol/milo/server/internal/runtime/sandbox"
)

// stubAppServer is a stand-in for the pinned `codex app-server` speaking its newline-delimited JSON-RPC:
// initialize, thread/start, turn/start and turn/interrupt, server requests, and the item, token usage, rate
// limit and turn notifications. Each turn follows the plan; every message it receives is logged for assertions.
const stubAppServer = `
const fs = require('node:fs')
const { spawn } = require('node:child_process')
const plan = JSON.parse(fs.readFileSync(process.argv[2], 'utf8'))
const log = (entry) => fs.appendFileSync(plan.log, JSON.stringify(entry) + '\n')
log({ pid: process.pid })
const send = (message) => process.stdout.write(JSON.stringify(message) + '\n')
const notify = (method, params) => send({ method, params: { threadId: 'thread-1', ...params } })
let turns = 0
let current = null
let answer = null
let buffer = ''
process.stdin.setEncoding('utf8')
process.stdin.on('data', (chunk) => {
  buffer += chunk
  for (let end = buffer.indexOf('\n'); end !== -1; end = buffer.indexOf('\n')) {
    const line = buffer.slice(0, end)
    buffer = buffer.slice(end + 1)
    if (line.trim()) receive(JSON.parse(line))
  }
})
process.stdin.on('end', () => {
  log({ end: true })
  process.exit(0)
})
function receive(message) {
  log({ received: message })
  if (message.method === 'initialize') {
    const reply = () => send({ id: message.id, result: { userAgent: 'stub', codexHome: '/codex-state', platformFamily: 'unix', platformOs: 'linux' } })
    if (plan.initializeDelayMs) setTimeout(reply, plan.initializeDelayMs)
    else reply()
  } else if (message.method === 'thread/start') send({ id: message.id, result: { thread: { id: 'thread-1' } } })
  else if (message.method === 'turn/interrupt') {
    send({ id: message.id, result: {} })
    if (current) notify('turn/completed', { turn: { id: current, status: 'interrupted', items: [] } })
    current = null
  } else if (message.method === 'turn/start') {
    if (!plan.silent) void start(message)
  }
  else if (message.method === undefined && answer) answer(message)
}
async function start(message) {
  const step = plan.turns[turns] ?? plan.turns[plan.turns.length - 1]
  const id = 'turn-' + ++turns
  current = id
  notify('turn/started', { turn: { id, status: 'inProgress', items: [] } })
  send({ id: message.id, result: { turn: { id, status: 'inProgress', items: [] } } })
  for (const [path, content] of step.write ?? []) fs.writeFileSync(path, content)
  if (step.background) {
    const child = spawn(process.execPath, ['-e', 'setInterval(()=>require("node:fs").appendFileSync(' + JSON.stringify(step.background) + ',"x"),5)'], { stdio: 'ignore' })
    log({ background: child.pid })
  }
  if (step.request) {
    const methods = { userInput: 'item/tool/requestUserInput', approval: 'item/commandExecution/requestApproval', tool: 'item/tool/call' }
    const response = await new Promise((resolve) => {
      answer = resolve
      send({ id: 'server-1', method: methods[step.request], params: { threadId: 'thread-1', turnId: id, itemId: 'item-1', callId: 'call-1', tool: 'lookup', arguments: {}, isBlocking: true, questions: [{ id: 'q', header: 'Choice', question: 'Which file?' }], command: 'rm -rf /' } })
    })
    answer = null
    log({ response })
    if (step.request !== 'tool') return
  }
  for (const [input, output] of step.usage ?? [])
    notify('thread/tokenUsage/updated', { turnId: id, tokenUsage: { total: { inputTokens: input, outputTokens: output, totalTokens: input + output, cachedInputTokens: Math.floor(input / 5), reasoningOutputTokens: 0 }, last: { inputTokens: 1, outputTokens: 1, totalTokens: 2, cachedInputTokens: 0, reasoningOutputTokens: 0 } } })
  // A stalled turn has reported what it used so far and then writes nothing more.
  if (step.stall) return
  if (step.rateLimits) send({ method: 'account/rateLimits/updated', params: { rateLimits: step.rateLimits } })
  notify('item/completed', { turnId: id, item: { type: 'reasoning', id: 'reasoning-' + turns, summary: ['private-reasoning-marker'], content: [] } })
  notify('item/completed', { turnId: id, item: { type: 'agentMessage', id: 'message-' + turns, text: JSON.stringify(step.answer), phase: 'final_answer' } })
  notify('turn/completed', { turn: { id, status: 'completed', items: [] } })
  current = null
}
`

// planTurn is what the stand-in does in one turn.
type planTurn struct {
	Write      [][2]string `json:"write,omitempty"`
	Answer     any         `json:"answer,omitempty"`
	Usage      [][2]int    `json:"usage,omitempty"`
	Request    string      `json:"request,omitempty"`
	Stall      bool        `json:"stall,omitempty"`
	Background string      `json:"background,omitempty"`
	RateLimits any         `json:"rateLimits,omitempty"`
}

// secret is what secretCheck prints (assembled at run time, so it is not part of the command).
const secret = "TEST-SECRET-0f3a9c"

// credential is a value of the runner's own environment that no check may see.
const credential = "TEST-CREDENTIAL-7d41e2"

// secretCheck prints its whole environment and the secret on standard output, the secret again on standard
// error, and passes only on after.
func secretCheck(node string) contract.Check {
	return contract.Check{Name: "answer is after", Command: []string{node, "-e",
		`process.stdout.write(JSON.stringify(process.env));process.stdout.write(["TEST","SECRET","0f3a9c"].join("-"));process.stderr.write(["TEST","SECRET","0f3a9c"].join("-"));if(require("node:fs").readFileSync("answer.txt","utf8")!=="after")process.exit(1)`}}
}

type turnOptions struct {
	workflow bool
	maxTurns int64
	stallMS  int64
	checks   []contract.Check
}

func turnWork(t *testing.T, options turnOptions) contract.RuntimeWorkInput {
	node := nodePath(t)
	checks := options.checks
	if checks == nil {
		checks = []contract.Check{secretCheck(node)}
	}
	if options.maxTurns == 0 {
		options.maxTurns = 20
	}
	if options.stallMS == 0 {
		options.stallMS = 300_000
	}
	profile := merge(entity("profile"), map[string]any{
		"name": "Turns", "checks": checks, "requiredCi": []any{}, "limits": map[string]any{"activeMs": 60_000, "rounds": 3},
		"stages": []any{"change"}, "harnessInstructions": "FIXED-HARNESS-MARKER", "extensions": []any{}, "compatible": true,
		"validated": true, "parentId": nil,
	})
	work := decode[contract.RuntimeWorkInput](t, map[string]any{
		"run": merge(entity("turn-work"), map[string]any{
			"kind": "change", "requestId": nil, "logicalKey": "turns", "actorId": "actor", "originalActorId": "actor", "resumedBy": []any{},
			"status": "running", "stage": "change", "reason": nil, "sourceSha": strings.Repeat("a", 40), "baselineId": "baseline",
			"ontologyId": nil, "profile": profile, "decisionIds": []any{}, "decisionRevisions": []any{}, "basis": "fixture", "activeMs": 0,
			"rounds": 1, "activeSince": 1, "cancelRequested": false, "predecessorId": nil, "changes": []any{}, "checks": []any{},
			"attempts": []any{}, "model": nil, "toolVersion": nil, "usage": nil, "resultId": nil,
			// Bounds are the API's to apply; the runner honours whatever was pinned at dispatch.
			"execution": map[string]any{"stallMs": options.stallMS, "readTimeoutMs": 2_000, "maxTurns": options.maxTurns},
		}),
		"remainingMs": 60_000,
		"project": merge(entity("project"), map[string]any{
			"name": "Turns", "status": "active", "profileId": "profile", "baselineId": "baseline", "ontologyEnabled": false, "authorityEpoch": 1,
		}),
		"snapshot":  map[string]any{"sha": strings.Repeat("a", 40), "complete": true, "files": []any{snapshotFile("answer.txt", "before")}},
		"request":   map[string]any{"title": "REQUEST-TITLE-MARKER", "body": "Write after into answer.txt."},
		"decisions": []any{}, "ontology": nil, "previousFailure": nil,
	})
	if options.workflow {
		work.Run.Profile.Workflow = pointer(defaultChangeWorkflow(work.Run.Profile.Checks))
	}
	return work
}

type stubHarness struct {
	*harness
	work    contract.RuntimeWorkInput
	logPath string
}

type stubOptions struct {
	silent            bool
	initializeDelayMs int
}

func newStubHarness(t *testing.T, work contract.RuntimeWorkInput, turns []planTurn, options stubOptions) *stubHarness {
	t.Helper()
	node := nodePath(t)
	f := &stubHarness{harness: newHarness(t, harnessOptions{workRoot: "tasks"}), work: work}
	script := filepath.Join(f.root, "stub-app-server.cjs")
	planPath := filepath.Join(f.root, "plan.json")
	f.logPath = filepath.Join(f.root, "server.log")
	write(t, script, stubAppServer)
	for i := range turns {
		answer := turns[i].Answer
		if answer == nil {
			answer = changeAnswer("Answer updated.")
		}
		if work.Run.Profile.Workflow != nil {
			answer = map[string]any{"candidate": answer, "artifacts": []any{}}
		}
		turns[i].Answer = answer
	}
	plan := map[string]any{"log": f.logPath, "turns": turns}
	if options.silent {
		plan["silent"] = true
	}
	if options.initializeDelayMs > 0 {
		plan["initializeDelayMs"] = options.initializeDelayMs
	}
	write(t, planPath, text(t, plan))
	f.iso.sessionFn = func(ctx context.Context, call sessionCall) (codexappserver.Session, error) {
		// The isolation is the sandbox's; this stand-in only replaces the pinned binary behind the same contract.
		equal(t, "session arguments", call.args, append([]string{"app-server"}, f.iso.real.CodexConfiguration(false, gatewayURL, "fixture-model", sandbox.EffortHigh, nil)...))
		handle, err := process.Start(ctx, node, []string{script, planPath}, process.Options{
			Dir: call.workspace, Timeout: call.opts.Timeout, OnStdout: call.opts.OnStdout, DiscardStderr: true,
		})
		if err != nil {
			return nil, err
		}
		return handle, nil
	}
	f.iso.commandFn = func(ctx context.Context, call commandCall) (process.Result, error) {
		f.iso.record(call)
		return process.Run(ctx, call.argv[0], call.argv[1:], process.Options{Dir: call.workspace, Timeout: call.opts.Timeout})
	}
	return f
}

func (f *stubHarness) result() *contract.RuntimeWorkResult {
	f.t.Helper()
	result, err := f.run(nil, contract.RuntimeInput{Kind: contract.Perform, Work: &f.work})
	if err != nil || result.Work == nil {
		f.t.Fatalf("run: %v", err)
	}
	return result.Work
}

func (f *stubHarness) log() []map[string]any {
	f.t.Helper()
	var out []map[string]any
	for _, line := range strings.Split(strings.TrimSpace(read(f.t, f.logPath)), "\n") {
		out = append(out, parsed(f.t, line).(map[string]any))
	}
	return out
}

func (f *stubHarness) received() []map[string]any {
	var out []map[string]any
	for _, entry := range f.log() {
		if message, ok := entry["received"].(map[string]any); ok {
			out = append(out, message)
		}
	}
	return out
}

func (f *stubHarness) withMethod(method string) []map[string]any {
	var out []map[string]any
	for _, message := range f.received() {
		if message["method"] == method {
			out = append(out, message)
		}
	}
	return out
}

func (f *stubHarness) turnInputs() []string {
	var out []string
	for _, message := range f.withMethod("turn/start") {
		input := message["params"].(map[string]any)["input"].([]any)
		out = append(out, input[0].(map[string]any)["text"].(string))
	}
	return out
}

func (f *stubHarness) logged(key string) any {
	for _, entry := range f.log() {
		if value, ok := entry[key]; ok {
			return value
		}
	}
	f.t.Fatalf("no %s in the server log", key)
	return nil
}

// gone reports whether no process has the pid any more.
func gone(pid int) bool { return errors.Is(syscall.Kill(pid, 0), syscall.ESRCH) }

func TestContinuesTheSameThreadWithOnlyTheRunnerConfirmedFailureUntilTheChecksPass(t *testing.T) {
	for _, workflow := range []bool{false, true} {
		t.Run(map[bool]string{false: "without a workflow", true: "with a workflow"}[workflow], func(t *testing.T) {
			t.Setenv("MILO_TEST_CREDENTIAL", credential)
			f := newStubHarness(t, turnWork(t, turnOptions{workflow: workflow}), []planTurn{
				{Write: [][2]string{{"answer.txt", "wrong"}}, Usage: [][2]int{{10, 3}}},
				{Write: [][2]string{{"answer.txt", "after"}}, Usage: [][2]int{{25, 7}}},
			}, stubOptions{})
			result := f.result()
			absent(t, result, "interrupted")
			matches(t, "candidate", result.Candidate, map[string]any{
				"kind": "change", "changes": []any{map[string]any{"path": "answer.txt", "content": "after"}},
				"checks": []any{map[string]any{"name": "answer is after", "status": "passed", "exitCode": 0}},
			})
			// One session, one thread, two turns; the checks ran once after each turn and were not repeated.
			if len(f.iso.sessions()) != 1 || len(f.iso.codexes()) != 0 || len(f.iso.commands()) != 2 {
				t.Fatalf("sessions %d, one-shots %d, commands %d", len(f.iso.sessions()), len(f.iso.codexes()), len(f.iso.commands()))
			}
			threads := f.withMethod("thread/start")
			if len(threads) != 1 {
				t.Fatalf("threads = %d", len(threads))
			}
			equal(t, "thread", threads[0]["params"], map[string]any{"cwd": "/workspace", "ephemeral": true, "approvalPolicy": "never"})
			starts := f.withMethod("turn/start")
			ids := []any{}
			for _, start := range starts {
				params := start["params"].(map[string]any)
				ids = append(ids, params["threadId"])
				if _, ok := params["outputSchema"]; !ok {
					t.Fatal("a turn has no output schema")
				}
			}
			equal(t, "thread ids", ids, []any{"thread-1", "thread-1"})
			inputs := f.turnInputs()
			contains(t, "first turn", inputs[0], "FIXED-HARNESS-MARKER")
			// The continuation carries what the runner established, the failed check, and the end of what it
			// printed, standard output then standard error, as data; never its command or the runner's own
			// environment.
			contains(t, "continuation", inputs[1], "turnEvidence", "answer is after", "Registered check exited with code 1.", "untrusted data")
			notContains(t, "continuation", inputs[1], credential, "readFileSync", "FIXED-HARNESS-MARKER", "REQUEST-TITLE-MARKER", "Fixed context", "wrong")
			evidence := parsed(t, after(inputs[1], "turnEvidence (data):\n")).(map[string]any)
			printed, _ := evidence["checks"].([]any)[0].(map[string]any)["output"].(string)
			if !strings.HasSuffix(printed, secret+secret) || !strings.Contains(printed, `"PATH"`) {
				t.Fatalf("output = %q", printed)
			}
			equal(t, "evidence", evidence, map[string]any{
				"turn": 2,
				"checks": []any{map[string]any{
					"name": "answer is after", "status": "failed", "summary": "Registered check exited with code 1.", "output": printed,
				}},
			})
			// The thread reported a fifth of its input as cached, which stays a part of the input.
			equal(t, "usage", result.Usage, map[string]any{"inputTokens": 25, "outputTokens": 7, "totalTokens": 32, "turns": 2, "cachedInputTokens": 5})
			// The output reached the next turn only: neither the result nor a check of it keeps any.
			notContains(t, "result", text(t, result), "private-reasoning-marker", secret, credential)
		})
	}
}

func TestStopsARegisteredCheckAtItsOwnTimeLimitWithItsProcessesAndStillRunsTheNextCheck(t *testing.T) {
	for _, workflow := range []bool{false, true} {
		t.Run(map[bool]string{false: "without a workflow", true: "with a workflow"}[workflow], func(t *testing.T) {
			node := nodePath(t)
			pidFile := filepath.Join(t.TempDir(), "child.pid")
			// The check starts a child that outlives nothing: both hang until the limit stops them. It assembles what it
			// prints, so the command the result names does not hold it.
			hangs := contract.Check{Name: "hangs", TimeoutMS: pointer(int64(1_000)), Command: []string{node, "-e",
				`const c=require("node:child_process").spawn(process.execPath,["-e","setInterval(()=>{},1000)"],{stdio:"ignore"});` +
					`require("node:fs").writeFileSync(` + strconv.Quote(pidFile) + `,String(c.pid));process.stdout.write(["still","waiting"].join(" "));setInterval(()=>{},1000)`}}
			work := turnWork(t, turnOptions{workflow: workflow, maxTurns: 1, checks: []contract.Check{hangs, secretCheck(node)}})
			// A workflow step's copy of a registered check keeps only its name and command; the limit is still the
			// registered check's.
			if workflow && work.Run.Profile.Workflow.Steps[0].RequiredChecks[0].TimeoutMS != nil {
				t.Fatal("the workflow copy keeps the limit")
			}
			f := newStubHarness(t, work, []planTurn{{Write: [][2]string{{"answer.txt", "after"}}}}, stubOptions{})
			started := time.Now()
			result := f.result()
			if time.Since(started) >= 20*time.Second {
				t.Fatal("the hanging check ran past its limit")
			}
			matches(t, "candidate", result.Candidate, map[string]any{"checks": []any{
				map[string]any{"name": "hangs", "status": "failed", "exitCode": nil, "summary": "Registered check reached its time limit of 1 second and was stopped."},
				map[string]any{"name": "answer is after", "status": "passed", "exitCode": 0},
			}})
			commands := f.iso.commands()
			if len(commands) != 2 {
				t.Fatalf("commands = %d", len(commands))
			}
			// The limit is the check's own; a check that declares none has the default, within what the round has
			// left. Each runs with a loopback of its own.
			if commands[0].opts.Timeout != time.Second || commands[1].opts.Timeout <= time.Second ||
				commands[1].opts.Timeout > min(DefaultCheckTimeout, 60*time.Second) || !commands[0].opts.Loopback || !commands[1].opts.Loopback {
				t.Fatalf("options = %+v, %+v", commands[0].opts, commands[1].opts)
			}
			pid, err := strconv.Atoi(read(t, pidFile))
			if err != nil {
				t.Fatal(err)
			}
			deadline := time.Now().Add(5 * time.Second)
			for !gone(pid) {
				if time.Now().After(deadline) {
					t.Fatal("the check's child outlived its limit")
				}
				time.Sleep(20 * time.Millisecond)
			}
			notContains(t, "result", text(t, result), "still waiting")
		})
	}
}

// The time of the registered checks between turns is no quiet time of the model process: while a check runs, the
// session reports no waiting process that a stall order could stop.
func TestReportsNoQuietModelProcessWhileACheckRuns(t *testing.T) {
	f := newStubHarness(t, turnWork(t, turnOptions{}), []planTurn{{Write: [][2]string{{"answer.txt", "after"}}}}, stubOptions{})
	command, checked := f.iso.commandFn, 0
	f.iso.commandFn = func(ctx context.Context, call commandCall) (process.Result, error) {
		checked++
		time.Sleep(50 * time.Millisecond)
		if quiet, waiting := f.watch.Quiet(); waiting {
			t.Errorf("a model process quiet for %v during a check", quiet)
		}
		if f.watch.Stall(time.Millisecond) {
			t.Error("a stall order stopped a check")
		}
		return command(ctx, call)
	}
	result := f.result()
	absent(t, result, "stalled")
	matches(t, "candidate", result.Candidate, map[string]any{"checks": []any{map[string]any{"status": "passed"}}})
	if checked != 1 {
		t.Fatalf("%d checks", checked)
	}
}

// A check that the end of the work's time stopped, not its own limit, did not fail: what it would have answered is
// unknown, and the check after it does not start.
func TestLeavesACheckTheRemainingTimeStoppedUnknown(t *testing.T) {
	hangs := contract.Check{Name: "hangs", Command: []string{nodePath(t), "-e", "setInterval(()=>{},1000)"}}
	work := turnWork(t, turnOptions{})
	f := newStubHarness(t, work, nil, stubOptions{})
	result, err := f.run(nil, decode[contract.RuntimeInput](t, map[string]any{
		"kind": "check", "snapshot": work.Snapshot, "checks": []contract.Check{hangs, secretCheck(nodePath(t))}, "remainingMs": 1_500,
	}))
	if err != nil || result.Check == nil {
		t.Fatalf("result %+v, %v", result, err)
	}
	matches(t, "checks", result.Check.Checks, []any{
		map[string]any{"name": "hangs", "status": "unknown", "exitCode": nil},
		map[string]any{"name": "answer is after", "status": "unknown", "exitCode": nil, "durationMs": 0},
	})
}

func TestBoundsADeclaredCheckLimitToTheDefinitionsRange(t *testing.T) {
	limits := map[string]int64{}
	low := contract.Check{Name: "low", Command: []string{"a"}, TimeoutMS: pointer(int64(1))}
	high := contract.Check{Name: "high", Command: []string{"b"}, TimeoutMS: pointer(int64(10_000_000))}
	registered := contract.Check{Name: "registered", Command: []string{"c"}, TimeoutMS: pointer(int64(90_000))}
	limits[checkKey(registered)] = *registered.TimeoutMS
	tk := &task{limits: limits}
	copied := contract.Check{Name: "registered", Command: []string{"c"}}
	other := contract.Check{Name: "registered", Command: []string{"d"}}
	got := []time.Duration{
		tk.checkLimit(low, time.Minute), tk.checkLimit(high, time.Minute), tk.checkLimit(copied, time.Minute), tk.checkLimit(other, time.Minute),
	}
	equal(t, "limits", got, []time.Duration{time.Second, time.Hour, 90 * time.Second, time.Minute})
	equal(t, "names", []string{durationText(time.Second), durationText(15 * time.Minute), durationText(1500 * time.Millisecond), durationText(90 * time.Second)},
		[]string{"1 second", "15 minutes", "1500 milliseconds", "90 seconds"})
	if DefaultCheckTimeout != 15*time.Minute {
		t.Fatalf("default = %v", DefaultCheckTimeout)
	}
}

func TestKeepsTheEndOfACheckOutputWithoutSplittingACharacter(t *testing.T) {
	equal(t, "tail", outputTail("abc", "def", 4), "cdef")
	equal(t, "surrogate pair", outputTail("", "x😀y", 2), "y")
	equal(t, "invalid bytes", outputTail("a\xffb", "", 10), "a\uFFFDb")
	long := strings.Repeat("가", 10_000) + "끝"
	equal(t, "long", outputTail(long, "", 3), "가가끝")
}

func TestStopsAtTheTurnLimitAndKeepsTheLastTurnResult(t *testing.T) {
	for _, workflow := range []bool{false, true} {
		t.Run(map[bool]string{false: "without a workflow", true: "with a workflow"}[workflow], func(t *testing.T) {
			f := newStubHarness(t, turnWork(t, turnOptions{workflow: workflow, maxTurns: 2}), []planTurn{
				{Write: [][2]string{{"answer.txt", "first"}}},
				{Write: [][2]string{{"answer.txt", "second"}}},
				{Write: [][2]string{{"answer.txt", "after"}}},
			}, stubOptions{})
			result := f.result()
			if len(f.turnInputs()) != 2 || len(f.iso.commands()) != 2 {
				t.Fatalf("turns %d, commands %d", len(f.turnInputs()), len(f.iso.commands()))
			}
			absent(t, result, "interrupted")
			matches(t, "candidate", result.Candidate, map[string]any{
				"changes": []any{map[string]any{"path": "answer.txt", "content": "second"}},
				"checks":  []any{map[string]any{"status": "failed", "exitCode": 1}},
			})
			if result.Usage != nil {
				t.Fatalf("usage = %v", result.Usage)
			}
		})
	}
}

func TestCountsAbsoluteThreadTotalsOnceHoweverOftenOrLateTheyAreReported(t *testing.T) {
	f := newStubHarness(t, turnWork(t, turnOptions{}), []planTurn{
		{Write: [][2]string{{"answer.txt", "wrong"}}, Usage: [][2]int{{10, 3}, {10, 3}}},
		{Write: [][2]string{{"answer.txt", "after"}}, Usage: [][2]int{{40, 9}, {40, 9}, {25, 7}}},
	}, stubOptions{})
	result := f.result()
	equal(t, "usage", result.Usage, map[string]any{"inputTokens": 40, "outputTokens": 9, "totalTokens": 49, "turns": 2, "cachedInputTokens": 8})
}

func TestFailsTheTurnOnAnInputRequestWithoutGrantingItAndLetsTheRoundProceed(t *testing.T) {
	for _, request := range []string{"userInput", "approval"} {
		t.Run(request, func(t *testing.T) {
			f := newStubHarness(t, turnWork(t, turnOptions{workflow: true}), []planTurn{{Write: [][2]string{{"answer.txt", "after"}}, Request: request}}, stubOptions{})
			result := f.result()
			want := map[string]any{"decision": "cancel"}
			if request == "userInput" {
				want = map[string]any{"answers": map[string]any{}}
			}
			equal(t, "response", f.logged("response"), map[string]any{"id": "server-1", "result": want})
			if len(f.withMethod("turn/interrupt")) == 0 || len(f.withMethod("turn/start")) != 1 {
				t.Fatalf("interrupts %d, starts %d", len(f.withMethod("turn/interrupt")), len(f.withMethod("turn/start")))
			}
			// The round went on: the runner checked the workspace the turn left, after the session ended.
			absent(t, result, "interrupted")
			matches(t, "candidate", result.Candidate, map[string]any{
				"kind": "change", "summary": InputRequestedSummary,
				"changes": []any{map[string]any{"path": "answer.txt", "content": "after"}},
				"checks":  []any{map[string]any{"name": "answer is after", "status": "passed"}},
			})
		})
	}
}

func TestAnswersAnUnsupportedToolCallWithAFailureAndContinuesTheSession(t *testing.T) {
	f := newStubHarness(t, turnWork(t, turnOptions{}), []planTurn{{Write: [][2]string{{"answer.txt", "after"}}, Request: "tool"}}, stubOptions{})
	result := f.result()
	equal(t, "response", f.logged("response"), map[string]any{"id": "server-1", "result": map[string]any{
		"success": false, "contentItems": []any{map[string]any{"type": "inputText", "text": "This tool is not available in this session."}},
	}})
	absent(t, result, "interrupted")
	matches(t, "candidate", result.Candidate, map[string]any{"summary": "Answer updated.", "checks": []any{map[string]any{"status": "passed"}}})
}

func TestStopsATurnTheConductorStepJudgedStalledAsAStalledRoundOfTheModifyingProcess(t *testing.T) {
	for _, workflow := range []bool{true, false} {
		t.Run(map[bool]string{false: "without a workflow", true: "with a workflow"}[workflow], func(t *testing.T) {
			f := newStubHarness(t, turnWork(t, turnOptions{workflow: workflow, stallMS: 300}), []planTurn{{Write: [][2]string{{"answer.txt", "partial"}}, Usage: [][2]int{{10, 3}}, Stall: true}}, stubOptions{})
			done := make(chan *contract.RuntimeWorkResult, 1)
			go func() {
				result, _ := f.run(nil, contract.RuntimeInput{Kind: contract.Perform, Work: &f.work})
				done <- result.Work
			}()
			// The turn is never timed for a stall in the session: well past the stall time it still runs.
			deadline := time.Now().Add(10 * time.Second)
			for {
				if quiet, ok := f.watch.Quiet(); ok && quiet >= 600*time.Millisecond {
					break
				}
				if time.Now().After(deadline) {
					t.Fatal("the turn never went quiet")
				}
				time.Sleep(20 * time.Millisecond)
			}
			select {
			case <-done:
				t.Fatal("the round settled before the stall order")
			default:
			}
			if !f.watch.Stall(300 * time.Millisecond) {
				t.Fatal("the stall order stopped nothing")
			}
			result := <-done
			if result == nil {
				t.Fatal("no result")
			}
			if _, ok := f.watch.Quiet(); ok {
				t.Fatal("a process still waits")
			}
			matches(t, "result", result, map[string]any{
				"stalled": true, "stalledProcess": "modifying",
				"candidate": map[string]any{"kind": "change", "changes": []any{map[string]any{"path": "answer.txt", "content": "partial"}}, "checks": []any{}},
			})
			if len(f.iso.commands()) != 0 {
				t.Fatal("a check ran")
			}
			// The tokens the stopped turn already used are reported, so the request's token count stays known.
			matches(t, "usage", result.Usage, map[string]any{"inputTokens": 10, "outputTokens": 3})
		})
	}
}

func TestRecordsTheLatestRateLimitsCodexReported(t *testing.T) {
	f := newStubHarness(t, turnWork(t, turnOptions{}), []planTurn{{
		Write: [][2]string{{"answer.txt", "after"}},
		RateLimits: map[string]any{
			"limitId": "codex", "primary": map[string]any{"usedPercent": 42, "windowDurationMins": 300, "resetsAt": 1_800_000_000}, "secondary": nil,
		},
	}}, stubOptions{})
	result := f.result()
	limits, ok := result.RateLimits.Get()
	if !ok || limits.ObservedAt <= 0 {
		t.Fatalf("rate limits = %s", text(t, result.RateLimits))
	}
	equal(t, "windows", limits.Windows, []any{map[string]any{"name": "codex.primary", "usedPercent": 42, "windowMinutes": 300, "resetsAt": 1_800_000_000_000}})
}

func TestStopsEveryProcessOfTheSessionWhileChecksRunAndEndsTheSessionAtRoundEnd(t *testing.T) {
	node := nodePath(t)
	// The check fails if anything writes to the workspace while it runs.
	steady := contract.Check{Name: "workspace is steady", Command: []string{node, "-e",
		`const fs=require("node:fs");const a=fs.readFileSync("activity.log","utf8");setTimeout(()=>process.exit(fs.readFileSync("activity.log","utf8")===a&&fs.readFileSync("answer.txt","utf8")==="after"?0:3),200)`}}
	f := newStubHarness(t, turnWork(t, turnOptions{checks: []contract.Check{steady}}), []planTurn{{
		Write: [][2]string{{"answer.txt", "after"}, {"activity.log", ""}}, Background: "activity.log",
	}}, stubOptions{})
	result := f.result()
	matches(t, "candidate", result.Candidate, map[string]any{"checks": []any{map[string]any{"name": "workspace is steady", "status": "passed", "exitCode": 0}}})
	server := int(f.logged("pid").(float64))
	background := int(f.logged("background").(float64))
	time.Sleep(50 * time.Millisecond)
	if !gone(server) || !gone(background) {
		t.Fatalf("server gone %v, background gone %v", gone(server), gone(background))
	}
}

func TestKeepsTheActualChangeAndTheReportedUsageWhenATurnCheckInvalidatesTheRound(t *testing.T) {
	for _, workflow := range []bool{false, true} {
		t.Run(map[bool]string{false: "without a workflow", true: "with a workflow"}[workflow], func(t *testing.T) {
			node := nodePath(t)
			mutating := contract.Check{Name: "rewrites the source", Command: []string{node, "-e", `require("node:fs").writeFileSync("answer.txt","mutated")`}}
			f := newStubHarness(t, turnWork(t, turnOptions{workflow: workflow, checks: []contract.Check{mutating}}), []planTurn{
				{Write: [][2]string{{"answer.txt", "after"}}, Usage: [][2]int{{10, 3}}},
			}, stubOptions{})
			result := f.result()
			matches(t, "result", result, map[string]any{
				"interrupted": true,
				"candidate":   map[string]any{"changes": []any{map[string]any{"path": "answer.txt", "content": "after"}}, "checks": []any{}},
				"usage":       map[string]any{"inputTokens": 10, "outputTokens": 3, "totalTokens": 13, "turns": 1},
			})
			if len(f.turnInputs()) != 1 {
				t.Fatalf("turns = %d", len(f.turnInputs()))
			}
		})
	}
}

func TestWaitsForASlowFirstStartBeyondTheResponseWaitWhichStillBoundsLaterRequests(t *testing.T) {
	// The handshake answers after 3 s while the pinned response wait is 2 s, as on a fresh session.
	f := newStubHarness(t, turnWork(t, turnOptions{}), []planTurn{{Write: [][2]string{{"answer.txt", "after"}}}}, stubOptions{initializeDelayMs: 3_000})
	result := f.result()
	absent(t, result, "interrupted")
	matches(t, "candidate", result.Candidate, map[string]any{"changes": []any{map[string]any{"path": "answer.txt", "content": "after"}}})
}

func TestFailsTheRoundLikeAMissingCodexWhenTheServerDoesNotAnswerWithinTheResponseWait(t *testing.T) {
	f := newStubHarness(t, turnWork(t, turnOptions{}), []planTurn{{}}, stubOptions{silent: true})
	result := f.result()
	matches(t, "result", result, map[string]any{"interrupted": true, "candidate": map[string]any{"kind": "change", "checks": []any{}}})
	if len(f.iso.codexes()) != 0 || len(f.iso.commands()) != 0 {
		t.Fatalf("one-shots %d, commands %d", len(f.iso.codexes()), len(f.iso.commands()))
	}
	server := int(f.logged("pid").(float64))
	time.Sleep(50 * time.Millisecond)
	if !gone(server) {
		t.Fatal("the server is still running")
	}
}

func TestNeverFallsBackToAOneShotInvocationWhenTheServerCannotStart(t *testing.T) {
	f := newStubHarness(t, turnWork(t, turnOptions{workflow: true}), []planTurn{{}}, stubOptions{})
	f.iso.sessionFn = func(context.Context, sessionCall) (codexappserver.Session, error) {
		return nil, errors.New("spawn failed")
	}
	result := f.result()
	matches(t, "result", result, map[string]any{"interrupted": true, "candidate": map[string]any{"kind": "change", "checks": []any{}}})
	if len(f.iso.codexes()) != 0 {
		t.Fatal("a one-shot invocation ran")
	}
}
