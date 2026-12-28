package runner

import (
	"context"
	"net"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/runtime/hooks"
	"github.com/haandol/milo/server/internal/runtime/process"
)

// The workspace hooks of a change round around Codex.

func dependencyCheck(node string) contract.Check {
	return contract.Check{Name: "uses the hook-installed dependency", Command: []string{node, "-e",
		`if(require("./node_modules/dep/index.js")!=="dep"||require("node:fs").readFileSync("answer.txt","utf8")!=="after")process.exit(1)`}}
}

type hookWorkOptions struct {
	noWorkflow bool
	checks     []contract.Check
}

func hookWork(t *testing.T, hooks map[string]any, options hookWorkOptions) contract.RuntimeWorkInput {
	node := nodePath(t)
	checks := options.checks
	if checks == nil {
		checks = []contract.Check{dependencyCheck(node)}
	}
	profile := merge(entity("profile"), map[string]any{
		"name": "Hooks", "checks": checks, "requiredCi": []any{}, "limits": map[string]any{"activeMs": 60_000, "rounds": 3},
		"stages": []any{"change"}, "harnessInstructions": "", "extensions": []any{}, "compatible": true, "validated": true,
		"parentId": nil, "factory": map[string]any{"hooks": hooks},
	})
	if !options.noWorkflow {
		profile["workflow"] = defaultChangeWorkflow(checks)
	}
	return decode[contract.RuntimeWorkInput](t, map[string]any{
		"run": merge(entity("hook-work"), map[string]any{
			"kind": "change", "requestId": nil, "logicalKey": "hooks", "actorId": "actor", "originalActorId": "actor", "resumedBy": []any{},
			"status": "running", "stage": "change", "reason": nil, "sourceSha": strings.Repeat("a", 40), "baselineId": "baseline",
			"ontologyId": nil, "profile": profile, "decisionIds": []any{}, "decisionRevisions": []any{}, "basis": "fixture",
			"activeMs": 0, "rounds": 1, "activeSince": 1, "cancelRequested": false, "predecessorId": nil, "changes": []any{},
			"checks": []any{}, "attempts": []any{}, "model": nil, "toolVersion": nil, "usage": nil, "resultId": nil,
			"execution": map[string]any{"stallMs": 300_000, "readTimeoutMs": 5_000, "maxTurns": 1},
		}),
		"remainingMs": 60_000,
		"project": merge(entity("project"), map[string]any{
			"name": "Hooks", "status": "active", "profileId": "profile", "baselineId": "baseline", "ontologyEnabled": false, "authorityEpoch": 1,
		}),
		"snapshot": map[string]any{"sha": strings.Repeat("a", 40), "complete": true, "files": []any{
			snapshotFile("answer.txt", "before"), snapshotFile("package-lock.json", "original-lock"),
		}},
		"request":   map[string]any{"title": "Change the answer", "body": "Write after."},
		"decisions": []any{}, "ontology": nil, "previousFailure": nil,
	})
}

// hookName is the profile's name of the hook a script belongs to, in the hooks' order.
func hookName(hooks *contract.FactoryHooks, script string) string {
	for _, hook := range []struct {
		name   string
		script *string
	}{{"afterCreate", hooks.AfterCreate}, {"beforeRun", hooks.BeforeRun}, {"afterRun", hooks.AfterRun}, {"beforeRemove", hooks.BeforeRemove}} {
		if hook.script != nil && *hook.script == script {
			return hook.name
		}
	}
	return "unknown"
}

// hookHarness runs hooks through the real in-sandbox runner and the real supervisor proxy and checks as they
// are, on the host; its session runs turn and answers a change.
func hookHarness(t *testing.T, input contract.RuntimeWorkInput, turn func(workspace string), workspaceCache string) *harness {
	t.Helper()
	return hookHarnessWith(t, input, turn, harnessOptions{workspaceCache: workspaceCache})
}

