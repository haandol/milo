package codexappserver

import (
	"context"
	"encoding/json"
	"errors"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"sync"
	"syscall"
	"testing"
	"time"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/runtime/watch"
)

var outputSchema = map[string]any{"type": "object", "properties": map[string]any{"kind": map[string]any{"type": "string"}}}

// turns records what AfterTurn was handed.
type turns struct {
	mu    sync.Mutex
	calls []Turn
}

func (r *turns) record(turn Turn) {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.calls = append(r.calls, turn)
}

func (r *turns) all() []Turn {
	r.mu.Lock()
	defer r.mu.Unlock()
	return append([]Turn(nil), r.calls...)
}

func options(f *fixture, afterTurn func(ctx context.Context, turn Turn) (string, bool, error)) Options {
	return Options{
		Open:         f.open,
		Prompt:       "FIRST-PROMPT-MARKER",
		OutputSchema: outputSchema,
		MaxTurns:     20,
		Watch:        watch.New(nil, nil),
		ReadTimeout:  2 * time.Second,
		Deadline:     time.Now().Add(60 * time.Second),
		AfterTurn:    afterTurn,
	}
}

func answerText(t *testing.T, value any) string {
	t.Helper()
	data, err := json.Marshal(value)
	if err != nil {
		t.Fatal(err)
	}
	return string(data)
}

// usage is a session's usage after the fake thread's reports, which name a fifth of the input as cached input.
func usage(input, output, total, turns int64) *contract.RuntimeWorkResultUsage {
	cached := input / 5
	return &contract.RuntimeWorkResultUsage{InputTokens: input, OutputTokens: output, TotalTokens: &total, Turns: &turns,
		CachedInputTokens: &cached}
}

func code(result Conversation) any {
	if result.Code == nil {
		return nil
	}
	return *result.Code
}

func readFile(t *testing.T, path string) string {
	t.Helper()
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	return string(data)
}

func gone(pid int) bool { return errors.Is(syscall.Kill(pid, 0), syscall.ESRCH) }

func pidOf(t *testing.T, value any) int {
	t.Helper()
	number, ok := value.(float64)
	if !ok {
		t.Fatalf("no pid: %v", value)
	}
	return int(number)
}

