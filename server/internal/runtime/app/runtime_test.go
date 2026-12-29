package app

import (
	"context"
	"encoding/json"
	"io"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/runtime/gateway"
	"github.com/haandol/milo/server/internal/runtime/gateway/bedrock"
	"github.com/haandol/milo/server/internal/runtime/gateway/objects"
	"github.com/haandol/milo/server/internal/runtime/task"
	"github.com/haandol/milo/server/internal/runtime/workflowartifacts"
)

func TestRemovesAnEndedRequestsCachedWorkspaceWithItsHookAndNeverWhileTheSessionStillRunsWork(t *testing.T) {
	h := fixture(t, fixtureOptions{})
	work := h.fixture()
	hook := map[string]any{"script": "docker compose down", "timeoutMs": 30_000}
	discard := map[string]any{"version": 1, "operation": "discard", "expectedRevision": revision, "hook": hook}
	h.call(h.start)
	// A round still running in the session refuses it.
	expectMatch(t, h.call(discard).body, map[string]any{"error": "conflict"})
	if len(work.Discards()) != 0 {
		t.Fatal("a removal ran while the session's work ran")
	}
	work.Release()
	h.settled()
	removed := h.call(discard)
	// The hook's result comes back with the answer, for the request's record.
	want := map[string]any{
		"version": 1.0, "sessionId": sessionID, "revision": revision, "discarded": true,
		"hook": map[string]any{"hook": "beforeRemove", "status": "passed", "durationMs": 3.0, "output": "stopped"},
	}
	if removed.status != http.StatusOK || !jsonEqual(removed.body, want) {
		t.Fatalf("got %d %v", removed.status, removed.body)
	}
	discards := work.Discards()
	if len(discards) != 1 || discards[0] == nil || discards[0].Script != "docker compose down" || discards[0].TimeoutMS != 30_000 {
		t.Fatalf("discards %+v", discards)
	}
	// The hook is the adopted profile's own: nothing else is accepted in its place.
	invalid := map[string]any{"version": 1, "operation": "discard", "expectedRevision": revision,
		"hook": map[string]any{"script": "", "timeoutMs": 30_000}}
	if status := h.call(invalid).status; status != http.StatusBadRequest {
		t.Fatalf("status %d", status)
	}
}

func jsonEqual(a, b any) bool {
	var x, y any
	ra, _ := json.Marshal(a)
	rb, _ := json.Marshal(b)
	_ = json.Unmarshal(ra, &x)
	_ = json.Unmarshal(rb, &y)
	return string(mustMarshal(x)) == string(mustMarshal(y))
}

func mustMarshal(value any) []byte {
	raw, _ := json.Marshal(value)
	return raw
}

func TestServesPort8080ContractReturnsStartBeforeWorkAndCountsOnlyActualActivity(t *testing.T) {
	if Port != 8080 {
		t.Fatalf("port %d", Port)
	}
	work := newFixtureTask(t)
	readiness := make(chan struct{})
	waiting := make(chan struct{})
	work.beforeReady = func() {
		close(waiting)
		<-readiness
	}
	h := fixture(t, fixtureOptions{task: work})
	if status := h.ping(); status != "Healthy" {
		t.Fatalf("ping %s", status)
	}
	started := time.Now()
	expectMatch(t, h.call(h.start).body, map[string]any{"state": "starting", "startedAt": nil, "activeMs": 0})
	if elapsed := time.Since(started); elapsed >= 500*time.Millisecond {
		t.Fatalf("start took %v", elapsed)
	}
	<-waiting
	time.Sleep(30 * time.Millisecond)
	expectMatch(t, h.status(), map[string]any{"startedAt": nil, "activeMs": 0})
	if h.keyLoads.Load() != 0 {
		t.Fatal("the model key was read before native readiness")
	}
	if status := h.ping(); status != "HealthyBusy" {
		t.Fatalf("ping %s", status)
	}
	close(readiness)
	waitFor(t, func() bool { return h.status()["state"] == "running" })
	if _, outputs := h.store.counts(); outputs != 0 {
		t.Fatal("an output was uploaded before the work ended")
	}
	work.Release()
	expectMatch(t, h.settled(), map[string]any{
		"state": "succeeded", "terminated": true, "activeMs": 10, "upload": map[string]any{"confirmed": true},
	})
	if status := h.ping(); status != "Healthy" {
		t.Fatalf("ping %s", status)
	}
}

func TestAnswersTheStepRunningWorkReportsInItsStatusForDisplayOnly(t *testing.T) {
	work := newFixtureTask(t)
	work.phase = contract.Checking
	h := fixture(t, fixtureOptions{task: work})
	h.call(h.start)
	waitFor(t, func() bool { return matches(h.status(), map[string]any{"state": "running", "phase": "checking"}) })
	work.Release()
	expectMatch(t, h.settled(), map[string]any{"state": "succeeded", "terminated": true})
}