// hookHarnessWith is hookHarness over a runner made with options, such as the hooks' egress.
func hookHarnessWith(t *testing.T, input contract.RuntimeWorkInput, turn func(workspace string), options harnessOptions) *harness {
	t.Helper()
	if turn == nil {
		turn = func(workspace string) { write(t, filepath.Join(workspace, "answer.txt"), "after") }
	}
	h := newHarness(t, options)
	hooks := &contract.FactoryHooks{}
	if input.Run.Profile.Factory != nil && input.Run.Profile.Factory.Hooks != nil {
		hooks = input.Run.Profile.Factory.Hooks
	}
	h.iso.commandFn = func(ctx context.Context, call commandCall) (process.Result, error) {
		h.iso.record(call)
		if isHookRunner(call.argv) {
			h.iso.event("hook:" + hookName(hooks, call.argv[4]))
			if !call.opts.Loopback {
				t.Error("a hook runs without its loopback")
			}
		} else {
			h.iso.event("check")
		}
		return h.iso.host(ctx, call)
	}
	h.iso.sessionFn = inProcessAppServer(func(call inProcessTurn) (inProcessAnswer, error) {
		h.iso.event("model")
		turn(call.workspace)
		var answer any = changeAnswer("Changed.")
		if input.Run.Profile.Workflow != nil {
			answer = map[string]any{"candidate": changeAnswer("Changed."), "artifacts": []any{}}
		}
		return inProcessAnswer{answer: answer, usage: usage(2, 1)}, nil
	})
	return h
}

func (h *harness) round(input contract.RuntimeWorkInput) *contract.RuntimeWorkResult {
	h.t.Helper()
	return h.performAny(input)
}

func installation() map[string]any {
	return map[string]any{
		"afterCreate":  `mkdir -p node_modules/dep node_modules/.bin && printf 'module.exports = "dep"' > node_modules/dep/index.js && ln -s ../dep/index.js node_modules/.bin/dep && printf locked-by-hook > package-lock.json`,
		"beforeRun":    "mkdir -p .cache && printf warm > .cache/state",
		"afterRun":     "printf done > after-run.txt && printf changed-after-run > answer.txt",
		"beforeRemove": "printf bye > before-remove.txt",
	}
}

// cachedHooks install into ignored paths only, so a request's cached workspace stays its start point.
func cachedHooks() map[string]any {
	return map[string]any{
		"afterCreate":  `mkdir -p node_modules/dep && printf 'module.exports = "dep"' > node_modules/dep/index.js`,
		"beforeRun":    "mkdir -p .cache && printf warm > .cache/state",
		"afterRun":     "printf done > after-run.txt",
		"beforeRemove": "printf bye > before-remove.txt",
	}
}

func cachedWork(t *testing.T, hooks map[string]any) contract.RuntimeWorkInput {
	input := hookWork(t, hooks, hookWorkOptions{})
	input.Snapshot.Files = decode[[]contract.RuntimeSnapshotFile](t, []any{
		snapshotFile(".gitignore", "node_modules/\n.cache/\nafter-run.txt\nbefore-remove.txt\n"), snapshotFile("answer.txt", "before"),
	})
	input.Run.RequestID = pointer("request-1")
	return input
}

func nextRound(t *testing.T, input contract.RuntimeWorkInput, changes []contract.Change, summary string) contract.RuntimeWorkInput {
	next := decode[contract.RuntimeWorkInput](t, input)
	if changes != nil {
		next.Run.Changes = decode[[]contract.RuntimeWorkInputRunChange](t, changes)
	}
	next.Run.Attempts = decode[[]contract.RuntimeWorkInputRunAttempt](t, []any{map[string]any{"round": 1, "checks": []any{}, "summary": summary}})
	return next
}

func hookSteps(result *contract.RuntimeWorkResult) []any {
	steps := []any{}
	for _, hook := range result.Hooks {
		steps = append(steps, []any{string(hook.Hook), string(hook.Status)})
	}
	return steps
}