func TestContinuesTheSameThreadWithTheInputAfterTurnReturns(t *testing.T) {
	first := map[string]any{"kind": "change", "summary": "first"}
	second := map[string]any{"kind": "change", "summary": "second"}
	f := newFixture(t, []planTurn{
		{Write: [][2]string{{"answer.txt", "wrong"}}, Usage: [][2]int64{{10, 3}}, Answer: first},
		{Write: [][2]string{{"answer.txt", "after"}}, Usage: [][2]int64{{25, 7}}, Answer: second},
	}, fixtureOptions{})
	seen := &turns{}
	var left []string
	result, err := Converse(context.Background(), options(f, func(_ context.Context, turn Turn) (string, bool, error) {
		seen.record(turn)
		// The checks see the tree the turn left.
		left = append(left, readFile(t, filepath.Join(f.workspace, "answer.txt")))
		if turn.Number == 1 {
			return "CONTINUATION-MARKER", true, nil
		}
		return "", false, nil
	}))
	if err != nil {
		t.Fatal(err)
	}
	// One session, one thread, two turns; the callback ran once after each turn.
	if f.opened != 1 {
		t.Fatalf("opened %d sessions", f.opened)
	}
	if got := f.withMethod("initialize"); len(got) != 1 || !reflect.DeepEqual(got[0]["params"], map[string]any{
		"clientInfo":   map[string]any{"name": "milo-runner", "title": nil, "version": "1"},
		"capabilities": map[string]any{"experimentalApi": false},
	}) {
		t.Fatalf("initialize: %v", got)
	}
	if got := f.withMethod("initialized"); len(got) != 1 || got[0]["params"] != nil || got[0]["id"] != nil {
		t.Fatalf("initialized: %v", got)
	}
	threads := f.withMethod("thread/start")
	if len(threads) != 1 {
		t.Fatalf("thread/start sent %d times", len(threads))
	}
	if want := map[string]any{"cwd": "/workspace", "ephemeral": true, "approvalPolicy": "never"}; !reflect.DeepEqual(threads[0]["params"], want) {
		t.Fatalf("thread/start params %v", threads[0]["params"])
	}
	starts := f.withMethod("turn/start")
	if len(starts) != 2 {
		t.Fatalf("turn/start sent %d times", len(starts))
	}
	for _, start := range starts {
		params := start["params"].(map[string]any)
		if params["threadId"] != "thread-1" {
			t.Fatalf("turn on thread %v", params["threadId"])
		}
		if !reflect.DeepEqual(params["outputSchema"], outputSchema) {
			t.Fatalf("output schema %v", params["outputSchema"])
		}
		input := params["input"].([]any)[0].(map[string]any)
		if input["type"] != "text" || !reflect.DeepEqual(input["text_elements"], []any{}) {
			t.Fatalf("input %v", input)
		}
	}
	if got := f.turnInputs(); !reflect.DeepEqual(got, []string{"FIRST-PROMPT-MARKER", "CONTINUATION-MARKER"}) {
		t.Fatalf("turn inputs %q", got)
	}
	if want := []Turn{{Number: 1, Text: answerText(t, first)}, {Number: 2, Text: answerText(t, second)}}; !reflect.DeepEqual(seen.all(), want) {
		t.Fatalf("turns %+v", seen.all())
	}
	if !reflect.DeepEqual(left, []string{"wrong", "after"}) {
		t.Fatalf("checked trees %q", left)
	}
	if !reflect.DeepEqual(result.Usage, usage(25, 7, 32, 2)) {
		t.Fatalf("usage %+v", result.Usage)
	}
	if result.Text != answerText(t, second) || result.Turns != 2 || !result.Reviewed || result.InputRequested {
		t.Fatalf("conversation %+v", result)
	}
	if code(result) != 0 || !result.Terminated || result.Stdout != "" || result.Stderr != "" {
		t.Fatalf("process result %+v", result.Result)
	}
	if strings.Contains(answerText(t, result), "private-reasoning-marker") {
		t.Fatal("the conversation kept reasoning")
	}
}

func TestStopsAtTheTurnLimitAndKeepsTheLastTurnResult(t *testing.T) {
	answers := []map[string]any{{"summary": "first"}, {"summary": "second"}, {"summary": "after"}}
	f := newFixture(t, []planTurn{
		{Write: [][2]string{{"answer.txt", "first"}}, Answer: answers[0]},
		{Write: [][2]string{{"answer.txt", "second"}}, Answer: answers[1]},
		{Write: [][2]string{{"answer.txt", "after"}}, Answer: answers[2]},
	}, fixtureOptions{})
	seen := &turns{}
	opts := options(f, func(_ context.Context, turn Turn) (string, bool, error) {
		seen.record(turn)
		return "again", true, nil
	})
	opts.MaxTurns = 2
	result, err := Converse(context.Background(), opts)
	if err != nil {
		t.Fatal(err)
	}
	if got := f.turnInputs(); len(got) != 2 {
		t.Fatalf("%d turns started", len(got))
	}
	if want := []Turn{{Number: 1, Text: answerText(t, answers[0])}, {Number: 2, Text: answerText(t, answers[1]), Last: true}}; !reflect.DeepEqual(seen.all(), want) {
		t.Fatalf("turns %+v", seen.all())
	}
	if result.Text != answerText(t, answers[1]) || readFile(t, filepath.Join(f.workspace, "answer.txt")) != "second" {
		t.Fatalf("kept %q", result.Text)
	}
	if result.Usage != nil {
		t.Fatalf("usage %+v", result.Usage)
	}
	if code(result) != 0 || !result.Reviewed || result.Turns != 2 {
		t.Fatalf("conversation %+v", result)
	}
}

