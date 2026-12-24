package worker

import (
	"bufio"
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/runtime/runner"
	"github.com/haandol/milo/server/internal/runtime/task"
	"github.com/haandol/milo/server/internal/runtime/watch"
)

const gateway = "http://127.0.0.1:1/v1"

func probeLaunch(f *fixture) map[string]any {
	return map[string]any{"input": nil, "model": "fixture-model", "sandbox": f.sandbox}
}

func workLaunch(f *fixture, input map[string]any) map[string]any {
	return map[string]any{"input": input, "model": "fixture-model", "sandbox": f.sandbox}
}

// completed checks the worker's outcome message without a result and answers its activeMs.
func expectFailure(t *testing.T, p *peer, code string) int64 {
	t.Helper()
	outcome := field(t, p.expect(task.MessageCompleted), "outcome")
	equalJSON(t, "result", field(t, outcome, "result"), nil)
	equalJSON(t, "error", field(t, outcome, "error"), code)
	equalJSON(t, "terminated", field(t, outcome, "terminated"), code != "outcome_unknown")
	var active int64
	if err := json.Unmarshal(field(t, outcome, "activeMs"), &active); err != nil {
		t.Fatal(err)
	}
	return active
}

func TestAnswersAProbeWithTheReadinessOfItsActualIsolation(t *testing.T) {
	f := newFixture(t)
	p := serve(t, Options{})
	p.boot(probeLaunch(f))
	equalJSON(t, "readiness", field(t, p.expect(task.MessageProbed), "readiness"), pinnedReadiness())
	p.ended()
	launches := f.launches(t)
	// Both isolation paths ran: the hooks' through unshare and Codex's through bubblewrap.
	if len(launches) < 5 || !containsArgument(launches, "app-server") || !containsArgument(launches, "--version") {
		t.Fatalf("launches = %v", launches)
	}
}

func TestFailsTheRealProbeBeforeAnyReadinessWhenNamespaceToolingIsAbsent(t *testing.T) {
	for _, label := range []string{"probe", "work"} {
		t.Run(label, func(t *testing.T) {
			f := newFixture(t)
			f.sandbox.BwrapExecutable = filepath.Join(f.root, "not-installed-bwrap")
			p := serve(t, Options{})
			launch := probeLaunch(f)
			if label == "work" {
				launch = workLaunch(f, checkInput([]string{"/bin/true"}, 60_000))
			}
			p.boot(launch)
			if active := expectFailure(t, p, "tool_unavailable"); active != 0 {
				t.Fatalf("activeMs = %d", active)
			}
			p.ended()
			if launches := f.launches(t); len(launches) != 0 {
				t.Fatalf("launches = %v", launches)
			}
		})
	}
}

func TestRefusesAnInputOutsideTheContractAsInvalidBeforeItsProbe(t *testing.T) {
	for label, launch := range map[string]func(f *fixture) map[string]any{
		"incomplete": func(f *fixture) map[string]any {
			return workLaunch(f, map[string]any{"kind": "check", "remainingMs": 60_000})
		},
		"unknown field": func(f *fixture) map[string]any {
			input := checkInput([]string{"/bin/true"}, 60_000)
			input["credentialId"] = "secret-ref"
			return workLaunch(f, input)
		},
		"absent": func(f *fixture) map[string]any {
			return map[string]any{"model": "fixture-model", "sandbox": f.sandbox}
		},
	} {
		t.Run(label, func(t *testing.T) {
			f := newFixture(t)
			p := serve(t, Options{})
			p.boot(launch(f))
			expectFailure(t, p, "invalid_input")
			p.ended()
			if launches := f.launches(t); len(launches) != 0 {
				t.Fatalf("the probe ran: %v", launches)
			}
		})
	}
}

