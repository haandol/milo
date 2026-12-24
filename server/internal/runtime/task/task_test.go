package task

import (
	"bufio"
	"context"
	"encoding/json"
	"errors"
	"os"
	"path/filepath"
	"slices"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/runtime/watch"
)

const gatewayURL = "http://127.0.0.1:41234/v1"

// newTask returns a task whose worker is the stand-in for scenario, and the log of the messages it receives.
func newTask(t *testing.T, scenario string, workspaceCache string) (*ProcessTask, string) {
	t.Helper()
	executable, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	log := filepath.Join(t.TempDir(), "messages.log")
	return New(Options{
		Model:          "fixture-model",
		Worker:         []string{executable, fakeWorkerArgument, scenario, log},
		WorkspaceCache: workspaceCache,
	}), log
}

// received answers the messages the worker received, in order.
func received(t *testing.T, log string) []map[string]any {
	t.Helper()
	file, err := os.Open(log)
	if errors.Is(err, os.ErrNotExist) {
		return nil
	}
	if err != nil {
		t.Fatal(err)
	}
	defer file.Close()
	var messages []map[string]any
	scanner := bufio.NewScanner(file)
	scanner.Buffer(make([]byte, 1<<20), 1<<26)
	for scanner.Scan() {
		var message map[string]any
		if err := json.Unmarshal(scanner.Bytes(), &message); err != nil {
			t.Fatal(err)
		}
		messages = append(messages, message)
	}
	return messages
}

func types(messages []map[string]any) []string {
	var kinds []string
	for _, message := range messages {
		kinds = append(kinds, message["type"].(string))
	}
	return kinds
}

// recorder holds what the task's hooks were told.
type recorder struct {
	mu      sync.Mutex
	ready   int
	started []int64
	phases  []contract.RuntimeObservationPhase
	watch   *watch.Watch
	began   chan struct{}
}

func newRecorder() *recorder { return &recorder{began: make(chan struct{}, 1)} }

func (r *recorder) hooks() Hooks {
	return Hooks{
		Ready: func(context.Context, contract.RuntimeProbeReadiness) (string, error) {
			r.mu.Lock()
			defer r.mu.Unlock()
			r.ready++
			return gatewayURL, nil
		},
		Started: func(at int64) {
			r.mu.Lock()
			r.started = append(r.started, at)
			r.mu.Unlock()
			select {
			case r.began <- struct{}{}:
			default:
			}
		},
		Phase: func(phase contract.RuntimeObservationPhase) {
			r.mu.Lock()
			defer r.mu.Unlock()
			r.phases = append(r.phases, phase)
		},
		Watch: r.watch,
	}
}

func (r *recorder) counts() (int, int, []contract.RuntimeObservationPhase) {
	r.mu.Lock()
	defer r.mu.Unlock()
	return r.ready, len(r.started), slices.Clone(r.phases)
}

func performInput(remainingMs float64) contract.RuntimeInput {
	return contract.RuntimeInput{Kind: contract.Perform, Work: &contract.RuntimeWorkInput{RemainingMS: remainingMs}}
}

func summary(result *contract.RuntimeResult) string {
	if result.Candidate == nil || result.Candidate.Summary == nil {
		return ""
	}
	return *result.Candidate.Summary
}

func errorCode(outcome Outcome) contract.RuntimeError {
	if outcome.Error == nil {
		return ""
	}
	return *outcome.Error
}