func TestCountsAbsoluteThreadTotalsOnceHoweverOftenOrLateTheyAreReported(t *testing.T) {
	f := newFixture(t, []planTurn{
		{Write: [][2]string{{"answer.txt", "wrong"}}, Usage: [][2]int64{{10, 3}, {10, 3}}},
		{Write: [][2]string{{"answer.txt", "after"}}, Usage: [][2]int64{{40, 9}, {40, 9}, {25, 7}}},
	}, fixtureOptions{})
	result, err := Converse(context.Background(), options(f, func(_ context.Context, turn Turn) (string, bool, error) {
		return "continue", turn.Number == 1, nil
	}))
	if err != nil {
		t.Fatal(err)
	}
	if !reflect.DeepEqual(result.Usage, usage(40, 9, 49, 2)) {
		t.Fatalf("usage %+v", result.Usage)
	}
}

func TestRefusesAnInputRequestWithoutGrantingItAndEndsTheSession(t *testing.T) {
	for _, request := range []string{"userInput", "approval"} {
		t.Run(request, func(t *testing.T) {
			f := newFixture(t, []planTurn{{Write: [][2]string{{"answer.txt", "after"}}, Request: request}}, fixtureOptions{})
			seen := &turns{}
			result, err := Converse(context.Background(), options(f, func(_ context.Context, turn Turn) (string, bool, error) {
				seen.record(turn)
				return "", false, nil
			}))
			if err != nil {
				t.Fatal(err)
			}
			want := map[string]any{"id": "server-1", "result": map[string]any{"decision": "cancel"}}
			if request == "userInput" {
				want["result"] = map[string]any{"answers": map[string]any{}}
			}
			if got := f.logged("response"); !reflect.DeepEqual(got, want) {
				t.Fatalf("response %v", got)
			}
			if len(f.withMethod("turn/interrupt")) == 0 {
				t.Fatal("the turn was not interrupted")
			}
			if got := f.withMethod("turn/start"); len(got) != 1 {
				t.Fatalf("%d turns started", len(got))
			}
			// The caller checks the workspace the turn left after the session ended; no check ran beside it.
			if len(seen.all()) != 0 {
				t.Fatalf("checks ran after %+v", seen.all())
			}
			if !result.InputRequested || result.Reviewed || code(result) != 0 || !result.Terminated {
				t.Fatalf("conversation %+v", result)
			}
			if readFile(t, filepath.Join(f.workspace, "answer.txt")) != "after" {
				t.Fatal("the turn's change is gone")
			}
		})
	}
}

func TestAnswersAnUnsupportedToolCallWithAFailureAndContinuesTheSession(t *testing.T) {
	f := newFixture(t, []planTurn{{Write: [][2]string{{"answer.txt", "after"}}, Request: "tool"}}, fixtureOptions{})
	seen := &turns{}
	result, err := Converse(context.Background(), options(f, func(_ context.Context, turn Turn) (string, bool, error) {
		seen.record(turn)
		return "", false, nil
	}))
	if err != nil {
		t.Fatal(err)
	}
	want := map[string]any{"id": "server-1", "result": map[string]any{
		"success":      false,
		"contentItems": []any{map[string]any{"type": "inputText", "text": "This tool is not available in this session."}},
	}}
	if got := f.logged("response"); !reflect.DeepEqual(got, want) {
		t.Fatalf("response %v", got)
	}
	if len(seen.all()) != 1 || result.InputRequested || result.Text != answerText(t, change) || code(result) != 0 {
		t.Fatalf("conversation %+v after %+v", result, seen.all())
	}
}