func TestRunsAfterCreateOnlyWhenTheRequestsWorkspaceIsMadeAndKeepsItForTheNextRoundWithoutBeforeRemove(t *testing.T) {
	cache := directory(t)
	input := cachedWork(t, cachedHooks())
	first := hookHarness(t, input, nil, cache)
	one := first.round(input)
	equal(t, "first events", first.iso.recorded(), []string{"hook:afterCreate", "hook:beforeRun", "model", "check", "hook:afterRun"})
	equal(t, "first workspace", one.Workspace, map[string]any{"state": "created"})
	matches(t, "first changes", one.Candidate.Changes, []any{map[string]any{"path": "answer.txt", "content": "after"}})
	next := nextRound(t, input, one.Candidate.Changes, "Changed.")
	// The next round's check passes only because the dependency afterCreate installed is still there.
	second := hookHarness(t, next, nil, cache)
	two := second.round(next)
	equal(t, "second events", second.iso.recorded(), []string{"hook:beforeRun", "model", "check", "hook:afterRun"})
	equal(t, "second workspace", two.Workspace, map[string]any{"state": "reused"})
	matches(t, "second candidate", two.Candidate, map[string]any{
		"kind": "change", "changes": []any{map[string]any{"path": "answer.txt", "content": "after"}}, "checks": []any{map[string]any{"status": "passed"}},
	})
	// A cache that is no longer the start point is removed after beforeRemove and prepared again.
	write(t, filepath.Join(cache, "workspace", "answer.txt"), "tampered")
	third := hookHarness(t, next, nil, cache)
	three := third.round(next)
	equal(t, "third events", third.iso.recorded(), []string{"hook:beforeRemove", "hook:afterCreate", "hook:beforeRun", "model", "check", "hook:afterRun"})
	equal(t, "third workspace", three.Workspace, map[string]any{"state": "rebuilt", "reason": "mismatch"})
	names := []string{}
	for _, hook := range three.Hooks {
		names = append(names, string(hook.Hook))
	}
	equal(t, "third hooks", names, []string{"beforeRemove", "afterCreate", "beforeRun", "afterRun"})
}

func TestMakesTheWorkspaceAgainAfterCreateFirstAfterARoundWhoseAfterCreateFailed(t *testing.T) {
	cache := directory(t)
	marker := filepath.Join(cache, "failed-once")
	hooks := cachedHooks()
	// The installation fails the first time only, as a flaky registry would.
	hooks["afterCreate"] = "if [ ! -e " + marker + " ]; then touch " + marker + "; exit 1; fi; " + cachedHooks()["afterCreate"].(string)
	input := cachedWork(t, hooks)
	first := hookHarness(t, input, nil, cache)
	one := first.round(input)
	equal(t, "first events", first.iso.recorded(), []string{"hook:afterCreate"})
	found := false
	for _, step := range hookSteps(one) {
		found = found || text(t, step) == `["afterCreate","failed"]`
	}
	if !found {
		t.Fatalf("hooks = %s", text(t, one.Hooks))
	}
	next := nextRound(t, input, nil, "The hook failed.")
	second := hookHarness(t, next, nil, cache)
	two := second.round(next)
	equal(t, "second workspace", two.Workspace, map[string]any{"state": "rebuilt", "reason": "mismatch"})
	equal(t, "second events", second.iso.recorded()[:2], []string{"hook:beforeRemove", "hook:afterCreate"})
	matches(t, "second candidate", two.Candidate, map[string]any{"kind": "change", "checks": []any{map[string]any{"status": "passed"}}})
}

func TestRecordsTheCacheUseOfAProfileWithoutWorkspaceHooksSoItsRequestCanRemoveIt(t *testing.T) {
	cache := directory(t)
	input := cachedWork(t, cachedHooks())
	input.Run.Profile.Factory = nil
	input.Run.Profile.Checks = []contract.Check{}
	one := hookHarness(t, input, nil, cache).round(input)
	equal(t, "first workspace", one.Workspace, map[string]any{"state": "created"})
	next := nextRound(t, input, one.Candidate.Changes, "Changed.")
	// A file Git would track that the start point lacks: the next round makes the workspace again.
	write(t, filepath.Join(cache, "workspace", "stray.txt"), "x")
	two := hookHarness(t, next, nil, cache).round(next)
	equal(t, "second workspace", two.Workspace, map[string]any{"state": "rebuilt", "reason": "mismatch"})
}

