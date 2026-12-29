package control

import (
	"testing"

	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The token limits on the dispatcher's passes and the conductor's steps: a request's own limit, which ends its
// work like any used-up allowance, and the installation's rolling 24-hour cap, which only holds back new work.
// They start from the queued ticket work of tests/dispatch-ticks.test.ts, whose request's analysis is done.

const tlCase = "starts once its ticket read back is still in the work states"

const tlDayMS = 24 * 60 * 60 * 1000

// tlSpend records on the request's finished analysis the tokens a model result reported, its record written
// now; with lost, the analysis named a model but its usage is not on record.
func tlSpend(f *dtQueued, tokens float64, lost bool) {
	f.t.Helper()
	analysis := f.one("runs", "the request's analysis", func(record *jsjson.Object) bool {
		return textAt(record, "kind") == "analysis" && textAt(record, "requestId") == f.request
	})
	f.w.edit("runs", textAt(analysis, "id"), func(record *jsjson.Object) {
		usage := any(jsjson.Obj("inputTokens", tokens, "outputTokens", 0.0, "totalTokens", tokens))
		if lost {
			usage = nil
		}
		record.Set("model", "gpt-test").Set("toolVersion", "codex-test").Set("usage", usage).
			Set("updatedAt", float64(f.w.clock.Now()))
	})
}

func tlLimited(limit float64) worldOptions {
	return worldOptions{Configure: func(d *platform.Dependencies) { d.DailyTokenLimit = limit }}
}

// While the installation's runs recorded its daily cap within the last 24 hours, a pass starts no queued work
// and changes nothing of it; once that use is older than the window, the next pass starts it.
func TestNoNewWorkStartsWhileTheInstallationIsAtItsDailyTokenLimit(t *testing.T) {
	t.Parallel()
	f := dtQueuedCaseWith(t, tlCase, tlLimited(1_000))
	tlSpend(f, 1_000, false)
	before := asJSON(f.w.record("runs", f.queued))
	f.announced()
	if starts := f.conductors.started(); len(starts) != 0 {
		t.Errorf("conductors %v started at the cap", starts)
	}
	if executions := f.w.runner.startedSoFar(); len(executions) != 0 {
		t.Errorf("executions %v started at the cap", executions)
	}
	if after := asJSON(f.w.record("runs", f.queued)); after != before {
		t.Errorf("the queued run changed at the cap:\n%s\nwas\n%s", after, before)
	}
	// A day after the analysis last changed, its tokens are out of the window.
	f.w.clock.Add(tlDayMS + 1)
	f.announced()
	dtField(t, "the run", f.w.record("runs", f.queued), "status", "running")
}

// Work that already runs when the installation reaches its daily cap is not stopped by a pass: a pass neither
// stops nor cancels it (its own step holds back its next phase).
func TestRunningWorkGoesOnAtTheInstallationsDailyTokenLimit(t *testing.T) {
	t.Parallel()
	f := dtQueuedCaseWith(t, tlCase, tlLimited(1_000))
	f.announced()
	dtField(t, "the run", f.w.record("runs", f.queued), "status", "running")
	running := f.w.record("runs", f.queued)
	tlSpend(f, 1_000, false)
	f.announced()
	dtField(t, "the run at the cap", f.w.record("runs", f.queued), "status", "running", "cancelRequested", false,
		"conductor.id", textAt(running, "conductor", "id"))
}

// Work already running when the installation reaches its daily cap starts no further phase: its step parks it in
// retry_waiting with what it did, counted as no failure and due after the profile's longest retry wait; once the
// window falls below the cap, a pass starts it again.
func TestRunningWorkStartsNoFurtherPhaseAtTheInstallationsDailyTokenLimit(t *testing.T) {
	t.Parallel()
	f := dtQueuedCaseWith(t, tlCase, tlLimited(1_000))
	f.announced()
	run := f.w.record("runs", f.queued)
	dtField(t, "the claimed run", run, "status", "running")
	tlSpend(f, 1_000, false)
	f.w.runner.release()
	f.advance(f.queued, textAt(run, "conductor", "id"), 5_000)
	parked := f.w.record("runs", f.queued)
	dtField(t, "the run at the cap", parked, "status", "queued", "stage", "retry_waiting", "reason", "budget_exhausted",
		"retry.failures", 0.0, "rounds", member(run, "rounds"))
	if due, _ := member(parked, "retry").(*jsjson.Object).Number("dueAt"); due != float64(f.w.clock.Now())+float64(domain.FactoryRetryBackoffMS.Default) {
		t.Errorf("due at %v, want the longest retry wait after now (%v)", due, f.w.clock.Now())
	}
	if executions := f.w.runner.startedSoFar(); len(executions) != 0 {
		t.Errorf("executions %v started at the cap", executions)
	}
	// A day after the analysis last changed, its tokens are out of the window: the conductor's step at the due
	// retry starts the work again.
	f.w.clock.Add(tlDayMS + 1)
	f.advance(f.queued, textAt(run, "conductor", "id"), 5_000)
	if executions := f.w.runner.startedSoFar(); len(executions) != 1 {
		t.Errorf("executions %v started below the cap, want one", executions)
	}
	if reason := textAt(f.w.record("runs", f.queued), "reason"); reason == "budget_exhausted" {
		t.Errorf("the run still waits for the window below the cap")
	}
}

// Below the installation's cap, the request's own token limit decides: work of a request whose model work
// recorded its limit never starts and ends with its allowance used up; one token below it, the work starts.
func TestWorkOfARequestAtItsTokenLimitEndsWithoutStarting(t *testing.T) {
	t.Parallel()
	for _, c := range []struct {
		name   string
		tokens float64
		want   []any
	}{
		{"at the limit", domain.DefaultTokenLimit, []any{"status", "failed", "stage", "budget_exhausted"}},
		{"below it", domain.DefaultTokenLimit - 1, []any{"status", "running"}},
	} {
		t.Run(c.name, func(t *testing.T) {
			t.Parallel()
			f := dtQueuedCase(t, tlCase)
			tlSpend(f, c.tokens, false)
			f.announced()
			dtField(t, "the run", f.w.record("runs", f.queued), c.want...)
			if c.want[1] != "running" {
				if executions := f.w.runner.startedSoFar(); len(executions) != 0 {
					t.Errorf("executions %v started", executions)
				}
			}
		})
	}
}

// Claimed work whose request reached its token limit before its step starts no execution: the step ends it with
// its allowance used up.
func TestAStepOfARequestAtItsTokenLimitStartsNothing(t *testing.T) {
	t.Parallel()
	f := dtQueuedCase(t, tlCase)
	f.announced()
	run := f.w.record("runs", f.queued)
	dtField(t, "the claimed run", run, "status", "running")
	tlSpend(f, domain.DefaultTokenLimit, false)
	f.w.runner.release()
	f.advance(f.queued, textAt(run, "conductor", "id"), 5_000)
	dtField(t, "the run", f.w.record("runs", f.queued), "status", "failed", "stage", "budget_exhausted")
	if executions := f.w.runner.startedSoFar(); len(executions) != 0 {
		t.Errorf("executions %v started", executions)
	}
}

// Tokens a model result spent but whose usage is not on record never count as none: the request's work does not
// start.
func TestWorkOfARequestWithLostUsageDoesNotStart(t *testing.T) {
	t.Parallel()
	f := dtQueuedCase(t, tlCase)
	tlSpend(f, 0, true)
	f.announced()
	dtField(t, "the run", f.w.record("runs", f.queued), "status", "failed", "stage", "budget_exhausted")
	if executions := f.w.runner.startedSoFar(); len(executions) != 0 {
		t.Errorf("executions %v started", executions)
	}
}