func TestStopsATurnTheConductorStepJudgedStalled(t *testing.T) {
	f := newFixture(t, []planTurn{{Write: [][2]string{{"answer.txt", "partial"}}, Stall: true}}, fixtureOptions{})
	seen := &turns{}
	opts := options(f, func(_ context.Context, turn Turn) (string, bool, error) {
		seen.record(turn)
		return "", false, nil
	})
	type outcome struct {
		result Conversation
		err    error
	}
	settled := make(chan outcome, 1)
	go func() {
		result, err := Converse(context.Background(), opts)
		settled <- outcome{result, err}
	}()
	// The turn is never timed for a stall in the session: well past the stall time it still runs.
	waitUntil := time.Now().Add(10 * time.Second)
	for {
		if quiet, waiting := opts.Watch.Quiet(); waiting && quiet >= 600*time.Millisecond {
			break
		}
		if time.Now().After(waitUntil) {
			t.Fatal("the turn never went quiet")
		}
		time.Sleep(20 * time.Millisecond)
	}
	select {
	case <-settled:
		t.Fatal("the session ended before the stall order")
	default:
	}
	if !opts.Watch.Stall(300 * time.Millisecond) {
		t.Fatal("the stall order was refused")
	}
	got := <-settled
	if got.err != nil {
		t.Fatal(got.err)
	}
	if _, waiting := opts.Watch.Quiet(); waiting {
		t.Fatal("the stalled turn is still watched")
	}
	if !got.result.Stalled || len(seen.all()) != 0 || code(got.result) == 0 || !got.result.Terminated {
		t.Fatalf("conversation %+v", got.result)
	}
	if readFile(t, filepath.Join(f.workspace, "answer.txt")) != "partial" {
		t.Fatal("the turn's change is gone")
	}
}

func TestRecordsTheLatestRateLimitsCodexReported(t *testing.T) {
	f := newFixture(t, []planTurn{{
		Write: [][2]string{{"answer.txt", "after"}},
		RateLimits: map[string]any{
			"limitId":   "codex",
			"primary":   map[string]any{"usedPercent": 42, "windowDurationMins": 300, "resetsAt": 1_800_000_000},
			"secondary": nil,
		},
	}}, fixtureOptions{})
	observed := time.UnixMilli(1_790_000_000_123)
	opts := options(f, func(context.Context, Turn) (string, bool, error) { return "", false, nil })
	opts.Now = func() time.Time { return observed }
	result, err := Converse(context.Background(), opts)
	if err != nil {
		t.Fatal(err)
	}
	used, resets := 42.0, int64(1_800_000_000_000)
	minutes := int64(300)
	want := &contract.RuntimeWorkResultRateLimits{
		ObservedAt: observed.UnixMilli(),
		Windows:    []contract.RuntimeWorkResultRateLimitsWindow{{Name: "codex.primary", UsedPercent: &used, WindowMinutes: &minutes, ResetsAt: &resets}},
	}
	if !reflect.DeepEqual(result.RateLimits, want) {
		t.Fatalf("rate limits %s", answerText(t, result.RateLimits))
	}
}

func TestStopsEveryProcessOfTheSessionWhileChecksRunAndEndsTheSessionAfter(t *testing.T) {
	f := newFixture(t, []planTurn{{
		Write:      [][2]string{{"answer.txt", "after"}, {"activity.log", ""}},
		Background: "activity.log",
	}}, fixtureOptions{})
	steady := false
	result, err := Converse(context.Background(), options(f, func(context.Context, Turn) (string, bool, error) {
		// The check fails if anything writes to the workspace while it runs.
		before := readFile(t, filepath.Join(f.workspace, "activity.log"))
		time.Sleep(200 * time.Millisecond)
		steady = readFile(t, filepath.Join(f.workspace, "activity.log")) == before &&
			readFile(t, filepath.Join(f.workspace, "answer.txt")) == "after"
		return "", false, nil
	}))
	if err != nil {
		t.Fatal(err)
	}
	if !steady || !result.Reviewed || !result.Terminated {
		t.Fatalf("steady %v, conversation %+v", steady, result)
	}
	server := pidOf(t, f.logged("pid"))
	background := pidOf(t, f.logged("background"))
	time.Sleep(50 * time.Millisecond)
	if !gone(server) || !gone(background) {
		t.Fatalf("server gone %v, background gone %v", gone(server), gone(background))
	}
}

