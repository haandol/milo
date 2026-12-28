package runshandler

import (
	"errors"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/api/platform"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// pullState sets the delivered pull request's provider state.
func pullState(state string) func(kind string, record *jsjson.Object) {
	return func(kind string, record *jsjson.Object) {
		if kind == "pulls" {
			remote, _ := record.Object("remote")
			record.Set("remote", remote.Clone().Set("state", state))
		}
	}
}

// edits applies each edit in order.
func edits(all ...func(kind string, record *jsjson.Object)) func(kind string, record *jsjson.Object) {
	return func(kind string, record *jsjson.Object) {
		for _, edit := range all {
			edit(kind, record)
		}
	}
}

// changeRun edits the request's code work.
func changeRun(edit func(run *jsjson.Object)) func(kind string, record *jsjson.Object) {
	return func(kind string, record *jsjson.Object) {
		if kind == "runs" && text(record, "kind") == "change" {
			edit(record)
		}
	}
}

// factory sets the code work's adopted profile's factory hooks and, when given, tools.
func factory(hooks *jsjson.Object, tools *jsjson.Object) func(kind string, record *jsjson.Object) {
	return changeRun(func(run *jsjson.Object) {
		profile, _ := run.Object("profile")
		section, ok := profile.Object("factory")
		if !ok {
			section = jsjson.NewObject()
		}
		section = section.Clone().Set("hooks", hooks)
		if tools != nil {
			section.Set("tools", tools)
		}
		run.Set("profile", profile.Clone().Set("factory", section))
	})
}

func discard(t *testing.T, w *world) {
	t.Helper()
	if err := DiscardEndedWorkspaces(t.Context(), w.ctx); err != nil {
		t.Fatal(err)
	}
}

func (w *world) marker(t *testing.T) string {
	t.Helper()
	return asJSON(at(w.get(t, "requests", w.request), "workspaceDiscard"))
}

// tests/workspace-discard.test.ts: is removed once after the request merged, with the adopted profile hook.
func TestRemovesOnceAfterTheRequestMerged(t *testing.T) {
	open := newWorld(t, nil)
	discard(t, open)
	// Open work keeps its cache for the next round.
	if len(open.runner.calls) != 0 {
		t.Fatalf("open work: %v", open.runner.calls)
	}
	w := newWorld(t, pullState("merged"))
	before := w.get(t, "requests", w.request)
	discard(t, w)
	if len(w.runner.calls) != 1 || w.runner.calls[0].owner.ProjectID != w.project || w.runner.calls[0].owner.RequestID != w.request ||
		w.runner.calls[0].hook != "null" {
		t.Fatalf("calls: %+v", w.runner.calls)
	}
	// The record keeps its keys and their order and gains the removal last, without a new updatedAt.
	revision, _ := before.Number("revision")
	want := before.Clone().Set("revision", revision+1).
		Set("workspaceDiscard", jsjson.Obj("attempts", 1, "at", now, "discarded", true, "hook", nil))
	if got := asJSON(w.get(t, "requests", w.request)); got != asJSON(want) {
		t.Fatalf("request\n got %s\nwant %s", got, asJSON(want))
	}
	discard(t, w)
	if len(w.runner.calls) != 1 {
		t.Fatalf("removed again: %d calls", len(w.runner.calls))
	}
}

// tests/workspace-discard.test.ts: runs the before_remove hook the request was worked with.
func TestRunsTheBeforeRemoveHookTheRequestWasWorkedWith(t *testing.T) {
	w := newWorld(t, edits(pullState("closed"), factory(jsjson.Obj("beforeRemove", "docker compose down", "timeoutMs", 5_000), nil)))
	// The hook fails and prints a project secret: its result is kept, redacted and truncated.
	secret := "fixture-source-secret"
	w.runner.answers = []func() (*rt.RuntimeDiscard, error){func() (*rt.RuntimeDiscard, error) {
		return &rt.RuntimeDiscard{Discarded: true, Hook: &rt.HookResult{Hook: rt.BeforeRemove, Status: rt.HookResultStatusFailed,
			DurationMS: 12, Output: "compose: " + secret + " " + strings.Repeat("x", 20_000)}}, nil
	}}
	discard(t, w)
	if len(w.runner.calls) != 1 || w.runner.calls[0].hook != `{"script":"docker compose down","timeoutMs":5000}` {
		t.Fatalf("calls: %+v", w.runner.calls)
	}
	hook := at(w.get(t, "requests", w.request), "workspaceDiscard", "hook").(*jsjson.Object)
	output := text(hook, "output")
	if text(hook, "hook") != "beforeRemove" || text(hook, "status") != "failed" || at(hook, "durationMs") != 12.0 {
		t.Fatalf("hook: %s", asJSON(hook))
	}
	if jsjson.Length(output) >= 10_000 || strings.Contains(output, secret) || !strings.HasPrefix(output, "compose: ") {
		t.Fatalf("output %d: %.80s", jsjson.Length(output), output)
	}
}

// tests/workspace-discard.test.ts: runs the before_remove hook with the language tools the request was worked
// with, and keeps a failed installation.
func TestRunsTheHookWithTheLanguageToolsAndKeepsAFailedInstallation(t *testing.T) {
	w := newWorld(t, edits(pullState("closed"),
		factory(jsjson.Obj("beforeRemove", "python -m teardown", "timeoutMs", 5_000), jsjson.Obj("python", "3.13"))))
	w.runner.answers = []func() (*rt.RuntimeDiscard, error){func() (*rt.RuntimeDiscard, error) {
		return &rt.RuntimeDiscard{Discarded: true, Hook: &rt.HookResult{Hook: rt.HookResultHookInstallTools,
			Status: rt.HookResultStatusFailed, DurationMS: 7, Output: "registry unreachable"}}, nil
	}}
	discard(t, w)
	if len(w.runner.calls) != 1 || w.runner.calls[0].hook != `{"script":"python -m teardown","timeoutMs":5000,"tools":{"python":"3.13"}}` {
		t.Fatalf("calls: %+v", w.runner.calls)
	}
	want := `{"attempts":1,"at":1900000000000,"discarded":true,"hook":{"hook":"installTools","status":"failed","durationMs":7,"output":"registry unreachable"}}`
	if got := w.marker(t); got != want {
		t.Fatalf("marker %s", got)
	}
}

// A hook without its own timeout runs within the default hook timeout.
func TestRunsTheHookWithinTheDefaultTimeout(t *testing.T) {
	w := newWorld(t, edits(pullState("merged"), factory(jsjson.Obj("beforeRemove", "make clean"), nil)))
	discard(t, w)
	if len(w.runner.calls) != 1 || w.runner.calls[0].hook != `{"script":"make clean","timeoutMs":60000}` {
		t.Fatalf("calls: %+v", w.runner.calls)
	}
}

// tests/workspace-discard.test.ts: is removed once the code work finally failed with its rounds or active
// time used up.
func TestRemovesOnceTheCodeWorkFailedWithItsAllowanceUsedUp(t *testing.T) {
	for _, used := range []string{"rounds", "activeMs"} {
		t.Run(used, func(t *testing.T) {
			w := newWorld(t, changeRun(func(run *jsjson.Object) {
				limits := at(run, "profile", "limits").(*jsjson.Object)
				if budget, ok := run.Object("budget"); ok {
					limits, _ = budget.Object("limits")
				}
				limit, _ := limits.Number(used)
				run.Set("status", "failed").Set("stage", "checks_failed").Set(used, limit).Set("activeSince", nil)
			}))
			discard(t, w)
			if len(w.runner.calls) != 1 {
				t.Fatalf("%d calls", len(w.runner.calls))
			}
		})
	}
}

// A failure that stopped on the allowance itself ends the request; one whose usage is not on record ends
// nothing.
func TestAFailedCodeWorkEndsTheRequestOnlyWithItsAllowanceGone(t *testing.T) {
	exhausted := newWorld(t, changeRun(func(run *jsjson.Object) { run.Set("status", "failed").Set("stage", "budget_exhausted") }))
	discard(t, exhausted)
	if len(exhausted.runner.calls) != 1 {
		t.Fatalf("budget_exhausted: %d calls", len(exhausted.runner.calls))
	}
	unrecorded := newWorld(t, changeRun(func(run *jsjson.Object) {
		run.Set("status", "failed").Set("stage", "checks_failed").Set("rounds", 1.5).Set("activeMs", 1e12)
	}))
	discard(t, unrecorded)
	if len(unrecorded.runner.calls) != 0 {
		t.Fatalf("usage not on record: %d calls", len(unrecorded.runner.calls))
	}
	remaining := newWorld(t, changeRun(func(run *jsjson.Object) { run.Set("status", "failed").Set("stage", "checks_failed") }))
	discard(t, remaining)
	if len(remaining.runner.calls) != 0 {
		t.Fatalf("allowance left: %d calls", len(remaining.runner.calls))
	}
}

// tests/workspace-discard.test.ts: is removed once the request was cancelled.
func TestRemovesOnceTheRequestWasCancelled(t *testing.T) {
	w := newWorld(t, func(kind string, record *jsjson.Object) {
		if kind == "requests" {
			record.Set("state", "cancelled")
		}
	})
	discard(t, w)
	if len(w.runner.calls) != 1 {
		t.Fatalf("%d calls", len(w.runner.calls))
	}
}

// tests/workspace-discard.test.ts: leaves requests that never used a cache alone, and gives up after three
// unconfirmed removals.
func TestLeavesUncachedRequestsAndGivesUpAfterThreeUnconfirmedRemovals(t *testing.T) {
	off := newWorld(t, edits(pullState("merged"), changeRun(func(run *jsjson.Object) {
		for _, attempt := range at(run, "attempts").([]any) {
			attempt.(*jsjson.Object).Set("workspace", jsjson.Obj("state", "off"))
		}
	})))
	discard(t, off)
	if len(off.runner.calls) != 0 {
		t.Fatalf("uncached: %d calls", len(off.runner.calls))
	}
	w := newWorld(t, pullState("merged"))
	w.runner.answers = []func() (*rt.RuntimeDiscard, error){func() (*rt.RuntimeDiscard, error) {
		return nil, errors.New("The runtime was not ready.")
	}}
	for range 5 {
		discard(t, w)
	}
	if len(w.runner.calls) != 3 {
		t.Fatalf("%d calls", len(w.runner.calls))
	}
	if got := w.marker(t); got != `{"attempts":3,"at":1900000000000,"discarded":null,"hook":null}` {
		t.Fatalf("marker %s", got)
	}
}

// A removal the runner refuses as not ready (no free session, the runtime not ready) waits for a later pass
// without counting; a removal the runtime answered as not done is done with.
func TestARefusedRemovalWaitsWithoutCounting(t *testing.T) {
	w := newWorld(t, pullState("merged"))
	w.runner.answers = []func() (*rt.RuntimeDiscard, error){
		func() (*rt.RuntimeDiscard, error) { return nil, domain.NewError(domain.NotReady) },
		func() (*rt.RuntimeDiscard, error) { return nil, domain.NewError(domain.NotReady) },
		func() (*rt.RuntimeDiscard, error) { return &rt.RuntimeDiscard{Discarded: false}, nil },
	}
	for range 5 {
		discard(t, w)
	}
	if len(w.runner.calls) != 3 {
		t.Fatalf("%d calls", len(w.runner.calls))
	}
	if got := w.marker(t); got != `{"attempts":1,"at":1900000000000,"discarded":false,"hook":null}` {
		t.Fatalf("marker %s", got)
	}
}

// A reopened pull request works on in the same request: once that work ended too, its cache is removed again,
// whatever became of the earlier removal, and only once.
func TestRemovesAgainTheCacheOfWorkThatWentOnAfterTheRemoval(t *testing.T) {
	for _, earlier := range []struct {
		name      string
		discarded any
		attempts  int
	}{{"removed", true, 1}, {"given up", nil, 3}} {
		t.Run(earlier.name, func(t *testing.T) {
			marked := func(kind string, record *jsjson.Object) {
				if kind == "requests" {
					record.Set("workspaceDiscard", jsjson.Obj("attempts", earlier.attempts, "at", now-2_000, "discarded", earlier.discarded, "hook", nil))
				}
			}
			worked := func(at int) func(kind string, record *jsjson.Object) {
				return changeRun(func(run *jsjson.Object) { run.Set("updatedAt", at) })
			}
			before := newWorld(t, edits(pullState("merged"), marked, worked(now-3_000)))
			discard(t, before)
			if len(before.runner.calls) != 0 {
				t.Fatalf("removed without later work: %d calls", len(before.runner.calls))
			}
			w := newWorld(t, edits(pullState("merged"), marked, worked(now-1_000)))
			for range 2 {
				discard(t, w)
			}
			if len(w.runner.calls) != 1 {
				t.Fatalf("%d calls", len(w.runner.calls))
			}
			if got := w.marker(t); got != `{"attempts":1,"at":1900000000000,"discarded":true,"hook":null}` {
				t.Fatalf("marker %s", got)
			}
		})
	}
}

// Work of the request that may still run keeps its cache.
func TestKeepsTheCacheWhileWorkMayStillRun(t *testing.T) {
	for _, status := range []string{"queued", "running", "awaiting_user", "awaiting_external", "unknown"} {
		t.Run(status, func(t *testing.T) {
			w := newWorld(t, edits(pullState("merged"), changeRun(func(run *jsjson.Object) { run.Set("status", status) })))
			discard(t, w)
			if len(w.runner.calls) != 0 {
				t.Fatalf("%d calls", len(w.runner.calls))
			}
		})
	}
}

// A runner that removes no workspaces, and a context without a runner, leave every request as it is.
func TestARunnerWithoutRemovalChangesNothing(t *testing.T) {
	w := newWorld(t, pullState("merged"))
	for _, runner := range []runtimeplatform.Runner{plainRunner{}, nil} {
		c, err := platform.NewContext(platform.Dependencies{Store: w.store, Runner: runner, Now: func() int64 { return now }})
		if err != nil {
			t.Fatal(err)
		}
		if err := DiscardEndedWorkspaces(t.Context(), c); err != nil {
			t.Fatal(err)
		}
	}
	if marker := w.marker(t); marker != "null" {
		t.Fatalf("marker %s", marker)
	}
}

// plainRunner is a runner without workspace removal.
type plainRunner struct{ runtimeplatform.Runner }