func TestDeduplicatesConcurrentIdenticalStartsAndRejectsAlteredGrantsRevisionJobOrSession(t *testing.T) {
	work := newFixtureTask(t)
	h := fixture(t, fixtureOptions{task: work})
	var wg sync.WaitGroup
	statuses := make([]int, 2)
	for i := range statuses {
		wg.Go(func() { statuses[i] = h.call(h.startBody(nil)).status })
	}
	wg.Wait()
	if statuses[0] != 200 || statuses[1] != 200 {
		t.Fatalf("statuses %v", statuses)
	}
	waitFor(t, func() bool { return len(work.Inputs()) == 1 })
	altered := h.startBody(func(start map[string]any) {
		output := start["output"].(map[string]any)
		output["expiresAt"] = output["expiresAt"].(float64) + 1
	})
	if status := h.call(altered).status; status != 409 {
		t.Fatalf("altered grant: %d", status)
	}
	otherRevision := h.control("status")
	otherRevision["expectedRevision"] = strings.Repeat("b", 40)
	otherJob := h.control("cancel")
	otherJob["workId"] = "other-work"
	otherInput := h.control("cancel")
	otherInput["inputDigest"] = strings.Repeat("b", 64)
	for _, body := range []map[string]any{otherRevision, otherJob, otherInput} {
		if status := h.call(body).status; status != 409 {
			t.Fatalf("%v: %d", body, status)
		}
	}
	if status := h.callAs(h.control("cancel"), "another-runtime-session").status; status != 409 {
		t.Fatalf("another session: %d", status)
	}
	work.Release()
	completed := h.settled()
	if again := h.call(h.start).body; !jsonEqual(again, completed) {
		t.Fatalf("repeated start %v, want %v", again, completed)
	}
	inputs, outputs := h.store.counts()
	if len(work.Inputs()) != 1 || inputs != 1 || outputs != 1 {
		t.Fatalf("task inputs %d, input requests %d, output requests %d", len(work.Inputs()), inputs, outputs)
	}
}

func TestReturnsTheRoundsModelCallsWithItsResultRecordedByTheGatewayWithoutItsKey(t *testing.T) {
	work := newFixtureTask(t)
	work.modelRequest = func(baseURL string) {
		body := `{"model":"fixture-model","input":[{"type":"message","role":"user",` +
			`"content":[{"type":"input_text","text":"Fix the guide."}]}],"tools":[]}`
		response, err := http.Post(baseURL+"/responses", "application/json", strings.NewReader(body))
		if err == nil {
			response.Body.Close()
		}
	}
	h := fixture(t, fixtureOptions{task: work})
	h.call(h.start)
	work.Release()
	h.settled()
	output := h.output()
	if !jsonEqual(output["result"], decode(t, []byte(workResultJSON))) {
		t.Fatalf("result %v", output["result"])
	}
	calls, _ := output["modelCalls"].([]any)
	if len(calls) != 1 || !matches(calls[0], map[string]any{
		"model":  "fixture-model",
		"input":  []any{map[string]any{"role": "user", "parts": []any{map[string]any{"type": "text", "length": float64(len("Fix the guide."))}}}},
		"output": []any{},
		"failed": false,
	}) {
		t.Fatalf("model calls %v", output["modelCalls"])
	}
	if strings.Contains(string(h.store.received()[0]), "fixture-private-key") {
		t.Fatal("the output carries the model key")
	}
	// The output carries the call's metadata, never the text the round sent.
	if strings.Contains(string(h.store.received()[0]), "Fix the guide.") {
		t.Fatal("the output carries the model request's text")
	}
}

// Work whose model calls used the tokens left in its allowance stops as it does at the end of its active time:
// the gateway refuses its later calls, and its result keeps what it did, marked interrupted, with the usage the
// gateway counted where Codex reported less.
func TestStopsWorkWhoseModelCallsUsedTheTokensLeftInItsAllowance(t *testing.T) {
	work := newFixtureTask(t)
	statuses := make(chan int, 2)
	work.modelRequest = func(baseURL string) {
		body := `{"model":"fixture-model","input":[{"type":"message","role":"user",` +
			`"content":[{"type":"input_text","text":"Fix the guide."}]}],"tools":[]}`
		for range 2 {
			response, err := http.Post(baseURL+"/responses", "application/json", strings.NewReader(body))
			if err != nil {
				statuses <- 0
				continue
			}
			// Codex reads each answer to its end before its next call; the gateway counts a call's tokens
			// before that end reaches the caller, so a call closed unread could race the next one.
			_, _ = io.Copy(io.Discard, response.Body)
			response.Body.Close()
			statuses <- response.StatusCode
		}
	}
	payload := perform("change", 60_000)
	payload["work"].(map[string]any)["remainingTokens"] = 100
	h := fixture(t, fixtureOptions{task: work, payload: payload})
	h.call(h.start)
	if state := h.settled(); state["state"] != "failed" {
		t.Fatalf("state %v", state["state"])
	}
	if first, second := <-statuses, <-statuses; first != http.StatusOK || second != http.StatusForbidden {
		t.Fatalf("calls answered %d then %d, want the second refused", first, second)
	}
	expectMatch(t, h.output(), map[string]any{
		"error": "budget_exhausted", "terminated": true,
		"result": map[string]any{"interrupted": true, "usage": map[string]any{"inputTokens": 120, "outputTokens": 30, "totalTokens": 150}},
	})
}