func TestKeepsTheReportedUsageWhenTheCheckAfterATurnFails(t *testing.T) {
	f := newFixture(t, []planTurn{{Write: [][2]string{{"answer.txt", "after"}}, Usage: [][2]int64{{10, 3}}}}, fixtureOptions{})
	invalidated := &Error{Code: contract.InvalidInput}
	var reported *contract.RuntimeWorkResultUsage
	var mu sync.Mutex
	opts := options(f, func(context.Context, Turn) (string, bool, error) { return "", false, invalidated })
	opts.OnUsage = func(usage *contract.RuntimeWorkResultUsage) {
		mu.Lock()
		defer mu.Unlock()
		reported = usage
	}
	_, err := Converse(context.Background(), opts)
	if !errors.Is(err, invalidated) {
		t.Fatalf("error %v", err)
	}
	mu.Lock()
	defer mu.Unlock()
	if !reflect.DeepEqual(reported, usage(10, 3, 13, 1)) {
		t.Fatalf("reported %+v", reported)
	}
	if got := f.turnInputs(); len(got) != 1 {
		t.Fatalf("%d turns started", len(got))
	}
	if readFile(t, filepath.Join(f.workspace, "answer.txt")) != "after" {
		t.Fatal("the turn's change is gone")
	}
}

func TestWaitsForASlowFirstStartBeyondTheResponseWait(t *testing.T) {
	// The handshake answers after 3 s while the response wait is 2 s, as on a fresh session; it may take 30.
	if StartupTimeout != 30*time.Second {
		t.Fatalf("startup wait %v", StartupTimeout)
	}
	f := newFixture(t, []planTurn{{Write: [][2]string{{"answer.txt", "after"}}}}, fixtureOptions{initializeDelayMs: 3_000})
	result, err := Converse(context.Background(), options(f, func(context.Context, Turn) (string, bool, error) { return "", false, nil }))
	if err != nil {
		t.Fatal(err)
	}
	if code(result) != 0 || result.Text != answerText(t, change) || readFile(t, filepath.Join(f.workspace, "answer.txt")) != "after" {
		t.Fatalf("conversation %+v", result)
	}
}

func TestFailsWhenTheServerDoesNotAnswerWithinTheResponseWait(t *testing.T) {
	f := newFixture(t, []planTurn{{}}, fixtureOptions{silent: true})
	seen := &turns{}
	_, err := Converse(context.Background(), options(f, func(_ context.Context, turn Turn) (string, bool, error) {
		seen.record(turn)
		return "", false, nil
	}))
	var failure *Error
	if !errors.As(err, &failure) || failure.Code != contract.ToolUnavailable {
		t.Fatalf("error %v", err)
	}
	if len(seen.all()) != 0 {
		t.Fatal("checks ran without a completed turn")
	}
	server := pidOf(t, f.logged("pid"))
	time.Sleep(50 * time.Millisecond)
	if !gone(server) {
		t.Fatal("the server outlived the conversation")
	}
}

func TestReturnsTheOpenersErrorWhenTheServerCannotStart(t *testing.T) {
	refused := errors.New("spawn failed")
	called := false
	_, err := Converse(context.Background(), Options{
		Open:        func(context.Context, func([]byte)) (Session, error) { return nil, refused },
		Prompt:      "prompt",
		MaxTurns:    20,
		ReadTimeout: 2 * time.Second,
		Deadline:    time.Now().Add(time.Minute),
		AfterTurn: func(context.Context, Turn) (string, bool, error) {
			called = true
			return "", false, nil
		},
	})
	if !errors.Is(err, refused) || called {
		t.Fatalf("error %v, checks ran %v", err, called)
	}
}