func TestIgnoresMessagesOutsideTheProtocolAndASecondLaunch(t *testing.T) {
	f := newFixture(t)
	p := serve(t, Options{})
	p.expect(task.MessageBoot)
	for _, line := range []string{
		`not json`, `[1]`, `"cancel"`, `null`, `{}`, `{"type":7}`,
		// Node delivers its own channel's messages internally; they never cancel.
		`{"cmd":"NODE_HANDLE","type":"cancel"}`,
		`{"type":"stall","quietMs":"0"}`, `{"type":"run"}`, `{"type":"run","baseUrl":1}`,
	} {
		p.sendLine(line)
	}
	launch := probeLaunch(f)
	launch["type"] = task.MessageLaunch
	p.send(launch)
	p.send(launch)
	equalJSON(t, "readiness", field(t, p.expect(task.MessageProbed), "readiness"), pinnedReadiness())
	p.ended()
}

func TestRemovesTheCachedWorkspaceAfterItsBeforeRemoveHookInTheRoundsIsolation(t *testing.T) {
	f := newFixture(t)
	cache := f.cache(t)
	p := serve(t, Options{})
	launch := probeLaunch(f)
	launch["workspaceCache"] = cache
	launch["discard"] = map[string]any{"script": "echo stopping", "timeoutMs": 5_000}
	p.boot(launch)
	message := p.expect(task.MessageDiscarded)
	equalJSON(t, "discarded", message["discarded"], true)
	hook := message["hook"]
	equalJSON(t, "hook", field(t, hook, "hook"), "beforeRemove")
	equalJSON(t, "status", field(t, hook, "status"), "passed")
	equalJSON(t, "output", field(t, hook, "output"), hookOutput)
	if len(message) != 3 {
		t.Fatalf("message = %s", encode(t, message))
	}
	p.ended()
	if !containsArgument(f.launches(t), "echo stopping") {
		t.Fatal("the hook did not run in the isolation")
	}
	for _, path := range []string{filepath.Join(cache, "workspace"), filepath.Join(cache, "milo-workspace.json")} {
		if _, err := os.Stat(path); !os.IsNotExist(err) {
			t.Fatalf("%s remains: %v", path, err)
		}
	}
	// The hook ran in its own task directory under the work root.
	matches, _ := filepath.Glob(filepath.Join(f.sandbox.WorkRoot, "discard-*"))
	if len(matches) != 1 {
		t.Fatalf("discard roots = %v", matches)
	}
}

func TestRemovesTheCachedWorkspaceWithoutAHookAndNothingWithoutOne(t *testing.T) {
	for _, item := range []struct {
		label     string
		cache     bool
		key       bool
		discarded bool
	}{
		{"cached", true, true, true},
		{"nothing cached", false, true, false},
		{"session storage off", false, false, false},
	} {
		t.Run(item.label, func(t *testing.T) {
			f := newFixture(t)
			launch := probeLaunch(f)
			if item.key {
				launch["workspaceCache"] = filepath.Join(f.root, "cache")
			}
			if item.cache {
				launch["workspaceCache"] = f.cache(t)
			}
			launch["discard"] = nil
			p := serve(t, Options{})
			p.boot(launch)
			message := p.expect(task.MessageDiscarded)
			equalJSON(t, "discarded", message["discarded"], item.discarded)
			equalJSON(t, "hook", message["hook"], nil)
			p.ended()
			if containsArgument(f.launches(t), "/run/milo/egress.sock") {
				t.Fatal("a hook ran")
			}
		})
	}
}

func TestRefusesAnInvalidRemovalHookAsInvalidInputAndKeepsTheWorkspace(t *testing.T) {
	f := newFixture(t)
	cache := f.cache(t)
	launch := probeLaunch(f)
	launch["workspaceCache"] = cache
	launch["discard"] = map[string]any{"script": "", "timeoutMs": 5_000}
	p := serve(t, Options{})
	p.boot(launch)
	expectFailure(t, p, "invalid_input")
	p.ended()
	if _, err := os.Stat(filepath.Join(cache, "workspace")); err != nil {
		t.Fatalf("the workspace went: %v", err)
	}
}