// A stopped work's usage is never fewer than the tokens its model calls used: what Codex reported stands when it
// is more, and what the gateway counted stands when it is more or when Codex reported none, whichever part of the
// allowance ended the work.
func TestAStoppedWorksUsageIsTheLargerOfWhatCodexAndTheGatewayCounted(t *testing.T) {
	gateway := map[string]any{"inputTokens": 120, "outputTokens": 30, "totalTokens": 150}
	more := map[string]any{"inputTokens": 200, "outputTokens": 50, "totalTokens": 250}
	for _, c := range []struct {
		name          string
		reported, use any
		tokens        bool
	}{
		{"Codex reported more", more, more, true},
		{"Codex reported less", map[string]any{"inputTokens": 1, "outputTokens": 2}, gateway, true},
		{"Codex reported none", nil, gateway, true},
		{"the active time ended", nil, gateway, false},
	} {
		t.Run(c.name, func(t *testing.T) {
			t.Parallel()
			work := newFixtureTask(t)
			work.outcome.Result = workResult(t, map[string]any{"usage": c.reported})
			work.modelRequest = func(baseURL string) {
				body := `{"model":"fixture-model","input":[{"type":"message","role":"user",` +
					`"content":[{"type":"input_text","text":"Fix the guide."}]}],"tools":[]}`
				if response, err := http.Post(baseURL+"/responses", "application/json", strings.NewReader(body)); err == nil {
					_, _ = io.Copy(io.Discard, response.Body)
					response.Body.Close()
				}
			}
			payload := perform("change", 2_000)
			if c.tokens {
				payload = perform("change", 60_000)
				payload["work"].(map[string]any)["remainingTokens"] = 100
			}
			h := fixture(t, fixtureOptions{task: work, payload: payload})
			h.call(h.start)
			h.settled()
			expectMatch(t, h.output(), map[string]any{
				"error": "budget_exhausted", "terminated": true, "result": map[string]any{"usage": c.use},
			})
		})
	}
}

func TestUploadsOnlyATerminatedResultBoundToTheJobInputHashAndActualRevision(t *testing.T) {
	work := newFixtureTask(t)
	h := fixture(t, fixtureOptions{task: work})
	h.call(h.start)
	work.Release()
	state := h.settled()
	output := h.output()
	expectMatch(t, output, map[string]any{
		"workId": h.start.WorkID, "inputDigest": h.start.Input.Sha256, "revision": revision, "activeMs": 10,
		"terminated": true, "result": decode(t, []byte(workResultJSON)),
	})
	uploaded := h.store.received()[0]
	if !jsonEqual(state["upload"], map[string]any{"confirmed": true, "sha256": digest(uploaded), "bytes": len(uploaded)}) {
		t.Fatalf("upload %v", state["upload"])
	}
	observation := string(encode(t, state))
	for _, forbidden := range []string{"fixture-private-key", "Policy", h.start.Input.URL, "candidate", "fields"} {
		if strings.Contains(observation, forbidden) {
			t.Fatalf("the observation carries %q", forbidden)
		}
	}
	upstreams := h.store.upstreamRequests()
	if len(upstreams) == 0 || upstreams[0].authorization != "Bearer fixture-private-key" || upstreams[0].path != "/v1/models/fixture-model" {
		t.Fatalf("upstream requests %+v", upstreams)
	}
}

func TestCancelsTheExactTaskConfirmsCleanupAndKeepsAPrivateInterruptedResult(t *testing.T) {
	work := newFixtureTask(t)
	work.outcome.Result = workResult(t, map[string]any{"interrupted": true})
	h := fixture(t, fixtureOptions{task: work})
	h.call(h.start)
	waitFor(t, func() bool { return h.status()["state"] == "running" })
	expectMatch(t, h.call(h.control("cancel")).body, map[string]any{"state": "cancelled", "terminated": true})
	if state := h.settled(); state["state"] != "cancelled" {
		t.Fatalf("state %v", state["state"])
	}
	expectMatch(t, h.output(), map[string]any{
		"error": "cancelled", "terminated": true, "result": map[string]any{"interrupted": true},
	})
}

func TestKeepsUnconfirmedCleanupUnknownAndNeverUploadsOrReplacesThatSessionJob(t *testing.T) {
	work := newFixtureTask(t)
	unknown := contract.RuntimeErrorOutcomeUnknown
	work.outcome = task.Outcome{Result: workResult(t, nil), Error: &unknown, Terminated: false, ActiveMS: 20}
	h := fixture(t, fixtureOptions{task: work})
	h.call(h.start)
	work.Release()
	expectMatch(t, h.settled(), map[string]any{
		"state": "unknown", "terminated": false, "error": "outcome_unknown", "upload": nil,
	})
	h.call(h.start)
	if _, outputs := h.store.counts(); len(work.Inputs()) != 1 || outputs != 0 {
		t.Fatalf("inputs %d, outputs %d", len(work.Inputs()), outputs)
	}
}

func TestDoesNotRetryAnAmbiguousOutputUploadOrClaimItWasConfirmed(t *testing.T) {
	work := newFixtureTask(t)
	h := fixture(t, fixtureOptions{task: work, ambiguousUpload: true})
	h.call(h.start)
	work.Release()
	expectMatch(t, h.settled(), map[string]any{
		"state": "unknown", "terminated": true, "error": "outcome_unknown", "upload": nil,
	})
	if len(h.store.received()) != 1 {
		t.Fatal("the output was not posted once")
	}
	h.call(h.start)
	if _, outputs := h.store.counts(); outputs != 1 {
		t.Fatalf("output requests %d", outputs)
	}
}

func TestExposesTerminalSuccessOnlyAfterThePrivateUploadConfirmsCompletion(t *testing.T) {
	gate := make(chan struct{})
	released := sync.OnceFunc(func() { close(gate) })
	t.Cleanup(released)
	work := newFixtureTask(t)
	h := fixture(t, fixtureOptions{task: work, uploadGate: gate})
	h.call(h.start)
	work.Release()
	waitFor(t, func() bool { _, outputs := h.store.counts(); return outputs == 1 })
	expectMatch(t, h.status(), map[string]any{"state": "running", "terminated": true, "upload": nil, "activeMs": 10})
	released()
	expectMatch(t, h.settled(), map[string]any{"state": "succeeded", "upload": map[string]any{"confirmed": true}})
}

