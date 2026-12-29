package control

import (
	"fmt"
	"slices"
	"sync/atomic"
	"testing"

	"github.com/haandol/milo/server/internal/connectors/events"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

const dtQueuedTicketWork = "queued work whose ticket left the work states since its last read > "

// dtQueued is the TypeScript queuedTicketWork(): a ticket's code work, queued and not claimed yet, in a project
// polled every ten minutes whose tick ran already; its tracker reads from then on are the case's reads.
type dtQueued struct {
	*dtCase
	leases    *dtLeases
	request   string
	queued    string
	readsFrom int
}

func dtQueuedCase(t *testing.T, name string) *dtQueued {
	t.Helper()
	return dtQueuedCaseWith(t, name, worldOptions{})
}

// dtQueuedCaseWith is dtQueuedCase in a world of the options given.
func dtQueuedCaseWith(t *testing.T, name string, options worldOptions) *dtQueued {
	t.Helper()
	c := dtSeed(t, dtQueuedTicketWork+name, "dispatchPass", options)
	c.w.tracker.setTicket("701", dtTicket("In Progress", 1))
	f := &dtQueued{dtCase: c, leases: dtNewLeases(c.w.clock, 200)}
	// The project's tick ran: nothing of its own is due for ten minutes.
	f.pass(f.leases, PassOptions{ScheduledAt: MS(c.w.clock.Now())})
	// Then the ticket's request came, was analysed and its code work queued (and whatever else the case set up
	// outside the control plane), as the TypeScript case wrote them.
	c.replay(c.rec.call(t, "dispatchPass", 0), c.rec.call(t, "dispatchPass", 1))
	c.w.runner.hold()
	f.request = textAt(c.one("requests", "ticket 701's", func(record *jsjson.Object) bool {
		return textAt(record, "source", "objectId") == "701"
	}), "id")
	f.queued = textAt(c.one("runs", "the ticket's code work", func(record *jsjson.Object) bool {
		return textAt(record, "kind") == "change" && textAt(record, "requestId") == f.request
	}), "id")
	f.readsFrom = len(c.w.tracker.readsSoFar())
	return f
}

// readIDs are the ids each tracker read since the work was queued read.
func (f *dtQueued) readIDs() [][]string {
	var out [][]string
	for _, read := range f.w.tracker.readsSoFar()[f.readsFrom:] {
		out = append(out, read.IDs)
	}
	return out
}

func (f *dtQueued) announced() Answer { return f.pass(f.leases, PassOptions{Notified: true}) }

// failReads makes every read of the tickets fail provider_unavailable, or answer again once failing is false.
func (c *dtCase) failReads(failing bool) {
	c.w.tracker.mu.Lock()
	defer c.w.tracker.mu.Unlock()
	if !failing {
		c.w.tracker.fetch = nil
		return
	}
	c.w.tracker.fetch = func([]string) ([]events.IncomingEvent, error) {
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
}

// tests/dispatch-ticks.test.ts > queued work whose ticket left the work states since its last read > never starts on
// the tick of a pass an announcement starts when the ticket moved to %s, reading it once
func TestDispatchTicksNeverStartsQueuedWorkWhoseTicketMoved(t *testing.T) {
	t.Parallel()
	for _, c := range []struct {
		state   string
		run     []any
		request []any
	}{
		{"Done", []any{"status", "cancelled"}, []any{"state", "cancelled"}},
		{"Backlog", []any{"status", "queued"}, []any{"hold.reason", "inactive"}},
	} {
		t.Run(c.state, func(t *testing.T) {
			t.Parallel()
			f := dtQueuedCase(t, fmt.Sprintf("never starts on the tick of a pass an announcement starts when the ticket moved to %s, reading it once", c.state))
			f.w.tracker.setTicket("701", dtTicket(c.state, 1))
			if answer := f.announced(); answer.Status != Dispatched {
				t.Fatalf("answered %v", answer)
			}
			if reads := f.readIDs(); dtJSON(reads) != `[["701"]]` {
				t.Errorf("reads %v, want one of 701", reads)
			}
			if starts := f.conductors.started(); len(starts) != 0 {
				t.Errorf("conductors %v started", starts)
			}
			dtField(t, "the run", f.w.record("runs", f.queued), c.run...)
			dtField(t, "the request", f.w.record("requests", f.request), c.request...)
			if started := f.runner.started(); len(started) != 0 {
				t.Errorf("builds %v started", started)
			}
		})
	}
}

// tests/dispatch-ticks.test.ts > queued work whose ticket left the work states since its last read > starts once its
// ticket read back is still in the work states
func TestDispatchTicksStartsQueuedWorkWhoseTicketIsStillInTheWorkStates(t *testing.T) {
	t.Parallel()
	f := dtQueuedCase(t, "starts once its ticket read back is still in the work states")
	f.announced()
	if reads := f.readIDs(); dtJSON(reads) != `[["701"]]` {
		t.Errorf("reads %v, want one of 701", reads)
	}
	dtField(t, "the run", f.w.record("runs", f.queued), "status", "running")
	if starts := f.conductors.startedRuns(); !slices.Equal(starts, []string{f.queued}) {
		t.Errorf("conductors of %v started, want the run's", starts)
	}
}

// tests/dispatch-ticks.test.ts > queued work whose ticket left the work states since its last read > claims nothing on
// the tick of %s when its read of the tickets fails, changing nothing, and starts once a later tick reads them
func TestDispatchTicksClaimsNothingWhenTheTicketReadFails(t *testing.T) {
	t.Parallel()
	// A tick whose read of the tickets fails claims nothing, as Symphony skips dispatch on a failed candidate fetch.
	for _, tick := range []string{"a pass an announcement starts", "its project"} {
		t.Run(tick, func(t *testing.T) {
			t.Parallel()
			f := dtQueuedCase(t, fmt.Sprintf("claims nothing on the tick of %s when its read of the tickets fails, changing nothing, and starts once a later tick reads them", tick))
			before := f.w.record("requests", f.request)
			f.failReads(true)
			if tick == "its project" {
				// Its project's tick comes due in a scheduled pass, whose read of its tickets beside the tick fails.
				f.w.clock.Add(10 * dtMinute)
				f.pass(f.leases, PassOptions{ScheduledAt: MS(f.w.clock.Now())})
			} else {
				f.announced()
			}
			if reads := f.readIDs(); len(reads) != 1 {
				t.Errorf("reads %v, want the one that failed", reads)
			}
			if starts := f.conductors.started(); len(starts) != 0 {
				t.Errorf("conductors %v started", starts)
			}
			request := f.w.record("requests", f.request)
			dtField(t, "the request", request, "state", member(before, "state"), "ticket", member(before, "ticket"), "hold", nil)
			dtField(t, "the waiting run", f.w.record("runs", f.queued), "status", "queued", "conductor", nil)
			// A later tick reads the ticket, still in the work states, and starts the work.
			f.failReads(false)
			f.announced()
			if reads := f.readIDs(); dtJSON(reads[len(reads)-1]) != `["701"]` {
				t.Errorf("the last read read %v, want 701", reads[len(reads)-1])
			}
			dtField(t, "the run", f.w.record("runs", f.queued), "status", "running")
		})
	}
}

// tests/dispatch-ticks.test.ts > queued work whose ticket left the work states since its last read > reads nothing
// when no work is about to start
func TestDispatchTicksReadsNothingWhenNoWorkIsAboutToStart(t *testing.T) {
	t.Parallel()
	// Its retry is not due yet: nothing would start. The case set it before its pass, which the replay wrote.
	f := dtQueuedCase(t, "reads nothing when no work is about to start")
	run := f.w.record("runs", f.queued)
	if due := dtNumber(run, "retry", "dueAt"); dtNumber(run, "retry", "failures") != 1 || due <= f.w.clock.Now() {
		t.Fatalf("the run's retry %s is not one still to come", asJSON(member(run, "retry")))
	}
	f.announced()
	if reads := f.readIDs(); len(reads) != 0 {
		t.Errorf("reads %v, want none", reads)
	}
	dtField(t, "the run", f.w.record("runs", f.queued), "status", "queued")
}

// tests/dispatch-ticks.test.ts > queued work whose ticket left the work states since its last read > never starts on
// the tick of another project when its ticket closed
func TestDispatchTicksNeverStartsWorkWhoseTicketClosedOnAnotherProjectsTick(t *testing.T) {
	t.Parallel()
	// Another project polled every 30 seconds ticks now; the first project's tick is not due. The case created it
	// before its pass, which the replay wrote.
	f := dtQueuedCase(t, "never starts on the tick of another project when its ticket closed")
	if projects := f.records("projects", nil); len(projects) != 2 {
		t.Fatalf("%d projects, want the other one too", len(projects))
	}
	f.w.tracker.setTicket("701", dtTicket("Done", 1))
	f.w.clock.Add(dtMinute)
	f.pass(f.leases, PassOptions{ScheduledAt: MS(f.w.clock.Now())})
	if reads := f.readIDs(); dtJSON(reads) != `[["701"]]` {
		t.Errorf("reads %v, want one of 701", reads)
	}
	if starts := f.conductors.started(); len(starts) != 0 {
		t.Errorf("conductors %v started", starts)
	}
	dtField(t, "the run", f.w.record("runs", f.queued), "status", "cancelled")
}

// tests/dispatch-ticks.test.ts > queued work while the ticket read of one connection fails > starts every other work
// on the tick of %s, and the failing connection's ticket work once a later tick reads it
func TestDispatchTicksStartsOtherWorkWhileOneConnectionsReadFails(t *testing.T) {
	t.Parallel()
	for _, tick := range []string{"a pass an announcement starts", "the projects"} {
		t.Run(tick, func(t *testing.T) {
			t.Parallel()
			// Two projects polled every ten minutes, none ticked yet, with places for all their work: each has a ticket's
			// code work through its own connection and a request's code work without a ticket, all four queued.
			c := dtSeed(t, fmt.Sprintf("queued work while the ticket read of one connection fails > starts every other work on the tick of %s, and the failing connection's ticket work once a later tick reads it", tick), "dispatchPass", worldOptions{Concurrency: 4})
			c.w.tracker.setTicket("701", dtTicket("In Progress", 1))
			c.w.tracker.setTicket("801", dtTicket("In Progress", 1))
			c.w.runner.hold()
			request := func(objectID string) *jsjson.Object {
				return c.one("requests", "ticket "+objectID+"'s", func(record *jsjson.Object) bool { return textAt(record, "source", "objectId") == objectID })
			}
			work := func(requestID string) *jsjson.Object {
				return c.one("runs", "the code work of "+requestID, func(record *jsjson.Object) bool {
					return textAt(record, "kind") == "change" && textAt(record, "requestId") == requestID
				})
			}
			plain := func(projectID string) string {
				return textAt(work(textAt(c.one("requests", "the plain request of "+projectID, func(record *jsjson.Object) bool {
					return textAt(record, "projectId") == projectID && textAt(record, "source", "provider") == "direct"
				}), "id")), "id")
			}
			aRequest, bRequest := request("701"), request("801")
			aTicketed, bTicketed := work(textAt(aRequest, "id")), textAt(work(textAt(bRequest, "id")), "id")
			aPlain, bPlain := plain(textAt(aRequest, "projectId")), plain(textAt(bRequest, "projectId"))
			// The reads through the first project's connection, which reads ticket 701, fail.
			var failing atomic.Bool
			failing.Store(true)
			c.w.tracker.mu.Lock()
			c.w.tracker.fetch = func(ids []string) ([]events.IncomingEvent, error) {
				if failing.Load() && slices.Contains(ids, "701") {
					return nil, domain.NewError(domain.ProviderUnavailable)
				}
				return dtTicketEvents(c.w.tracker, ids), nil
			}
			c.w.tracker.mu.Unlock()
			leases := dtNewLeases(c.w.clock, 200)
			if tick == "the projects" {
				c.pass(leases, PassOptions{ScheduledAt: MS(c.w.clock.Now())})
			} else {
				c.pass(leases, PassOptions{Notified: true})
			}
			// Each connection was read once on that tick; only the failing one's ticket work did not start.
			var reads []string
			for _, read := range c.w.tracker.readsSoFar() {
				reads = append(reads, dtJSON(read.IDs))
			}
			slices.Sort(reads)
			if !slices.Equal(reads, []string{`["701"]`, `["801"]`}) {
				t.Errorf("reads %v, want one through each connection", reads)
			}
			started := c.conductors.startedRuns()
			slices.Sort(started)
			want := []string{bTicketed, bPlain, aPlain}
			slices.Sort(want)
			if !slices.Equal(started, want) {
				t.Errorf("conductors of %v started, want %v", started, want)
			}
			for _, run := range want {
				dtField(t, "a started run", c.w.record("runs", run), "status", "running")
			}
			dtField(t, "the waiting run", c.w.record("runs", textAt(aTicketed, "id")), "status", "queued",
				"revision", member(aTicketed, "revision"), "conductor", nil)
			dtField(t, "the failing connection's request", c.w.record("requests", textAt(aRequest, "id")),
				"state", member(aRequest, "state"), "ticket", member(aRequest, "ticket"), "revision", member(aRequest, "revision"), "hold", nil)
			// Its connection reads again on a later tick, and its ticket work starts.
			failing.Store(false)
			c.pass(leases, PassOptions{Notified: true})
			dtField(t, "the ticket work", c.w.record("runs", textAt(aTicketed, "id")), "status", "running")
			if !slices.Contains(c.conductors.startedRuns(), textAt(aTicketed, "id")) {
				t.Error("its conductor did not start")
			}
		})
	}
}

// dtTicketEvents are the events the tracker answers a read of the ids with, as it does without a hook: each ticket it
// has, updated.
func dtTicketEvents(tracker *fakeTracker, ids []string) []events.IncomingEvent {
	tracker.mu.Lock()
	defer tracker.mu.Unlock()
	var out []events.IncomingEvent
	for _, objectID := range ids {
		ticket := tracker.tickets[objectID]
		if ticket == nil {
			continue
		}
		copied := *ticket
		copied.Labels = slices.Clone(ticket.Labels)
		url := "https://github.com/team/repository/issues/" + objectID
		out = append(out, events.IncomingEvent{ObjectID: objectID, Revision: "r", OccurredAt: 1, Kind: "updated",
			Title: "Fix guide", Body: "Fix the spelling.", URL: &url, Ticket: &copied})
	}
	return out
}