func TestHoldsTheWorkUntilItsGatewayAndReportsItsStartStepsAndResult(t *testing.T) {
	f := newFixture(t)
	p := serve(t, Options{})
	p.boot(workLaunch(f, checkInput([]string{"/bin/true"}, 60_000)))
	equalJSON(t, "readiness", field(t, p.expect(task.MessageReady), "readiness"), pinnedReadiness())
	before := len(f.launches(t))
	// Nothing runs before the gateway arrives.
	time.Sleep(200 * time.Millisecond)
	if len(f.launches(t)) != before {
		t.Fatal("the work started without its gateway")
	}
	sent := time.Now().UnixMilli()
	p.send(map[string]any{"type": task.MessageRun, "baseUrl": gateway})
	var at int64
	if err := json.Unmarshal(p.expect(task.MessageStarted)["at"], &at); err != nil || at < sent-1000 || at > time.Now().UnixMilli() {
		t.Fatalf("at = %d, %v", at, err)
	}
	var outcome json.RawMessage
	for {
		message, err := p.next()
		if err != nil {
			t.Fatal(err)
		}
		if text(message["type"]) == `"completed"` {
			outcome = message["outcome"]
			break
		}
		if text(message["type"]) != `"phase"` {
			t.Fatalf("message = %s", encode(t, message))
		}
	}
	equalJSON(t, "error", field(t, outcome, "error"), nil)
	equalJSON(t, "terminated", field(t, outcome, "terminated"), true)
	checks := field(t, field(t, outcome, "result"), "checks")
	var parsed []contract.RuntimeCheckResultCheck
	if err := json.Unmarshal(checks, &parsed); err != nil || len(parsed) != 1 || parsed[0].Status != contract.ProbeReceiptBaseStatusPassed {
		t.Fatalf("checks = %s", checks)
	}
	p.ended()
}

func TestRefusesAGatewayOutsideTheLoopbackV1RouteAndStops(t *testing.T) {
	f := newFixture(t)
	p := serve(t, Options{})
	p.boot(workLaunch(f, checkInput([]string{"/bin/true"}, 60_000)))
	p.expect(task.MessageReady)
	p.send(map[string]any{"type": task.MessageRun, "baseUrl": "http://attacker.example/v1"})
	if active := expectFailure(t, p, "cancelled"); active != 0 {
		t.Fatalf("activeMs = %d", active)
	}
	p.ended()
}

func TestAcceptsOnlyAPlainLoopbackGatewayAtItsV1Route(t *testing.T) {
	for url, want := range map[string]bool{
		"http://127.0.0.1:43123/v1":       true,
		"HTTP://127.0.0.1:43123/v1":       true,
		"http://127.0.0.1/v1":             true,
		"http://127.0.0.1:43123/v1?x=1#y": true,
		"http://:@127.0.0.1:43123/v1":     true,
		"https://127.0.0.1:43123/v1":      false,
		"http://localhost:43123/v1":       false,
		"http://127.0.0.2:43123/v1":       false,
		"http://[::1]:43123/v1":           false,
		"http://[127.0.0.1]:43123/v1":     false,
		"http://user@127.0.0.1:43123/v1":  false,
		"http://:secret@127.0.0.1/v1":     false,
		"http://127.0.0.1:43123/v1/":      false,
		"http://127.0.0.1:43123/":         false,
		"http://127.0.0.1:43123/v2":       false,
		"http://127.0.0.1:43123/%761":     false,
		"http://127.0.0.1:99999/v1":       false,
		"http://127.0.0.1:43123/v1 x":     false,
		"127.0.0.1:43123/v1":              false,
		"":                                false,
	} {
		if got := loopbackGateway(url); got != want {
			t.Errorf("loopbackGateway(%q) = %v, want %v", url, got, want)
		}
	}
}