func TestRunsTheFourHooksInOrderAroundCodexAndKeepsHookOnlyFilesOutOfTheCandidate(t *testing.T) {
	for _, workflow := range []bool{true, false} {
		t.Run(map[bool]string{false: "without a workflow", true: "with a workflow"}[workflow], func(t *testing.T) {
			node := nodePath(t)
			input := hookWork(t, installation(), hookWorkOptions{noWorkflow: !workflow})
			f := hookHarness(t, input, nil, "")
			result := f.round(input)
			equal(t, "events", f.iso.recorded(), []string{"hook:afterCreate", "hook:beforeRun", "model", "check", "hook:afterRun", "hook:beforeRemove"})
			absent(t, result, "interrupted")
			// The registered check used the dependency the hook installed; neither the dependency, its symlink,
			// the hook's lockfile rewrite nor anything afterRun wrote is part of the change.
			matches(t, "candidate", result.Candidate, map[string]any{
				"kind":    "change",
				"changes": []any{map[string]any{"path": "answer.txt", "content": "after"}},
				"checks":  []any{map[string]any{"name": dependencyCheck(node).Name, "status": "passed", "exitCode": 0}},
			})
			equal(t, "hooks", hookSteps(result), []any{
				[]any{"afterCreate", "passed"}, []any{"beforeRun", "passed"}, []any{"afterRun", "passed"}, []any{"beforeRemove", "passed"},
			})
			for _, hook := range result.Hooks {
				if hook.DurationMS < 0 {
					t.Fatalf("duration = %d", hook.DurationMS)
				}
			}
			equal(t, "usage", result.Usage, map[string]any{"inputTokens": 2, "outputTokens": 1, "totalTokens": 3, "turns": 1})
		})
	}
}

func TestKeepsAHookChangedTrackedFileOnceCodexChangesIt(t *testing.T) {
	input := hookWork(t, installation(), hookWorkOptions{noWorkflow: true})
	f := hookHarness(t, input, func(workspace string) {
		write(t, filepath.Join(workspace, "answer.txt"), "after")
		write(t, filepath.Join(workspace, "package-lock.json"), "locked-by-codex")
	}, "")
	result := f.round(input)
	changes := []any{}
	for _, change := range result.Candidate.Changes {
		changes = append(changes, []any{change.Path, *change.Content})
	}
	equal(t, "changes", changes, []any{[]any{"answer.txt", "after"}, []any{"package-lock.json", "locked-by-codex"}})
}

func TestEndsTheRoundWithoutCodexWhenAfterCreateFailsKeepingEarlierRoundChangesAndTheEvidence(t *testing.T) {
	input := hookWork(t, map[string]any{
		"afterCreate":  "printf partial > partial.txt; echo install failed; exit 3",
		"beforeRun":    "true # before run",
		"beforeRemove": "true # before remove",
	}, hookWorkOptions{})
	input.Run.Changes = decode[[]contract.RuntimeWorkInputRunChange](t, []any{map[string]any{"path": "answer.txt", "content": "previous round", "encoding": "utf8"}})
	f := hookHarness(t, input, nil, "")
	result := f.round(input)
	if len(f.iso.sessions()) != 0 {
		t.Fatal("Codex started")
	}
	equal(t, "events", f.iso.recorded(), []string{"hook:afterCreate", "hook:beforeRemove"})
	absent(t, result, "interrupted")
	matches(t, "candidate", result.Candidate, map[string]any{
		"kind": "change", "changes": []any{map[string]any{"path": "answer.txt", "content": "previous round"}}, "checks": []any{},
	})
	contains(t, "summary", *result.Candidate.Summary, "afterCreate")
	if len(result.Candidate.Changes) != 1 {
		t.Fatalf("changes = %d", len(result.Candidate.Changes))
	}
	matches(t, "hooks", result.Hooks, []any{
		map[string]any{"hook": "afterCreate", "status": "failed", "output": "install failed\n"},
		map[string]any{"hook": "beforeRemove", "status": "passed"},
	})
	equal(t, "usage", result.Usage, map[string]any{"inputTokens": 0, "outputTokens": 0, "totalTokens": 0, "turns": 0})
}