func TestRejectsUnknownProtocolFieldsAndOperationsBeforeObjectAccessOrWork(t *testing.T) {
	h := fixture(t, fixtureOptions{})
	for _, change := range []func(map[string]any){
		func(start map[string]any) { start["version"] = 2 },
		func(start map[string]any) { start["operation"] = "exec" },
		func(start map[string]any) { start["apiKey"] = "untrusted" },
	} {
		if status := h.call(h.startBody(change)).status; status != 400 {
			t.Fatalf("status %d", status)
		}
	}
	if status := h.call(h.control("status")).status; status != 404 {
		t.Fatalf("status of no job: %d", status)
	}
	if inputs, _ := h.store.counts(); inputs != 0 || h.keyLoads.Load() != 0 {
		t.Fatal("objects or the model key were accessed")
	}
}

func TestRestoresAnUnfinishedJournalAsUnknownWithoutReplayingTheSavedInput(t *testing.T) {
	stateFile := filepath.Join(t.TempDir(), "session.json")
	h := fixture(t, fixtureOptions{})
	observation := map[string]any{
		"version": 1, "sessionId": sessionID, "workId": h.start.WorkID, "inputDigest": h.start.Input.Sha256,
		"revision": revision, "state": "running", "startedAt": time.Now().UnixMilli() - 100, "completedAt": nil,
		"activeMs": 30, "terminated": false, "error": nil, "upload": nil, "quietMs": nil,
	}
	fingerprint, err := workflowartifacts.Fingerprint(h.start)
	if err != nil {
		t.Fatal(err)
	}
	journal := map[string]any{"version": 1, "sessionId": sessionID, "fingerprint": fingerprint, "observation": observation}
	if err := os.WriteFile(stateFile, encode(t, journal), 0o600); err != nil {
		t.Fatal(err)
	}
	work := newFixtureTask(t)
	var keyLoads atomic.Int32
	restored, err := New(Options{
		Revision: revision, Model: "fixture-model", Task: work, Grants: h.grants, StateFile: stateFile,
		ModelBackend: gateway.NewResponsesKeyBackend(gateway.ResponsesKeyOptions{
			Model: "fixture-model",
			LoadKey: func(context.Context) (string, error) {
				keyLoads.Add(1)
				return "never-read", nil
			},
		}),
	})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(restored.Close)
	answer, err := restored.Invoke(startControl(h.start), sessionID)
	if err != nil {
		t.Fatal(err)
	}
	expectMatch(t, answer, map[string]any{"state": "unknown", "error": "outcome_unknown", "terminated": false})
	if len(work.Inputs()) != 0 || keyLoads.Load() != 0 {
		t.Fatal("the saved input was replayed")
	}
	saved, err := os.ReadFile(stateFile)
	if err != nil {
		t.Fatal(err)
	}
	if strings.Contains(string(saved), h.start.Input.URL) || strings.Contains(string(saved), "Policy") {
		t.Fatal("the journal keeps a grant")
	}
}

// startControl is a start as a control request.
func startControl(start contract.RuntimeStart) contract.RuntimeControl {
	workID := start.WorkID
	input, output := start.Input, start.Output
	return contract.RuntimeControl{
		Version: 1, Operation: contract.PurpleStart, ExpectedRevision: start.ExpectedRevision,
		WorkID: &workID, Input: &input, Output: &output,
	}
}

// watchingTask is a round whose model process waits for output until a stall order stops it.
type watchingTask struct {
	*fixtureTask
	orders atomic.Int32
}

func (w *watchingTask) Run(ctx context.Context, input contract.RuntimeInput, hooks task.Hooks) task.Outcome {
	w.mu.Lock()
	w.inputs = append(w.inputs, input)
	w.mu.Unlock()
	if _, err := hooks.Ready(ctx, ready()); err != nil {
		return task.Outcome{}
	}
	hooks.Started(time.Now().UnixMilli())
	stopped := make(chan struct{})
	var once sync.Once
	hooks.Watch.Begin(func(time.Duration) {
		once.Do(func() {
			w.orders.Add(1)
			close(stopped)
		})
	})
	select {
	case <-stopped:
	case <-ctx.Done():
		// The runtime closes with the round still running, as a real task ends when it is cancelled.
		cancelled := contract.RuntimeErrorCancelled
		return task.Outcome{Error: &cancelled, Terminated: true, ActiveMS: 10}
	}
	stalled, process := true, contract.RuntimeWorkResultStalledProcessModifying
	result := *w.outcome.Result
	result.Stalled, result.StalledProcess = &stalled, &process
	return task.Outcome{Result: &result, Terminated: true, ActiveMS: 10}
}

func stallOrder(h *harness, quietMS int64) map[string]any {
	order := h.control("stall")
	order["quietMs"] = quietMS
	return order
}

// clock is a monotonic clock the test advances.
type clock struct {
	mu  sync.Mutex
	now time.Time
}

func (c *clock) Now() time.Time {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.now
}

func (c *clock) Advance(d time.Duration) {
	c.mu.Lock()
	defer c.mu.Unlock()
	c.now = c.now.Add(d)
}