func TestStopsTheRunningWorkOnACancelOrder(t *testing.T) {
	f := newFixture(t)
	p := serve(t, Options{})
	p.boot(workLaunch(f, checkInput([]string{"/bin/sh", "-c", holdMarker}, 60_000)))
	p.expect(task.MessageReady)
	p.send(map[string]any{"type": task.MessageRun, "baseUrl": gateway})
	p.expect(task.MessageStarted)
	pid := f.held(t)
	p.send(map[string]any{"type": task.MessageCancel})
	var outcome json.RawMessage
	for outcome == nil {
		message, err := p.next()
		if err != nil {
			t.Fatal(err)
		}
		outcome = message["outcome"]
	}
	equalJSON(t, "error", field(t, outcome, "error"), "cancelled")
	equalJSON(t, "terminated", field(t, outcome, "terminated"), true)
	var active int64
	if err := json.Unmarshal(field(t, outcome, "activeMs"), &active); err != nil || active <= 0 {
		t.Fatalf("activeMs = %d, %v", active, err)
	}
	p.ended()
	if !gone(pid) {
		t.Fatal("the held check still runs")
	}
}

func TestStopsBeforeTheWorkWhenCancelledWhileWaitingForItsGateway(t *testing.T) {
	f := newFixture(t)
	p := serve(t, Options{})
	p.boot(workLaunch(f, checkInput([]string{"/bin/true"}, 60_000)))
	p.expect(task.MessageReady)
	p.send(map[string]any{"type": task.MessageCancel})
	if active := expectFailure(t, p, "cancelled"); active != 0 {
		t.Fatalf("activeMs = %d", active)
	}
	p.ended()
}

func TestStopsTheWorkWhenItsContextEnds(t *testing.T) {
	f := newFixture(t)
	p := serve(t, Options{})
	p.boot(workLaunch(f, checkInput([]string{"/bin/sh", "-c", holdMarker}, 60_000)))
	p.expect(task.MessageReady)
	p.send(map[string]any{"type": task.MessageRun, "baseUrl": gateway})
	p.expect(task.MessageStarted)
	pid := f.held(t)
	// A termination signal ends the worker's context.
	p.cancel()
	for {
		message, err := p.next()
		if err != nil {
			t.Fatal(err)
		}
		if outcome, ok := message["outcome"]; ok {
			equalJSON(t, "error", field(t, outcome, "error"), "cancelled")
			break
		}
	}
	p.ended()
	if !gone(pid) {
		t.Fatal("the held check still runs")
	}
}

func TestStopsTheWorkAndEndsWhenTheChannelDisconnects(t *testing.T) {
	f := newFixture(t)
	p := serve(t, Options{})
	p.boot(workLaunch(f, checkInput([]string{"/bin/sh", "-c", holdMarker}, 60_000)))
	p.expect(task.MessageReady)
	p.send(map[string]any{"type": task.MessageRun, "baseUrl": gateway})
	p.expect(task.MessageStarted)
	pid := f.held(t)
	p.conn.Close()
	select {
	case <-p.done:
	case <-time.After(30 * time.Second):
		t.Fatal("the worker kept running after its channel ended")
	}
	if !gone(pid) {
		t.Fatal("the held check still runs")
	}
}

func TestEndsWithoutWorkWhenTheChannelDisconnectsBeforeItsLaunch(t *testing.T) {
	p := serve(t, Options{})
	p.expect(task.MessageBoot)
	p.conn.Close()
	select {
	case <-p.done:
	case <-time.After(10 * time.Second):
		t.Fatal("the worker kept running after its channel ended")
	}
}

func TestReportsAnExhaustedBudgetOnceTheWorkUsedItsAllowance(t *testing.T) {
	f := newFixture(t)
	p := serve(t, Options{})
	p.boot(workLaunch(f, checkInput([]string{"/bin/sh", "-c", holdMarker}, 1_000)))
	p.expect(task.MessageReady)
	p.send(map[string]any{"type": task.MessageRun, "baseUrl": gateway})
	var outcome json.RawMessage
	for outcome == nil {
		message, err := p.next()
		if err != nil {
			t.Fatal(err)
		}
		outcome = message["outcome"]
	}
	equalJSON(t, "error", field(t, outcome, "error"), "budget_exhausted")
	equalJSON(t, "terminated", field(t, outcome, "terminated"), true)
	var active int64
	if err := json.Unmarshal(field(t, outcome, "activeMs"), &active); err != nil || active < 1_000 {
		t.Fatalf("activeMs = %d, %v", active, err)
	}
	p.ended()
}