func TestProbeReadiesAServerThatInitializesAndStartsAThread(t *testing.T) {
	f := newFixture(t, []planTurn{{}}, fixtureOptions{})
	probe, err := ProbeAppServer(context.Background(), f.open, 45*time.Second)
	if err != nil {
		t.Fatal(err)
	}
	if !probe.Ready || probe.Step != "" || !probe.Terminated || f.opened != 1 {
		t.Fatalf("probe %+v", probe)
	}
	var methods []any
	for _, message := range f.received() {
		methods = append(methods, message["method"])
	}
	if want := []any{"initialize", "initialized", "thread/start"}; !reflect.DeepEqual(methods, want) {
		t.Fatalf("methods %v", methods)
	}
	if want := map[string]any{"cwd": "/workspace", "ephemeral": true, "approvalPolicy": "never"}; !reflect.DeepEqual(f.withMethod("thread/start")[0]["params"], want) {
		t.Fatal("the probe's thread is not ephemeral in the workspace")
	}
}

func TestProbeNamesTheInitializeStepAndHowTheServerEndedNeverItsOutput(t *testing.T) {
	// The app-server ends at once, printing a secret-looking line, before answering the handshake.
	open := func(ctx context.Context, onStdout func([]byte)) (Session, error) {
		return startSelf(ctx, t.TempDir(), map[string]string{fakeExitVariable: "1"}, onStdout)
	}
	probe, err := ProbeAppServer(context.Background(), open, 45*time.Second)
	if err != nil {
		t.Fatal(err)
	}
	if probe.Ready || probe.Step != contract.AppServerInitialize || probe.Code == nil || *probe.Code != 3 || probe.TimedOut {
		t.Fatalf("probe %+v", probe)
	}
	if strings.Contains(answerText(t, probe), "secret-value") {
		t.Fatal("the probe kept the server's output")
	}
}

func TestStartsNoTurnPastTheDeadline(t *testing.T) {
	f := newFixture(t, []planTurn{{Write: [][2]string{{"answer.txt", "after"}}}}, fixtureOptions{})
	opts := options(f, nil)
	opts.Deadline = time.Now().Add(2 * time.Second)
	opts.AfterTurn = func(context.Context, Turn) (string, bool, error) {
		time.Sleep(time.Until(opts.Deadline) + 50*time.Millisecond)
		return "again", true, nil
	}
	result, err := Converse(context.Background(), opts)
	if err != nil {
		t.Fatal(err)
	}
	// The session did not end on purpose: the next turn was due when the deadline passed.
	if !result.TimedOut || result.Turns != 1 || result.Reviewed || code(result) != 1 || len(f.turnInputs()) != 1 {
		t.Fatalf("conversation %+v", result)
	}
}

func TestCancellationEndsATurnInProgress(t *testing.T) {
	f := newFixture(t, []planTurn{{Stall: true}}, fixtureOptions{})
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	opts := options(f, func(context.Context, Turn) (string, bool, error) { return "", false, nil })
	time.AfterFunc(500*time.Millisecond, cancel)
	result, err := Converse(ctx, opts)
	if err != nil {
		t.Fatal(err)
	}
	if !result.Aborted || result.Stalled || code(result) == 0 || !result.Terminated {
		t.Fatalf("conversation %+v", result)
	}
}

func TestEndsTheSessionOnAMessageBeyondTheBound(t *testing.T) {
	f := newFixture(t, []planTurn{{Flood: true}}, fixtureOptions{})
	result, err := Converse(context.Background(), options(f, func(context.Context, Turn) (string, bool, error) { return "", false, nil }))
	if err != nil {
		t.Fatal(err)
	}
	if !result.Overflow || code(result) == 0 || result.Turns != 1 {
		t.Fatalf("conversation %+v", result)
	}
}