func TestFailsTheNativeProbeBeforeModelKeyAccessWhenNamespaceToolingIsAbsent(t *testing.T) {
	task, log := newTask(t, "tools-absent", "")
	_, err := task.Probe(context.Background())
	var failure *Error
	if !errors.As(err, &failure) || failure.Code != contract.ToolUnavailable {
		t.Fatalf("probe error = %v, want tool_unavailable", err)
	}
	launch := received(t, log)[0]
	if launch["type"] != "launch" || launch["input"] != nil || launch["model"] != "fixture-model" {
		t.Fatalf("probe launch = %v", launch)
	}
	if _, present := launch["input"]; !present {
		t.Fatal("a probe's launch must carry a null input")
	}

	r := newRecorder()
	task, _ = newTask(t, "tools-absent", "")
	outcome := task.Run(context.Background(), performInput(5_000), r.hooks())
	if outcome.Result != nil || errorCode(outcome) != contract.ToolUnavailable || !outcome.Terminated ||
		outcome.ActiveMS != 0 {
		t.Fatalf("outcome = %+v", outcome)
	}
	// The model key is resolved only on readiness, which a failed probe never reports.
	if ready, started, _ := r.counts(); ready != 0 || started != 0 {
		t.Fatalf("ready = %d, started = %d", ready, started)
	}
}

func TestExecutesWorkInAnOwnedProcessWithNoInheritedCloudOrModelCredentials(t *testing.T) {
	if err := contract.Validate("runtimeResult", []byte(workResultJSON)); err != nil {
		t.Fatalf("fixture result: %v", err)
	}
	t.Setenv("AWS_SECRET_ACCESS_KEY", "fixture-never-inherit")
	t.Setenv("OPENAI_API_KEY", "fixture-never-inherit")
	r := newRecorder()
	task, log := newTask(t, "credentials", "")
	outcome := task.Run(context.Background(), performInput(5_000), r.hooks())
	if outcome.Result == nil || outcome.Error != nil || !outcome.Terminated {
		t.Fatalf("outcome = %+v", outcome)
	}
	if summary(outcome.Result) != "Verified candidate." {
		t.Fatalf("result = %+v", outcome.Result)
	}
	if ready, started, _ := r.counts(); ready != 1 || started != 1 {
		t.Fatalf("ready = %d, started = %d", ready, started)
	}
	if outcome.ActiveMS < 20 {
		t.Fatalf("activeMs = %d, want at least the worker's", outcome.ActiveMS)
	}
	messages := received(t, log)
	if got := types(messages); !slices.Equal(got, []string{"launch", "run"}) {
		t.Fatalf("messages = %v", got)
	}
	input := messages[0]["input"].(map[string]any)
	if input["kind"] != "perform" || messages[0]["model"] != "fixture-model" {
		t.Fatalf("launch = %v", messages[0])
	}
	if _, present := messages[0]["workspaceCache"]; present {
		t.Fatal("a task without session storage must not name a workspace cache")
	}
	if _, present := messages[0]["discard"]; present {
		t.Fatal("a round's launch must not carry a discard hook")
	}
	if messages[1]["baseUrl"] != gatewayURL {
		t.Fatalf("run = %v", messages[1])
	}
}

func TestForwardsAChildStepReportAfterStartAndRefusesOneBeforeIt(t *testing.T) {
	r := newRecorder()
	task, _ := newTask(t, "reported", "")
	outcome := task.Run(context.Background(), performInput(5_000), r.hooks())
	if outcome.Result == nil || outcome.Error != nil || !outcome.Terminated {
		t.Fatalf("reported outcome = %+v", outcome)
	}
	if _, _, phases := r.counts(); !slices.Equal(phases, []contract.RuntimeObservationPhase{contract.RuntimeObservationPhaseEvaluating}) {
		t.Fatalf("phases = %v", phases)
	}

	r = newRecorder()
	task, _ = newTask(t, "early", "")
	outcome = task.Run(context.Background(), performInput(5_000), r.hooks())
	// A protocol violation makes the child's later result untrusted: it is never a success.
	if outcome.Result != nil || errorCode(outcome) != contract.RuntimeErrorOutcomeUnknown || outcome.Terminated {
		t.Fatalf("early outcome = %+v", outcome)
	}
	if _, _, phases := r.counts(); len(phases) != 0 {
		t.Fatalf("phases after a violation = %v", phases)
	}
}