func TestEndsTheRoundWithoutCodexWhenBeforeRunExceedsTheHookTimeLimit(t *testing.T) {
	input := hookWork(t, map[string]any{"beforeRun": "sleep 20", "timeoutMs": 300}, hookWorkOptions{})
	f := hookHarness(t, input, nil, "")
	started := time.Now()
	result := f.round(input)
	if time.Since(started) >= 10*time.Second {
		t.Fatal("the hook ran past its limit")
	}
	if len(f.iso.sessions()) != 0 {
		t.Fatal("Codex started")
	}
	matches(t, "hooks", result.Hooks, []any{map[string]any{"hook": "beforeRun", "status": "timed_out"}})
	matches(t, "candidate", result.Candidate, map[string]any{"kind": "change", "changes": []any{}, "checks": []any{}})
	contains(t, "summary", *result.Candidate.Summary, "timed out")
}

func TestRecordsAFailedAfterRunOrBeforeRemoveWithoutChangingTheResult(t *testing.T) {
	hooks := merge(installation(), map[string]any{"afterRun": "echo cleanup failed >&2; exit 1", "beforeRemove": "exit 2"})
	input := hookWork(t, hooks, hookWorkOptions{})
	result := hookHarness(t, input, nil, "").round(input)
	absent(t, result, "interrupted")
	matches(t, "candidate", result.Candidate, map[string]any{"checks": []any{map[string]any{"status": "passed"}}, "changes": []any{map[string]any{"path": "answer.txt"}}})
	matches(t, "later hooks", result.Hooks[2:], []any{
		map[string]any{"hook": "afterRun", "status": "failed", "output": "cleanup failed\n"},
		map[string]any{"hook": "beforeRemove", "status": "failed"},
	})
}

func TestRecordsTheHooksOfARoundThatRanOutOfTimeOrWasCancelledAsNotRun(t *testing.T) {
	hooks := map[string]any{"afterRun": "printf done > after-run.txt", "beforeRemove": "true"}
	for _, name := range []string{"out of time", "cancelled"} {
		t.Run(name, func(t *testing.T) {
			input := hookWork(t, hooks, hookWorkOptions{})
			clock := &fakeClock{}
			ctx, cancel := context.WithCancel(context.Background())
			defer cancel()
			f := hookHarness(t, input, func(workspace string) {
				write(t, filepath.Join(workspace, "answer.txt"), "after")
				if name == "cancelled" {
					cancel()
				} else {
					clock.set(float64(input.RemainingMS) + 1)
				}
			}, "")
			f.runner.now = clock.now
			result, err := f.run(ctx, contract.RuntimeInput{Kind: contract.Perform, Work: &input})
			if err != nil || result.Work == nil {
				t.Fatalf("result %+v, %v", result, err)
			}
			equal(t, "events", f.iso.recorded(), []string{"model"})
			matches(t, "result", result.Work, map[string]any{"interrupted": true, "hooks": []any{
				map[string]any{"hook": "afterRun", "status": "timed_out", "durationMs": 0, "output": "", "notRun": true},
				map[string]any{"hook": "beforeRemove", "status": "timed_out", "durationMs": 0, "output": "", "notRun": true},
			}})
		})
	}
}