func TestAnswersHowLongTheModelProcessHasBeenQuietAndStopsItOnlyOnAnOrderThatFindsItThatQuiet(t *testing.T) {
	fake := &clock{now: time.Now()}
	work := &watchingTask{fixtureTask: newFixtureTask(t)}
	h := fixture(t, fixtureOptions{task: work, now: fake.Now})
	h.call(h.start)
	waitFor(t, func() bool {
		status := h.status()
		_, quiet := status["quietMs"].(float64)
		return status["state"] == "running" && quiet
	})
	// The session never times the stall itself: an order before the stall time leaves the process running.
	expectMatch(t, h.call(stallOrder(h, 60_000)).body, map[string]any{"state": "running", "terminated": false})
	if work.orders.Load() != 0 {
		t.Fatal("an order before the stall time stopped the process")
	}
	fake.Advance(60 * time.Second)
	if quiet, _ := h.status()["quietMs"].(float64); quiet < 60_000 {
		t.Fatalf("quiet %v", quiet)
	}
	h.call(stallOrder(h, 60_000))
	if work.orders.Load() != 1 {
		t.Fatalf("orders %d", work.orders.Load())
	}
	expectMatch(t, h.settled(), map[string]any{"state": "succeeded", "terminated": true, "quietMs": nil})
	expectMatch(t, h.output()["result"], map[string]any{"stalled": true, "stalledProcess": "modifying"})
}

func TestRefusesAStallOrderForAnotherExecutionOrBelowTheShortestStallTime(t *testing.T) {
	h := fixture(t, fixtureOptions{task: &watchingTask{fixtureTask: newFixtureTask(t)}})
	h.call(h.start)
	other := stallOrder(h, 60_000)
	other["workId"] = "work-002"
	if status := h.call(other).status; status != 409 {
		t.Fatalf("another execution: %d", status)
	}
	if status := h.call(stallOrder(h, 59_999)).status; status != 400 {
		t.Fatalf("below the shortest stall time: %d", status)
	}
}

func TestChecksTheDigestAndExactByteCountBeforeJSONCanBecomeWork(t *testing.T) {
	work := newFixtureTask(t)
	h := fixture(t, fixtureOptions{task: work})
	h.store.setObject(encode(t, perform("baseline", 5_000)))
	h.call(h.start)
	expectMatch(t, h.settled(), map[string]any{"state": "failed", "error": "invalid_input", "terminated": true})
	if len(work.Inputs()) != 0 || h.keyLoads.Load() != 0 {
		t.Fatal("an unverified input became work")
	}
}

func TestRejectsLoopbackUnlessExplicitlyEnabledSiblingPathsPublicACLsAndUnconstrainedPOSTPolicies(t *testing.T) {
	h := fixture(t, fixtureOptions{})
	if err := objects.ValidateGrants(h.start, objects.Options{}); codeOf(err, "") != contract.InvalidInput {
		t.Fatalf("loopback grants without the test switch: %v", err)
	}
	field := func(name, value string) func(map[string]any) {
		return func(start map[string]any) {
			fields := start["output"].(map[string]any)["fields"].(map[string]any)
			fields[name] = value
		}
	}
	unconstrained := policy(t, h.start.Output.ExpiresAt)
	for _, change := range []func(map[string]any){
		func(start map[string]any) {
			start["input"].(map[string]any)["url"] = h.origin + "/jobs/other/input.json"
		},
		field("acl", "public-read"),
		field("key", "jobs/other/output.json"),
		field("Policy", unconstrained),
	} {
		if status := h.call(h.startBody(change)).status; status != 400 {
			t.Fatalf("status %d", status)
		}
	}
	if inputs, _ := h.store.counts(); inputs != 0 {
		t.Fatal("an object was read under an invalid grant")
	}
}

func TestPreservesAnAdministratorAllowanceAboveTheDefaultAndRejectsOneAboveServiceCapacityBeforeWork(t *testing.T) {
	work := newFixtureTask(t)
	h := fixture(t, fixtureOptions{task: work, payload: perform("change", 300*60_000)})
	h.call(h.start)
	waitFor(t, func() bool { return len(work.Inputs()) == 1 })
	if remaining := work.Inputs()[0].Work.RemainingMS; remaining != 300*60_000 {
		t.Fatalf("remaining %v", remaining)
	}
	work.Release()
	h.settled()
	oversized := fixture(t, fixtureOptions{payload: perform("change", maxActiveMS+1)})
	oversized.call(oversized.start)
	expectMatch(t, oversized.settled(), map[string]any{
		"state": "failed", "error": "invalid_input", "startedAt": nil, "activeMs": 0,
	})
	if oversized.keyLoads.Load() != 0 {
		t.Fatal("the model key was read for work above capacity")
	}
}

func TestValidatesTheAssessPayloadIndependentlyAndRejectsAuthorityBearingExtras(t *testing.T) {
	data := map[string]any{
		"kind": "assess", "snapshot": workInput("change", 5_000)["snapshot"], "remainingMs": 500,
		"ontology": nil, "rubric": nil, "request": nil, "behaviors": []any{},
		"pull": map[string]any{
			"remoteId": "1", "url": "https://example.test/pull/1", "branch": "topic", "baseBranch": "main",
			"headSha": revision, "baseSha": strings.Repeat("b", 40), "state": "open", "draft": false, "title": "Docs",
			"files": []any{}, "complete": true, "labels": []any{}, "checks": []any{}, "approvalsSatisfied": nil,
			"protectionSatisfied": nil, "conflict": nil, "mergeQueued": false,
		},
	}
	if err := contract.Validate("runtimeInput", encode(t, data)); err != nil {
		t.Fatalf("assess payload: %v", err)
	}
	data["grants"] = map[string]any{"secret": "forbidden"}
	if contract.Validate("runtimeInput", encode(t, data)) == nil {
		t.Fatal("an authority-bearing extra was accepted")
	}
	status := map[string]any{"version": 1, "operation": "status", "workId": "w", "expectedRevision": revision}
	if contract.Validate("runtimeControl", encode(t, status)) == nil {
		t.Fatal("a status without its input digest was accepted")
	}
}