func TestDecidesTheRoundsErrorFromItsCancellationBudgetAndInterruption(t *testing.T) {
	remaining := 100.0
	check := contract.RuntimeInput{Kind: contract.KindCheck, RemainingMS: &remaining}
	perform := contract.RuntimeInput{Kind: contract.Perform, Work: &contract.RuntimeWorkInput{RemainingMS: 50}}
	interrupted := true
	work := runner.Result{Work: &contract.RuntimeWorkResult{Interrupted: &interrupted}}
	uninterrupted := runner.Result{Work: &contract.RuntimeWorkResult{}}
	checked := runner.Result{Check: &contract.RuntimeCheckResult{}}
	for _, item := range []struct {
		label   string
		aborted bool
		active  int64
		input   contract.RuntimeInput
		result  runner.Result
		want    contract.RuntimeError
	}{
		{"cancelled first", true, 500, perform, work, contract.RuntimeErrorCancelled},
		{"a perform's allowance", false, 50, perform, work, contract.RuntimeErrorBudgetExhausted},
		{"a check's allowance", false, 100, check, checked, contract.RuntimeErrorBudgetExhausted},
		{"interrupted work", false, 49, perform, work, contract.InvalidInput},
		{"completed work", false, 49, perform, uninterrupted, ""},
		{"a check within its allowance", false, 99, check, checked, ""},
		{"a check without an allowance", false, 1 << 40, contract.RuntimeInput{Kind: contract.KindCheck}, checked, ""},
	} {
		got := roundError(item.aborted, item.active, item.input, item.result)
		if (got == nil && item.want != "") || (got != nil && *got != item.want) {
			t.Errorf("%s: error = %v, want %q", item.label, got, item.want)
		}
	}
}

func TestReportsTheModelProcessesQuietTimeAndAppliesAStallOrderToTheWaitingOne(t *testing.T) {
	own, other := socketPair(t)
	defer own.Close()
	s := newSession(other, Options{})
	defer s.channel.close()
	p := &peer{t: t, conn: own, reader: bufio.NewReader(own)}
	stopped := make(chan time.Duration, 4)
	end := s.watch.Begin(func(minimum time.Duration) { stopped <- minimum })
	equalJSON(t, "event", p.expect(task.MessageModel)["event"], watch.Waiting)
	// A stall order whose quiet time is no number is not one.
	s.handle([]byte(`{"type":"stall","quietMs":"0"}`))
	s.handle([]byte(`{"type":"stall"}`))
	select {
	case <-stopped:
		t.Fatal("a malformed stall order stopped the process")
	case <-time.After(100 * time.Millisecond):
	}
	// The process stayed quiet for less than the order's time: it keeps running.
	s.handle([]byte(`{"type":"stall","quietMs":60000}`))
	select {
	case <-stopped:
		t.Fatal("a process quiet for less than the order stopped")
	case <-time.After(100 * time.Millisecond):
	}
	s.handle([]byte(`{"type":"stall","quietMs":0}`))
	select {
	case minimum := <-stopped:
		if minimum != 0 {
			t.Fatalf("minimum = %v", minimum)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("the stall order never reached the waiting process")
	}
	end()
	equalJSON(t, "event", p.expect(task.MessageModel)["event"], watch.Idle)
}

func TestUsesTheImagesOntologyValidatorUnlessGivenOne(t *testing.T) {
	if got := (Options{}).ontologyValidator(); got != ImageOntologyValidator {
		t.Fatalf("validator = %q", got)
	}
	if got := (Options{OntologyValidator: "/x/ontology-check.mjs"}).ontologyValidator(); got != "/x/ontology-check.mjs" {
		t.Fatalf("validator = %q", got)
	}
	if !strings.HasSuffix(ImageOntologyValidator, "/packages/runner/assets/ontology-check.mjs") {
		t.Fatalf("validator = %q", ImageOntologyValidator)
	}
}