func TestRoundHooksReachAPublicNameOnlyThroughTheFilteringProxyAndTheChecksReadWhatTheyFetched(t *testing.T) {
	node := nodePath(t)
	origin := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) { w.Write([]byte("registry-ok")) }))
	t.Cleanup(origin.Close)
	var mu sync.Mutex
	var dialled []string
	egress := hooks.Egress{
		Resolve: func(_ context.Context, host string) ([]string, error) {
			switch host {
			case "registry.example.test":
				return []string{public}, nil
			case "internal.example.test":
				return []string{"10.0.0.8"}, nil
			}
			return nil, nil
		},
		Dial: func(ctx context.Context, address string, _ int) (net.Conn, error) {
			mu.Lock()
			dialled = append(dialled, address)
			mu.Unlock()
			var dialer net.Dialer
			return dialer.DialContext(ctx, "tcp", origin.Listener.Addr().String())
		},
	}
	fetch := func(url, file string) string {
		return strconv.Quote(node) + ` -e 'require("http").get(` + strconv.Quote(url) +
			`,r=>{let b="";r.on("data",c=>b+=c);r.on("end",()=>{require("fs").writeFileSync(` + strconv.Quote(file) +
			`,r.statusCode+" "+b);console.log(r.statusCode)})})'`
	}
	check := contract.Check{Name: "reads what the hook fetched", Command: []string{node, "-e",
		`const fs=require("node:fs");if(fs.readFileSync("fetched.txt","utf8")!=="200 registry-ok"||fs.readFileSync("answer.txt","utf8")!=="after")process.exit(1)`}}
	input := hookWork(t, map[string]any{
		"afterCreate": fetch("http://registry.example.test/pkg", "fetched.txt"),
		"beforeRun": strings.Join([]string{
			fetch("http://169.254.169.254/latest/meta-data/", "metadata.txt"),
			fetch("http://169.254.170.2/v2/credentials", "credentials.txt"),
			fetch("http://internal.example.test/", "internal.txt"),
			"env > hook-env.txt",
		}, " && "),
	}, hookWorkOptions{checks: []contract.Check{check}})
	t.Setenv("AWS_SECRET_ACCESS_KEY", "never-in-a-hook")
	result := hookHarnessWith(t, input, nil, harnessOptions{egress: egress}).round(input)
	steps := []any{}
	for _, hook := range result.Hooks {
		steps = append(steps, []any{string(hook.Hook), string(hook.Status), hook.Output})
	}
	equal(t, "hooks", steps, []any{[]any{"afterCreate", "passed", "200\n"}, []any{"beforeRun", "passed", "403\n403\n403\n"}})
	equal(t, "dialled", dialled, []string{public})
	// The check read the hook's download without any network; the download itself is not a change.
	matches(t, "candidate", result.Candidate, map[string]any{
		"checks": []any{map[string]any{"status": "passed"}}, "changes": []any{map[string]any{"path": "answer.txt"}},
	})
}

// The runner's boundaries around a model's candidate.

func fixtureWork(t *testing.T, kind string) contract.RuntimeWorkInput {
	node := nodePath(t)
	return decode[contract.RuntimeWorkInput](t, map[string]any{
		"run": merge(entity("fixture-work"), map[string]any{
			"projectId": "fixture-project", "kind": kind, "requestId": nil, "logicalKey": "fixture", "actorId": "user", "originalActorId": "user",
			"resumedBy": []any{}, "status": "running", "stage": kind, "reason": nil, "sourceSha": strings.Repeat("a", 40), "baselineId": nil,
			"ontologyId": nil,
			"profile": merge(entity("fixture-work"), map[string]any{
				"projectId": "fixture-project", "name": "Fixture", "checks": []any{answerCheck(node)}, "requiredCi": []any{},
				"limits": map[string]any{"activeMs": 5_000, "rounds": 3}, "stages": []any{kind}, "harnessInstructions": "",
				"extensions": []any{}, "compatible": true, "validated": true, "parentId": nil,
			}),
			"decisionIds": []any{}, "decisionRevisions": []any{}, "basis": "fixture", "activeMs": 0, "rounds": 1, "activeSince": 1,
			"cancelRequested": false, "predecessorId": nil, "changes": []any{}, "checks": []any{}, "attempts": []any{},
			"model": nil, "toolVersion": nil, "usage": nil, "resultId": nil,
		}),
		"remainingMs": 5_000,
		"project": merge(entity("fixture-project"), map[string]any{
			"name": "Fixture", "status": "active", "profileId": "fixture-work", "baselineId": nil, "ontologyEnabled": false, "authorityEpoch": 1,
		}),
		"snapshot":  map[string]any{"sha": strings.Repeat("a", 40), "complete": true, "files": []any{snapshotFile("answer.txt", "before")}},
		"request":   map[string]any{"title": "Update answer", "body": "Change before to after."},
		"decisions": []any{}, "ontology": nil, "previousFailure": nil,
	})
}

var verifiedCandidate = changeAnswer("Verified candidate.")