func TestMirrorsTheChildsQuietModelProcessAndSendsAStallOrderOnlyOnceItIsThatQuiet(t *testing.T) {
	var offset atomic.Int64
	base := time.Now()
	r := newRecorder()
	r.watch = watch.New(nil, func() time.Time { return base.Add(time.Duration(offset.Load())) })
	task, log := newTask(t, "quiet", "")
	done := make(chan Outcome, 1)
	go func() { done <- task.Run(context.Background(), performInput(5_000), r.hooks()) }()
	deadline := time.Now().Add(10 * time.Second)
	for {
		if _, waiting := r.watch.Quiet(); waiting {
			break
		}
		if time.Now().After(deadline) {
			t.Fatal("the child's waiting model process was never mirrored")
		}
		time.Sleep(10 * time.Millisecond)
	}
	// Too soon: nothing reaches the child, which keeps running.
	if r.watch.Stall(60 * time.Second) {
		t.Fatal("a stall order below the quiet time stopped the process")
	}
	time.Sleep(200 * time.Millisecond)
	select {
	case outcome := <-done:
		t.Fatalf("the round ended before a stall: %+v", outcome)
	default:
	}
	offset.Add(int64(60 * time.Second))
	if !r.watch.Stall(60 * time.Second) {
		t.Fatal("a stall order at the quiet time did not reach the child")
	}
	outcome := <-done
	if outcome.Result == nil || outcome.Error != nil || !outcome.Terminated {
		t.Fatalf("outcome = %+v", outcome)
	}
	if outcome.Result.Stalled == nil || !*outcome.Result.Stalled ||
		summary(outcome.Result) != "stalled after 60000" {
		t.Fatalf("result = %+v", outcome.Result)
	}
	if _, waiting := r.watch.Quiet(); waiting {
		t.Fatal("the mirrored wait outlived the child's")
	}
	stalls := 0
	for _, message := range received(t, log) {
		if message["type"] == "stall" {
			stalls++
			if message["quietMs"] != float64(60_000) {
				t.Fatalf("stall = %v", message)
			}
		}
	}
	if stalls != 1 {
		t.Fatalf("stall orders sent = %d", stalls)
	}
}

func TestTreatsAChildResultWithoutANormalExitAsUnknownRatherThanConfirmedCleanup(t *testing.T) {
	for _, scenario := range []string{"exit-without-start", "exit-after-start"} {
		t.Run(scenario, func(t *testing.T) {
			task, _ := newTask(t, scenario, "")
			outcome := task.Run(context.Background(), performInput(5_000), newRecorder().hooks())
			if outcome.Result != nil || errorCode(outcome) != contract.RuntimeErrorOutcomeUnknown || outcome.Terminated {
				t.Fatalf("outcome = %+v", outcome)
			}
		})
	}
}

func TestAppliesTheSuppliedDeadlineAfterActualChildStartAndPreservesInterruptedOutput(t *testing.T) {
	task, log := newTask(t, "deadline", "")
	outcome := task.Run(context.Background(), performInput(50), newRecorder().hooks())
	if errorCode(outcome) != contract.RuntimeErrorBudgetExhausted || !outcome.Terminated {
		t.Fatalf("outcome = %+v", outcome)
	}
	if outcome.ActiveMS < 50 {
		t.Fatalf("activeMs = %d", outcome.ActiveMS)
	}
	if outcome.Result == nil || outcome.Result.Interrupted == nil || !*outcome.Result.Interrupted {
		t.Fatalf("result = %+v", outcome.Result)
	}
	if got := types(received(t, log)); !slices.Equal(got, []string{"launch", "run", "cancel"}) {
		t.Fatalf("messages = %v", got)
	}
}

func TestReportsUnknownWhenATaskIgnoresCancellation(t *testing.T) {
	r := newRecorder()
	task, log := newTask(t, "ignoring", "")
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	done := make(chan Outcome, 1)
	go func() { done <- task.Run(ctx, performInput(60_000), r.hooks()) }()
	select {
	case <-r.began:
	case <-time.After(10 * time.Second):
		t.Fatal("the work never started")
	}
	started := time.Now()
	cancel()
	outcome := <-done
	if outcome.Result != nil || errorCode(outcome) != contract.RuntimeErrorOutcomeUnknown || outcome.Terminated {
		t.Fatalf("outcome = %+v", outcome)
	}
	if elapsed := time.Since(started); elapsed >= 30*time.Second {
		t.Fatalf("an ignoring task took %v to settle", elapsed)
	}
	if got := types(received(t, log)); !slices.Equal(got, []string{"launch", "run", "cancel"}) {
		t.Fatalf("messages = %v", got)
	}
}