func TestPreservesProfilesWithMoreThan30ChecksAndSHA256SourceCommits(t *testing.T) {
	work := workInput("change", 5_000)
	checks := make([]any, 40)
	for i := range checks {
		checks[i] = map[string]any{"name": "check-" + itoa(i), "command": []string{"true"}}
	}
	run := work["run"].(map[string]any)
	run["profile"].(map[string]any)["checks"] = checks
	run["sourceSha"] = strings.Repeat("b", 64)
	work["snapshot"].(map[string]any)["sha"] = strings.Repeat("b", 64)
	var parsed contract.RuntimeInput
	if err := contract.Decode("runtimeInput", encode(t, map[string]any{"kind": "perform", "work": work}), &parsed); err != nil {
		t.Fatal(err)
	}
	if parsed.Work.Snapshot.SHA != strings.Repeat("b", 64) || len(parsed.Work.Run.Profile.Checks) != 40 {
		t.Fatalf("parsed %+v", parsed.Work.Snapshot.SHA)
	}
	probe := map[string]any{"version": 1, "operation": "probe", "expectedRevision": strings.Repeat("b", 64)}
	if contract.Validate("runtimeControl", encode(t, probe)) == nil {
		t.Fatal("a 64-character revision was accepted")
	}
}

func itoa(n int) string { return string(mustMarshal(n)) }

// reportingTask reports a readiness when its work is about to start and, like the process task, ends with the
// failure the runtime's readiness hook answered.
func reportingTask(t *testing.T, readiness contract.RuntimeProbeReadiness) *fixtureTask {
	work := newFixtureTask(t)
	work.reported = &readiness
	work.catchReady = true
	return work
}

var adrWriterCases = []struct {
	name    string
	version *string
}{
	{"another version", text("0.10.0")},
	{"missing", nil},
}

func TestAnswersAProbeWithToolUnavailableBeforeTheModelKeyWhenADRWriterIsWrong(t *testing.T) {
	for _, c := range adrWriterCases {
		t.Run(c.name, func(t *testing.T) {
			work := newFixtureTask(t)
			work.probe = func() (contract.RuntimeProbeReadiness, error) {
				readiness := ready()
				readiness.AdrWriter = c.version
				return readiness, nil
			}
			h := fixture(t, fixtureOptions{task: work})
			response := h.call(map[string]any{"version": 1, "operation": "probe", "expectedRevision": revision})
			expectMatch(t, response.body, map[string]any{
				"error": "tool_unavailable", "readiness": map[string]any{"modelConfigured": false},
			})
			if h.keyLoads.Load() != 0 {
				t.Fatal("the model key was read")
			}
		})
	}
}

func TestFailsWorkAsToolUnavailableBeforeItStartsWhenTheTaskReportsADRWriterWrong(t *testing.T) {
	for _, c := range adrWriterCases {
		t.Run(c.name, func(t *testing.T) {
			readiness := ready()
			readiness.AdrWriter = c.version
			h := fixture(t, fixtureOptions{task: reportingTask(t, readiness)})
			h.call(h.start)
			expectMatch(t, h.settled(), map[string]any{
				"state": "failed", "error": "tool_unavailable", "terminated": true, "startedAt": nil,
			})
			if h.keyLoads.Load() != 0 {
				t.Fatal("the model key was read")
			}
		})
	}
}

// ignoringTask is a round that starts and then ignores cancellation: its end is never proven.
type ignoringTask struct{ *fixtureTask }

func (i ignoringTask) Run(ctx context.Context, input contract.RuntimeInput, hooks task.Hooks) task.Outcome {
	if _, err := hooks.Ready(ctx, ready()); err != nil {
		return task.Outcome{}
	}
	hooks.Started(time.Now().UnixMilli())
	<-i.release
	return task.Outcome{}
}

func TestKeepsHTTPResponsiveAndReportsUnknownWhenATaskIgnoresCancellation(t *testing.T) {
	const termination = 2 * time.Second
	h := fixture(t, fixtureOptions{
		task: ignoringTask{newFixtureTask(t)}, payload: perform("change", 60_000), termination: termination,
	})
	h.call(h.start)
	waitFor(t, func() bool { return h.status()["state"] == "running" })
	started := time.Now()
	cancelled := make(chan answer, 1)
	go func() { cancelled <- h.call(h.control("cancel")) }()
	time.Sleep(50 * time.Millisecond)
	if status := h.ping(); status != "HealthyBusy" {
		t.Fatalf("ping %s", status)
	}
	select {
	case <-cancelled:
		t.Fatal("the cancel answered before the termination window ended")
	default:
	}
	expectMatch(t, (<-cancelled).body, map[string]any{"state": "unknown", "terminated": false, "error": "outcome_unknown"})
	if elapsed := time.Since(started); elapsed >= termination+time.Second {
		t.Fatalf("cancel took %v", elapsed)
	}
	if _, outputs := h.store.counts(); outputs != 0 {
		t.Fatal("an unconfirmed round uploaded an output")
	}
}