func TestDerivesChangesFromTheRealTreeAndRunsRegisteredChecksWithoutTrustingModelChecks(t *testing.T) {
	h := newHarness(t, harnessOptions{})
	h.runner.opts.Readiness.ModelConfigured = false
	// The modifying round talks to the app-server; this stand-in answers its one turn.
	h.iso.sessionFn = inProcessAppServer(func(call inProcessTurn) (inProcessAnswer, error) {
		write(t, filepath.Join(call.workspace, "answer.txt"), "after")
		return inProcessAnswer{answer: merge(verifiedCandidate, map[string]any{
			"changes": []any{map[string]any{"path": "invented.txt", "content": "fake", "encoding": "utf8"}},
			"checks":  []any{map[string]any{"name": "model says passed", "command": []any{}, "status": "passed", "exitCode": 0, "durationMs": 0, "summary": "fake"}},
		})}, nil
	})
	h.iso.commandFn = func(ctx context.Context, call commandCall) (process.Result, error) {
		h.iso.record(call)
		return process.Run(ctx, call.argv[0], call.argv[1:], process.Options{Dir: call.workspace, Timeout: call.opts.Timeout})
	}
	result := h.performAny(fixtureWork(t, "change"))
	matches(t, "candidate", result.Candidate, map[string]any{
		"kind": "change", "changes": []any{map[string]any{"path": "answer.txt", "content": "after"}},
		"checks": []any{map[string]any{"name": "actual answer", "status": "passed", "exitCode": 0}},
	})
	if len(h.iso.commands()) != 1 {
		t.Fatalf("commands = %d", len(h.iso.commands()))
	}
	notContains(t, "result", text(t, result), "invented.txt", "model says passed")
}

func TestInvalidatesChecksThatRewriteTheSourceUnderVerification(t *testing.T) {
	h := newHarness(t, harnessOptions{})
	h.iso.sessionFn = inProcessAppServer(func(inProcessTurn) (inProcessAnswer, error) {
		return inProcessAnswer{answer: verifiedCandidate}, nil
	})
	h.iso.commandFn = func(_ context.Context, call commandCall) (process.Result, error) {
		write(t, filepath.Join(call.workspace, "answer.txt"), "mutated by check")
		return completed(""), nil
	}
	result := h.performAny(fixtureWork(t, "change"))
	matches(t, "result", result, map[string]any{"interrupted": true, "candidate": map[string]any{"changes": []any{}, "checks": []any{}}})
}

func TestPreservesAValidCandidateAfterAPostModelDeadlineOrValidationFailure(t *testing.T) {
	for _, kind := range []string{"baseline", "ontology"} {
		t.Run(kind, func(t *testing.T) {
			partial := map[string]any{"kind": kind, "summary": "Observed coverage",
				"coverage": []any{map[string]any{"path": "answer.txt", "status": "unknown", "reason": "Needs review"}},
				"changes":  []any{}, "conflicts": []any{}, "toolVersion": "model-untrusted"}
			if kind == "ontology" {
				partial = map[string]any{"kind": kind, "turtle": "invalid vocabulary", "concepts": []any{}, "relations": []any{},
					"uncertainties": []any{"Needs validation"}, "toolVersion": "model-untrusted"}
			}
			ctx, cancel := context.WithCancel(context.Background())
			defer cancel()
			h := newHarness(t, harnessOptions{})
			h.iso.codexFn = func(context.Context, codexCall) (process.Result, error) {
				if kind == "baseline" {
					cancel()
				}
				return oneShot(t, partial, 5, 7), nil
			}
			h.iso.commandFn = func(context.Context, commandCall) (process.Result, error) {
				return process.Result{Code: pointer(1), Terminated: true}, nil
			}
			result, err := h.run(ctx, contract.RuntimeInput{Kind: contract.Perform, Work: pointer(fixtureWork(t, kind))})
			if err != nil {
				t.Fatalf("run: %v", err)
			}
			matches(t, "result", result.Work, map[string]any{
				"interrupted": true,
				"candidate":   map[string]any{"kind": kind, "toolVersion": toolVersion},
				"usage":       map[string]any{"inputTokens": 5, "outputTokens": 7},
			})
		})
	}
}