func TestProbeAnswersTheWorkersReadinessWithoutStartingWork(t *testing.T) {
	task, log := newTask(t, "probed", "")
	readiness, err := task.Probe(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	if !readiness.Runtime || readiness.Codex == nil || *readiness.Codex != contract.CodexVersion ||
		readiness.AdrWriter == nil || *readiness.AdrWriter != contract.ToolVersion {
		t.Fatalf("readiness = %+v", readiness)
	}
	if got := types(received(t, log)); !slices.Equal(got, []string{"launch"}) {
		t.Fatalf("messages = %v", got)
	}
}

func TestRefusesAnAlreadyCancelledRoundWithoutAWorker(t *testing.T) {
	task, log := newTask(t, "credentials", "")
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	outcome := task.Run(ctx, performInput(5_000), newRecorder().hooks())
	if errorCode(outcome) != contract.RuntimeErrorCancelled || !outcome.Terminated || outcome.Result != nil {
		t.Fatalf("outcome = %+v", outcome)
	}
	if messages := received(t, log); messages != nil {
		t.Fatalf("a worker ran: %v", messages)
	}
}

func TestReportsAWorkerThatCannotStartAsUnavailable(t *testing.T) {
	task := New(Options{Model: "fixture-model", Worker: []string{filepath.Join(t.TempDir(), "missing-worker")}})
	outcome := task.Run(context.Background(), performInput(5_000), newRecorder().hooks())
	if errorCode(outcome) != contract.ToolUnavailable || !outcome.Terminated || outcome.Result != nil {
		t.Fatalf("outcome = %+v", outcome)
	}
}

func TestDiscardRemovesTheCachedWorkspaceWithItsHookOnlyWithSessionStorage(t *testing.T) {
	hook := &contract.DiscardHook{Script: "docker compose down", TimeoutMS: 30_000}
	task, log := newTask(t, "discard", "/sessions/workspace")
	discarded, err := task.Discard(context.Background(), hook)
	if err != nil {
		t.Fatal(err)
	}
	want := contract.HookResult{Hook: contract.BeforeRemove, Status: contract.HookResultStatusPassed, DurationMS: 3, Output: "stopped"}
	if !discarded.Discarded || discarded.Hook == nil || *discarded.Hook != want {
		t.Fatalf("discard = %+v", discarded)
	}
	launch := received(t, log)[0]
	if launch["input"] != nil || launch["workspaceCache"] != "/sessions/workspace" {
		t.Fatalf("launch = %v", launch)
	}
	if hook, _ := launch["discard"].(map[string]any); hook["script"] != "docker compose down" {
		t.Fatalf("launch hook = %v", launch["discard"])
	}

	// Without a hook the removal still names one, as null.
	task, log = newTask(t, "discard", "/sessions/workspace")
	if _, err := task.Discard(context.Background(), nil); err != nil {
		t.Fatal(err)
	}
	if hook, present := received(t, log)[0]["discard"]; !present || hook != nil {
		t.Fatalf("launch hook = %v, %v", hook, present)
	}

	// No session storage: nothing to remove and no worker.
	task, log = newTask(t, "discard", "")
	discarded, err = task.Discard(context.Background(), hook)
	if err != nil || discarded.Discarded || discarded.Hook != nil {
		t.Fatalf("discard = %+v, %v", discarded, err)
	}
	if messages := received(t, log); messages != nil {
		t.Fatalf("a worker ran: %v", messages)
	}

	// The answer holds only once the worker ended normally.
	task, _ = newTask(t, "discard-exit", "/sessions/workspace")
	_, err = task.Discard(context.Background(), hook)
	var failure *Error
	if !errors.As(err, &failure) || failure.Code != contract.RuntimeErrorOutcomeUnknown {
		t.Fatalf("discard error = %v", err)
	}

	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	task, _ = newTask(t, "discard", "/sessions/workspace")
	if _, err := task.Discard(ctx, hook); !errors.As(err, &failure) || failure.Code != contract.RuntimeErrorCancelled {
		t.Fatalf("cancelled discard error = %v", err)
	}
}

func TestDiscardDeadlineCoversProbeToolsHookAndTermination(t *testing.T) {
	if got := discardDeadline(nil); got != 90*time.Second {
		t.Fatalf("no hook = %v", got)
	}
	if got := discardDeadline(&contract.DiscardHook{TimeoutMS: 30_000}); got != 120*time.Second {
		t.Fatalf("hook = %v", got)
	}
	tools := &contract.DiscardHook{TimeoutMS: 30_000, Tools: contract.Record[string]{}}
	if got := discardDeadline(tools); got != 150*time.Second {
		t.Fatalf("hook with tools = %v", got)
	}
}

func TestRefusesMalformedOrUnexpectedWorkerMessages(t *testing.T) {
	valid := []string{
		`{"type":"boot"}`,
		`{"type":"ready","readiness":` + readyJSON + `}`,
		`{"type":"started","at":0}`,
		`{"type":"phase","phase":"planning"}`,
		`{"type":"model","event":"output"}`,
		`{"type":"completed","outcome":{"result":null,"error":null,"terminated":false,"activeMs":0}}`,
		`{"type":"completed","outcome":{"result":` + workResultJSON + `,"error":"cancelled","terminated":true,"activeMs":3}}`,
		`{"type":"probed","readiness":{"runtime":false,"codex":null,"adrWriter":null,"ontologyWriter":null,"modelConfigured":false}}`,
		`{"type":"discarded","discarded":false,"hook":null}`,
	}
	for _, line := range valid {
		if _, _, err := parseMessage([]byte(line)); err != nil {
			t.Errorf("%s: %v", line, err)
		}
	}
	invalid := []string{
		`null`, `5`, `"boot"`, `{}`, `{"type":"launch"}`, `not json`,
		`{"type":"boot","extra":1}`,
		`{"type":"ready","readiness":{"runtime":true}}`,
		`{"type":"ready","readiness":{"runtime":true,"codex":"x","adrWriter":"x","ontologyWriter":"x","modelConfigured":false,"key":"x"}}`,
		`{"type":"ready","readiness":{"runtime":null,"codex":"x","adrWriter":"x","ontologyWriter":"x","modelConfigured":false}}`,
		`{"type":"started","at":-1}`, `{"type":"started","at":1.5}`, `{"type":"started"}`,
		`{"type":"phase","phase":"deploying"}`,
		`{"type":"model","event":"stalled"}`,
		`{"type":"completed","outcome":{"result":null,"error":null,"terminated":true}}`,
		`{"type":"completed","outcome":{"result":null,"error":"leaked provider detail","terminated":true,"activeMs":0}}`,
		`{"type":"completed","outcome":{"result":{"unknown":true},"error":null,"terminated":true,"activeMs":0}}`,
		`{"type":"completed","outcome":{"result":null,"error":null,"terminated":true,"activeMs":9007199254740992}}`,
		`{"type":"discarded","discarded":true}`,
		`{"type":"discarded","discarded":true,"hook":{"hook":"beforeRemove"}}`,
	}
	for _, line := range invalid {
		if _, _, err := parseMessage([]byte(line)); err == nil {
			t.Errorf("%s was accepted", line)
		}
	}
	// Node's own channel messages never reach the task.
	if _, internal, err := parseMessage([]byte(`{"cmd":"NODE_HANDLE_ACK"}`)); err != nil || !internal {
		t.Fatalf("internal = %v, %v", internal, err)
	}
}