// countingBackend is a model backend that counts what it is asked.
type countingBackend struct{ probes, responds atomic.Int32 }

func (b *countingBackend) Probe(context.Context) error { b.probes.Add(1); return nil }

func (b *countingBackend) Respond(context.Context, []byte) (*http.Response, error) {
	b.responds.Add(1)
	return nil, io.EOF
}

// countingTransport fails every request and counts it.
type countingTransport struct{ requests atomic.Int32 }

func (c *countingTransport) RoundTrip(*http.Request) (*http.Response, error) {
	c.requests.Add(1)
	return nil, io.EOF
}

func TestDoesNotTouchBedrockOrCredentialsWhenNativeIsolationFails(t *testing.T) {
	isolationFails := func() (contract.RuntimeProbeReadiness, error) {
		return contract.RuntimeProbeReadiness{}, &Error{Code: contract.ToolUnavailable}
	}
	control := contract.RuntimeControl{Version: 1, Operation: contract.Probe, ExpectedRevision: revision}
	backend := &countingBackend{}
	work := newFixtureTask(t)
	work.probe = isolationFails
	runtime, err := New(Options{Revision: revision, Model: bedrock.DefaultModel, Task: work, ModelBackend: backend})
	if err != nil {
		t.Fatal(err)
	}
	answer, err := runtime.Invoke(control, "bedrock-isolation-test")
	if err != nil {
		t.Fatal(err)
	}
	expectMatch(t, answer, map[string]any{"error": "tool_unavailable"})
	if backend.probes.Load() != 0 || backend.responds.Load() != 0 {
		t.Fatal("the model backend was asked")
	}
	runtime.Close()

	// The actual Bedrock backend resolves no credentials and sends nothing either.
	var resolved atomic.Int32
	transport := &countingTransport{}
	model, err := bedrock.New(t.Context(), "ap-northeast-2", bedrock.DefaultModel, bedrock.Options{
		Credentials: credentialsFunc(func() { resolved.Add(1) }),
		Transport:   transport,
	})
	if err != nil {
		t.Fatal(err)
	}
	work = newFixtureTask(t)
	work.probe = isolationFails
	runtime, err = New(Options{Revision: revision, Model: bedrock.DefaultModel, Task: work, ModelBackend: model})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(runtime.Close)
	answer, err = runtime.Invoke(control, "bedrock-isolation-test")
	if err != nil {
		t.Fatal(err)
	}
	expectMatch(t, answer, map[string]any{"error": "tool_unavailable"})
	if resolved.Load() != 0 || transport.requests.Load() != 0 {
		t.Fatal("Bedrock or its credentials were touched")
	}
}

func TestProbesTheModelOnlyAfterNativeReadinessAndAnswersReadyOnce(t *testing.T) {
	work := newFixtureTask(t)
	h := fixture(t, fixtureOptions{task: work})
	probe := map[string]any{"version": 1, "operation": "probe", "expectedRevision": revision}
	response := h.call(probe)
	if response.status != 200 {
		t.Fatalf("status %d", response.status)
	}
	expectMatch(t, response.body, map[string]any{
		"version": 1, "revision": revision, "model": "fixture-model", "error": nil,
		"readiness": map[string]any{"runtime": true, "modelConfigured": true},
	})
	if _, present := response.body["failure"]; present {
		t.Fatal("a ready probe names a failure")
	}
	if h.keyLoads.Load() != 1 {
		t.Fatalf("key loads %d", h.keyLoads.Load())
	}
	// A probe while the session's work runs answers its last readiness without probing again.
	h.call(h.start)
	waitFor(t, func() bool { return h.status()["state"] == "running" })
	probes := work.probes.Load()
	expectMatch(t, h.call(probe).body, map[string]any{"error": nil, "readiness": map[string]any{"modelConfigured": true}})
	if work.probes.Load() != probes {
		t.Fatal("a probe during work probed the isolation again")
	}
}

func TestNamesTheModelStageWhenTheModelProbeFails(t *testing.T) {
	failing := &failingBackend{}
	runtime, err := New(Options{Revision: revision, Model: "fixture-model", Task: newFixtureTask(t), ModelBackend: failing})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(runtime.Close)
	answer, err := runtime.Invoke(contract.RuntimeControl{Version: 1, Operation: contract.Probe, ExpectedRevision: revision}, sessionID)
	if err != nil {
		t.Fatal(err)
	}
	expectMatch(t, answer, map[string]any{
		"error":     "tool_unavailable",
		"failure":   map[string]any{"stage": "model", "exitCode": nil, "timedOut": false},
		"readiness": map[string]any{"runtime": true, "modelConfigured": false},
	})
}

// credentialsFunc is AWS credentials that count their resolution and resolve nothing.
func credentialsFunc(resolved func()) aws.CredentialsProvider {
	return aws.CredentialsProviderFunc(func(context.Context) (aws.Credentials, error) {
		resolved()
		return aws.Credentials{}, io.EOF
	})
}

type failingBackend struct{}

func (failingBackend) Probe(context.Context) error { return &Error{Code: contract.ToolUnavailable} }

func (failingBackend) Respond(context.Context, []byte) (*http.Response, error) { return nil, io.EOF }

