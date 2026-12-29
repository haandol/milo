package control

import (
	"fmt"
	"testing"

	"github.com/haandol/milo/server/internal/api/platform/ports"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// dtContinueSliceMS bounds, in real time, a step that should start a round and answer continue, which it does once
// the round it started runs (fakeRunner.glance).
const dtContinueSliceMS = 10_000

// dtRetry is a ticket's code work whose round failed on infrastructure under its conductor: it waits for its retry
// (the TypeScript retryWaiting()), and the case's clock is at the retry's due instant.
type dtRetry struct {
	*dtCase
	request, queued, conductor string
	failures                   int64
	builds                     int
	readsFrom                  int
}

// dtRetryCase parks the work of the case's recorded first step: the round fails not_ready.
func dtRetryCase(t *testing.T, name, state string) *dtRetry {
	t.Helper()
	c := dtSeed(t, name, "runs.advance", worldOptions{})
	c.w.tracker.setTicket("701", dtTicket(state, 1))
	run := c.one("runs", "the code work", func(record *jsjson.Object) bool { return textAt(record, "kind") == "change" })
	f := &dtRetry{dtCase: c, request: textAt(run, "requestId"), queued: textAt(run, "id"), conductor: textAt(run, "conductor", "id")}
	c.started(f.queued, f.conductor)
	c.fail(&runtimeplatform.InfrastructureFailure{Code: domain.NotReady})
	parked := c.step(f.queued, f.conductor, 5_000)
	waiting := c.w.record("runs", f.queued)
	dtField(t, "the parked run", waiting, "status", "queued", "stage", "retry_waiting", "conductor.id", f.conductor)
	if due := dtNumber(waiting, "retry", "dueAt"); parked.Next != ports.Wait || parked.Until != due {
		t.Fatalf("the step answered %+v, want a wait until %d", parked, due)
	}
	c.fail(nil)
	c.w.runner.hold()
	f.failures = dtNumber(waiting, "retry", "failures")
	f.builds = len(c.runner.started())
	f.readsFrom = len(c.w.tracker.readsSoFar())
	// Its conductor's step comes when the retry is due, before the project's next tick reads the ticket.
	c.w.clock.Set(dtNumber(waiting, "retry", "dueAt"))
	return f
}

func (f *dtRetry) rounds() int { return len(f.runner.started()) - f.builds }

func (f *dtRetry) readIDs() string {
	var out [][]string
	for _, read := range f.w.tracker.readsSoFar()[f.readsFrom:] {
		out = append(out, read.IDs)
	}
	return dtJSON(out)
}

func (f *dtRetry) nothingPublished() {
	f.t.Helper()
	for _, operation := range f.w.source.operations() {
		if operation == "publish" {
			f.t.Error("the source was asked to publish")
		}
	}
}

const dtRetryItsConductorClaims = "a retry its own conductor claims after an infrastructure failure > "

// tests/dispatch-ticks.test.ts > a retry its own conductor claims after an infrastructure failure > reads the ticket
// before the retry starts and starts no round when it moved to %s
func TestDispatchTicksReadsTheTicketBeforeARetryStarts(t *testing.T) {
	t.Parallel()
	for _, c := range []struct {
		state   string
		run     []any
		request []any
	}{
		{"Done", []any{"status", "cancelled"}, []any{"state", "cancelled"}},
		{"Backlog", []any{"status", "queued", "stage", "retry_waiting"}, []any{"hold.reason", "inactive"}},
	} {
		t.Run(c.state, func(t *testing.T) {
			t.Parallel()
			f := dtRetryCase(t, dtRetryItsConductorClaims+fmt.Sprintf("reads the ticket before the retry starts and starts no round when it moved to %s", c.state), "In Progress")
			f.w.tracker.setTicket("701", dtTicket(c.state, 1))
			if next := f.advance(f.queued, f.conductor, 5_000); next != ports.End {
				t.Fatalf("the step answered %s, want end", next)
			}
			if reads := f.readIDs(); reads != `[["701"]]` {
				t.Errorf("reads %s, want one of 701", reads)
			}
			if rounds := f.rounds(); rounds != 0 {
				t.Errorf("%d rounds started", rounds)
			}
			dtField(t, "the run", f.w.record("runs", f.queued), c.run...)
			dtField(t, "the request", f.w.record("requests", f.request), c.request...)
			f.nothingPublished()
		})
	}
}

// tests/dispatch-ticks.test.ts > a retry its own conductor claims after an infrastructure failure > starts the retry
// once its ticket read back is still in the work states
func TestDispatchTicksStartsARetryWhoseTicketIsStillInTheWorkStates(t *testing.T) {
	t.Parallel()
	f := dtRetryCase(t, dtRetryItsConductorClaims+"starts the retry once its ticket read back is still in the work states", "In Progress")
	defer f.w.runner.glance()()
	if next := f.advance(f.queued, f.conductor, dtContinueSliceMS); next != ports.Continue {
		t.Fatalf("the step answered %s, want continue", next)
	}
	if reads := f.readIDs(); reads != `[["701"]]` {
		t.Errorf("reads %s, want one of 701", reads)
	}
	if rounds := f.rounds(); rounds != 1 {
		t.Errorf("%d rounds started, want 1", rounds)
	}
	dtField(t, "the run", f.w.record("runs", f.queued), "status", "running")
}

// tests/dispatch-ticks.test.ts > a retry its own conductor claims after an infrastructure failure > starts nothing
// while the read fails, changing nothing but the retry wait, and starts once a read succeeds
func TestDispatchTicksStartsNoRetryWhileItsTicketReadFails(t *testing.T) {
	t.Parallel()
	f := dtRetryCase(t, dtRetryItsConductorClaims+"starts nothing while the read fails, changing nothing but the retry wait, and starts once a read succeeds", "In Progress")
	before := f.w.record("requests", f.request)
	f.failReads(true)
	answer := f.step(f.queued, f.conductor, 5_000)
	waiting := f.w.record("runs", f.queued)
	// It waits for its next attempt, as a retry whose refresh failed does (Symphony SPEC 16.6).
	dtField(t, "the waiting run", waiting, "status", "queued", "stage", "retry_waiting", "conductor.id", f.conductor,
		"retry.failures", f.failures+1)
	due := dtNumber(waiting, "retry", "dueAt")
	if due <= f.w.clock.Now() {
		t.Errorf("its retry is due at %d, not after now", due-f.w.clock.Now())
	}
	if answer.Next != ports.Wait || answer.Until != due {
		t.Errorf("the step answered %+v, want a wait until %d", answer, due)
	}
	if rounds := f.rounds(); rounds != 0 {
		t.Errorf("%d rounds started", rounds)
	}
	dtField(t, "the request", f.w.record("requests", f.request), "state", member(before, "state"), "ticket", member(before, "ticket"), "hold", nil)
	f.failReads(false)
	f.w.clock.Set(due)
	defer f.w.runner.glance()()
	if next := f.advance(f.queued, f.conductor, dtContinueSliceMS); next != ports.Continue {
		t.Fatalf("the step answered %s, want continue", next)
	}
	if rounds := f.rounds(); rounds != 1 {
		t.Errorf("%d rounds started, want 1", rounds)
	}
}

const dtSubtask = "a subtask's queued work whose parent ticket left the work states since its last read > "

// dtSubtaskCase is the TypeScript queuedSubtask(): the ticket's request split in two, the schema subtask's code
// work queued, not claimed.
func dtSubtaskCase(t *testing.T, name, call string) (c *dtCase, parent, queued string) {
	t.Helper()
	c = dtSeed(t, dtSubtask+name, call, worldOptions{})
	c.w.tracker.setTicket("701", dtTicket("Todo", 1))
	parent = textAt(c.one("requests", "the ticket's request", func(record *jsjson.Object) bool {
		return textAt(record, "source", "objectId") == "701" && textAt(record, "origin") != "subtask"
	}), "id")
	run := c.one("runs", "the subtask's code work", func(record *jsjson.Object) bool { return textAt(record, "kind") == "change" })
	dtField(t, "the parent request", c.w.record("requests", parent), "state", "split")
	c.w.runner.hold()
	return c, parent, textAt(run, "id")
}

// tests/dispatch-ticks.test.ts > a subtask's queued work whose parent ticket left the work states since its last
// read > reads its parent ticket once before the tick of a pass an announcement starts, which finds it %s
func TestDispatchTicksReadsASubtasksParentTicketBeforeItsWorkStarts(t *testing.T) {
	t.Parallel()
	for _, c := range []struct {
		state  string
		run    []any
		parent []any
	}{
		{"Done", []any{"status", "cancelled"}, []any{"state", "cancelled"}},
		{"Backlog", []any{"status", "queued"}, []any{"state", "split", "hold.reason", "inactive"}},
		{"Todo", []any{"status", "running"}, []any{"state", "split", "hold", nil}},
	} {
		t.Run(c.state, func(t *testing.T) {
			t.Parallel()
			f, parent, queued := dtSubtaskCase(t, fmt.Sprintf("reads its parent ticket once before the tick of a pass an announcement starts, which finds it %s", c.state), "dispatchPass")
			f.w.tracker.setTicket("701", dtTicket(c.state, 1))
			f.pass(dtNewLeases(f.w.clock, 0), PassOptions{BudgetMS: MS(0), Notified: true})
			// Only the parent's ticket is read; the subtask has none of its own.
			var reads [][]string
			for _, read := range f.w.tracker.readsSoFar() {
				reads = append(reads, read.IDs)
			}
			if dtJSON(reads) != `[["701"]]` {
				t.Errorf("reads %v, want one of 701", reads)
			}
			dtField(t, "the run", f.w.record("runs", queued), c.run...)
			dtField(t, "the parent request", f.w.record("requests", parent), c.parent...)
			started := false
			for _, run := range f.conductors.startedRuns() {
				started = started || run == queued
			}
			if started != (c.state == "Todo") {
				t.Errorf("its conductor started: %v", started)
			}
		})
	}
}

// tests/dispatch-ticks.test.ts > a subtask's queued work whose parent ticket left the work states since its last
// read > reads its parent ticket before a retry its conductor claims, and starts no round once that moved to Done
func TestDispatchTicksReadsASubtasksParentTicketBeforeARetry(t *testing.T) {
	t.Parallel()
	f, _, queued := dtSubtaskCase(t, "reads its parent ticket before a retry its conductor claims, and starts no round once that moved to Done", "runs.advance")
	// Its first round fails on infrastructure at once, and the work waits for its retry. The dispatch that claimed
	// it ran before the case's first recorded call.
	f.w.runner.release()
	f.fail(&runtimeplatform.InfrastructureFailure{Code: domain.NotReady})
	conductor := textAt(f.w.record("runs", queued), "conductor", "id")
	f.started(queued, conductor)
	f.advance(queued, conductor, 5_000)
	parked := f.w.record("runs", queued)
	dtField(t, "the parked run", parked, "status", "queued", "stage", "retry_waiting", "conductor.id", conductor)
	f.fail(nil)
	f.w.runner.hold()
	builds := len(f.runner.started())
	readsFrom := len(f.w.tracker.readsSoFar())
	f.w.tracker.setTicket("701", dtTicket("Done", 1))
	f.w.clock.Set(dtNumber(parked, "retry", "dueAt"))
	if next := f.advance(queued, conductor, 5_000); next != ports.End {
		t.Fatalf("the step answered %s, want end", next)
	}
	var reads [][]string
	for _, read := range f.w.tracker.readsSoFar()[readsFrom:] {
		reads = append(reads, read.IDs)
	}
	if dtJSON(reads) != `[["701"]]` {
		t.Errorf("reads %v, want one of 701", reads)
	}
	if n := len(f.runner.started()); n != builds {
		t.Errorf("%d rounds started", n-builds)
	}
	dtField(t, "the run", f.w.record("runs", queued), "status", "cancelled")
}