func TestKeepsItsJournalAcrossARestartAndRefusesAnotherSessionOrRevision(t *testing.T) {
	stateFile := filepath.Join(t.TempDir(), "state", "session.json")
	work := newFixtureTask(t)
	h := fixture(t, fixtureOptions{task: work, stateFile: stateFile})
	h.call(h.start)
	work.Release()
	completed := h.settled()
	h.runtime.Close()
	saved, err := os.ReadFile(stateFile)
	if err != nil {
		t.Fatal(err)
	}
	info, err := os.Stat(stateFile)
	if err != nil || info.Mode().Perm() != 0o600 {
		t.Fatalf("journal mode %v, %v", info, err)
	}
	for _, forbidden := range []string{h.start.Input.URL, "Policy", "phase", "fixture-private-key"} {
		if strings.Contains(string(saved), forbidden) {
			t.Fatalf("the journal keeps %q", forbidden)
		}
	}
	restart := func(revision string) *Runtime {
		runtime, err := New(Options{Revision: revision, Model: "fixture-model", Task: newFixtureTask(t), Grants: h.grants, StateFile: stateFile})
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(runtime.Close)
		return runtime
	}
	restored := restart(revision)
	status := contract.RuntimeControl{
		Version: 1, Operation: contract.Status, ExpectedRevision: revision,
		WorkID: &h.start.WorkID, InputDigest: &h.start.Input.Sha256,
	}
	answer, err := restored.Invoke(status, sessionID)
	if err != nil {
		t.Fatal(err)
	}
	// A finished job stays as it was confirmed.
	if !jsonEqual(answer, completed) {
		t.Fatalf("restored %v, want %v", encode(t, answer), completed)
	}
	if restored.Ping().Status != Healthy {
		t.Fatal("a settled restored job keeps the session busy")
	}
	if _, err := restored.Invoke(status, "another-session"); codeOf(err, "") != contract.Conflict {
		t.Fatalf("another session: %v", err)
	}
	other := strings.Repeat("c", 40)
	status.ExpectedRevision = other
	if _, err := restart(other).Invoke(status, sessionID); codeOf(err, "") != contract.RuntimeErrorOutcomeUnknown {
		t.Fatalf("another revision: %v", err)
	}
	if err := os.WriteFile(stateFile, []byte(`{"version":1,"sessionId":"x","fingerprint":null}`), 0o600); err != nil {
		t.Fatal(err)
	}
	status.ExpectedRevision = revision
	if _, err := restart(revision).Invoke(status, sessionID); codeOf(err, "") != contract.RuntimeErrorOutcomeUnknown {
		t.Fatalf("a journal without its observation: %v", err)
	}
}

func TestRemovesACachedWorkspaceWithoutAHookWhenTheProfileHasNone(t *testing.T) {
	h := fixture(t, fixtureOptions{})
	removed := h.call(map[string]any{"version": 1, "operation": "discard", "expectedRevision": revision, "hook": nil})
	want := map[string]any{"version": 1, "sessionId": sessionID, "revision": revision, "discarded": true, "hook": nil}
	if removed.status != 200 || !jsonEqual(removed.body, want) {
		t.Fatalf("got %d %v", removed.status, removed.body)
	}
	if discards := h.fixture().Discards(); len(discards) != 1 || discards[0] != nil {
		t.Fatalf("discards %v", discards)
	}
	// The hook is required, even when it is null.
	if status := h.call(map[string]any{"version": 1, "operation": "discard", "expectedRevision": revision}).status; status != 400 {
		t.Fatalf("status %d", status)
	}
}

// isolationAbsentTask is a round whose native isolation cannot start, as the process task answers when
// namespace tooling is absent: its probe and its work fail before any readiness is reported.
type isolationAbsentTask struct{ *fixtureTask }

func (i isolationAbsentTask) Probe(context.Context) (contract.RuntimeProbeReadiness, error) {
	i.probes.Add(1)
	return contract.RuntimeProbeReadiness{}, &Error{Code: contract.ToolUnavailable}
}

func (i isolationAbsentTask) Run(_ context.Context, input contract.RuntimeInput, _ task.Hooks) task.Outcome {
	i.mu.Lock()
	i.inputs = append(i.inputs, input)
	i.mu.Unlock()
	unavailable := contract.ToolUnavailable
	return task.Outcome{Error: &unavailable, Terminated: true}
}

func TestFailsTheProbeAndTheWorkBeforeTheModelKeyWhenTheIsolationCannotStart(t *testing.T) {
	h := fixture(t, fixtureOptions{task: isolationAbsentTask{newFixtureTask(t)}})
	response := h.call(map[string]any{"version": 1, "operation": "probe", "expectedRevision": revision})
	expectMatch(t, response.body, map[string]any{
		"error": "tool_unavailable", "readiness": map[string]any{"runtime": false, "modelConfigured": false},
	})
	if h.keyLoads.Load() != 0 {
		t.Fatal("the model key was read for a failed isolation probe")
	}
	h.call(h.start)
	expectMatch(t, h.settled(), map[string]any{
		"state": "failed", "error": "tool_unavailable", "terminated": true, "startedAt": nil,
	})
	if h.keyLoads.Load() != 0 {
		t.Fatal("the model key was read for work whose isolation never started")
	}
}

func TestReadsTheModelKeyOnceForARoundThatReportsReady(t *testing.T) {
	work := newFixtureTask(t)
	h := fixture(t, fixtureOptions{task: work})
	h.call(h.start)
	waitFor(t, func() bool { return h.status()["state"] == "running" })
	work.Release()
	expectMatch(t, h.settled(), map[string]any{"state": "succeeded", "terminated": true})
	if loads := h.keyLoads.Load(); loads != 1 {
		t.Fatalf("key loads %d", loads)
	}
}
