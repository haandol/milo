package control

import (
	"fmt"
	"slices"
	"strconv"
	"testing"

	"github.com/haandol/milo/server/internal/jsjson"
)

const dtTicketsOfRunningWork = "the tickets of running work at their project polling interval > "

// dtFloorIntervalMS is the shortest polling interval. The TypeScript
// cases poll their projects every 10 to 30 seconds; an interval stored under the earlier bounds is read as this
// floor, and a scheduled pass runs no tick after its first, so such a project ticks once a scheduled pass.
const dtFloorIntervalMS = 60_000

// dtTicketWork is the TypeScript ticketWork(): count tickets' code work in one project with one connection and no
// webhook, at the polling interval the case set: the first scheduled pass claims it and each conductor's first
// step starts its round, which keeps running. The tracker reads from then on are the case's reads.
type dtTicketWork struct {
	*dtCase
	latencyMS int64
	start     int64
	project   string
	requests  []string
	queued    []string
	readsFrom int
}

func dtTicketWorkCase(t *testing.T, name string, latencyMS int64, count int) *dtTicketWork {
	t.Helper()
	c := dtSeed(t, name, "dispatchPass", worldOptions{Concurrency: max(2, count)})
	f := &dtTicketWork{dtCase: c, latencyMS: latencyMS}
	f.project = textAt(c.one("projects", "the project", nil), "id")
	for number := 1; number <= count; number++ {
		objectID := strconv.Itoa(700 + number)
		c.w.tracker.setTicket(objectID, dtTicket("In Progress", number))
		request := textAt(c.one("requests", "ticket "+objectID+"'s", func(record *jsjson.Object) bool {
			return textAt(record, "source", "objectId") == objectID
		}), "id")
		run := textAt(c.one("runs", "the request's code work", func(record *jsjson.Object) bool {
			return textAt(record, "kind") == "change" && textAt(record, "requestId") == request
		}), "id")
		f.requests = append(f.requests, request)
		f.queued = append(f.queued, run)
	}
	c.w.runner.hold()
	f.start = c.w.clock.Now()
	c.schedule(dtScheduleOptions{start: f.start, passes: 1, latencyMS: latencyMS})
	for _, run := range f.queued {
		conductor := textAt(c.w.record("runs", run), "conductor", "id")
		c.startRound(run, conductor)
	}
	f.readsFrom = len(c.w.tracker.readsSoFar())
	return f
}

// reads are the tracker's reads of tickets since the work started.
func (f *dtTicketWork) reads() []trackerRead { return f.w.tracker.readsSoFar()[f.readsFrom:] }

// readInstants are when each of those reads was made.
func (f *dtTicketWork) readInstants() []int64 {
	var out []int64
	for _, read := range f.reads() {
		out = append(out, read.At)
	}
	return out
}

// passes runs count scheduled passes from the from-th scheduled minute after the first.
func (f *dtTicketWork) passes(from int64, count int, more dtScheduleOptions) dtScheduled {
	more.start = f.start + from*dtMinute
	more.passes = count
	more.latencyMS = f.latencyMS
	return f.schedule(more)
}

// run is the stored record of the index-th work.
func (f *dtTicketWork) run(index int) *jsjson.Object { return f.w.record("runs", f.queued[index]) }

// tests/dispatch-ticks.test.ts > the tickets of running work at their project polling interval > are read again at
// every tick, at most 30 seconds apart across scheduled minutes, when a tick takes %i ms before its first read —
// now at the 60-second floor: one read a scheduled pass, at most one interval apart.
func TestDispatchTicksReadsRunningWorkTicketsAtEveryTick(t *testing.T) {
	t.Parallel()
	for _, latency := range []int64{200, 1_000} {
		t.Run(fmt.Sprint(latency), func(t *testing.T) {
			t.Parallel()
			f := dtTicketWorkCase(t, dtTicketsOfRunningWork+fmt.Sprintf("are read again at every tick, at most 30 seconds apart across scheduled minutes, when a tick takes %d ms before its first read", latency), latency, 1)
			passes := f.passes(1, 4, dtScheduleOptions{})
			dtHandedOver(t, passes)
			instants := f.readInstants()
			// Four minutes of running work: one read a minute, none more than one interval after the last.
			if len(instants) < 4-1 || len(instants) > 4+1 {
				t.Errorf("%d reads, want 3 to 5: %v", len(instants), instants)
			}
			if gap := dtMax(dtGaps(instants)); gap > dtFloorIntervalMS {
				t.Errorf("reads %d ms apart", gap)
			}
			dtField(t, "the run", f.run(0), "status", "running", "cancelRequested", false)
		})
	}
}

// tests/dispatch-ticks.test.ts > the tickets of running work at their project polling interval > stop at the next
// tick when a person moves one out of the work states right after a tick read it (%i ms before the first read):
// within one polling interval, 60 seconds now.
func TestDispatchTicksStopsWorkWhoseTicketMovedRightAfterARead(t *testing.T) {
	t.Parallel()
	for _, latency := range []int64{200, 1_000} {
		t.Run(fmt.Sprint(latency), func(t *testing.T) {
			t.Parallel()
			f := dtTicketWorkCase(t, dtTicketsOfRunningWork+fmt.Sprintf("stop at the next tick when a person moves one out of the work states right after a tick read it (%d ms before the first read)", latency), latency, 1)
			dtHandedOver(t, f.passes(1, 1, dtScheduleOptions{}))
			// A person moves the ticket to Backlog just after the last read; nothing tells Milo.
			reads := f.reads()
			movedAt := max(f.w.clock.Now(), reads[len(reads)-1].At+1)
			f.w.clock.Set(movedAt)
			f.w.tracker.setTicket("701", dtTicket("Backlog", 1))
			dtHandedOver(t, f.passes(2, 1, dtScheduleOptions{}))
			seen := slices.IndexFunc(f.reads(), func(read trackerRead) bool { return read.At >= movedAt })
			if seen < 0 || f.reads()[seen].At-movedAt > dtFloorIntervalMS {
				t.Fatalf("no read within an interval of the move at %d: %v", movedAt, f.reads())
			}
			dtField(t, "the request", f.w.record("requests", f.requests[0]), "hold.reason", "inactive")
			stopping := f.run(0)
			dtField(t, "the run", stopping, "cancelRequested", true)
			if at := dtNumber(stopping, "cancelRequestedAt"); at-movedAt > dtFloorIntervalMS {
				t.Errorf("the stop was asked for %d ms after the move", at-movedAt)
			}
			// The conductor's next step ends the work as held, keeping its usage.
			if next := f.advance(f.queued[0], textAt(stopping, "conductor", "id"), 5_000); next != "end" {
				t.Fatalf("the step answered %s, want end", next)
			}
			ended := f.run(0)
			if textAt(ended, "stage") == "termination_unknown" {
				dtGraceDeviation(t)
			}
			dtField(t, "the run", ended, "status", "cancelled", "stage", "held", "rounds", 1)
		})
	}
}

// tests/dispatch-ticks.test.ts > the tickets of running work at their project polling interval > of one connection
// cost one tracker read per tick, however many run
func TestDispatchTicksReadsTheTicketsOfOneConnectionOncePerTick(t *testing.T) {
	t.Parallel()
	f := dtTicketWorkCase(t, dtTicketsOfRunningWork+"of one connection cost one tracker read per tick, however many run", 200, 10)
	running := f.records("runs", func(record *jsjson.Object) bool { return textAt(record, "status") == "running" })
	if len(running) != 10 {
		t.Fatalf("%d runs running, want 10", len(running))
	}
	passes := f.passes(1, 2, dtScheduleOptions{})
	dtHandedOver(t, passes)
	// One tick a scheduled pass at the 60-second floor, one read each.
	if n := len(f.reads()); n != len(passes.ran) {
		t.Errorf("%d reads, want %d", n, len(passes.ran))
	}
	var want []string
	for index := range 10 {
		want = append(want, strconv.Itoa(701+index))
	}
	for _, read := range f.reads() {
		ids := slices.Sorted(slices.Values(read.IDs))
		if !slices.Equal(ids, want) {
			t.Errorf("a read at %d read %v, want %v", read.At, ids, want)
		}
	}
}

// tests/dispatch-ticks.test.ts > project ticks at the polling interval > come six times a minute at a 10-second
// interval, each within a scheduled pass. A 10-second interval is out of the bounds now and is read as the
// 60-second floor: the project ticks once in each scheduled pass, never more than an interval after the last.
func TestDispatchTicksTickOnceAScheduledPassAtTheFloorInterval(t *testing.T) {
	t.Parallel()
	f := dtTicketWorkCase(t, "project ticks at the polling interval > come six times a minute at a 10-second interval, each within a scheduled pass", 200, 1)
	passes := f.passes(1, 4, dtScheduleOptions{})
	dtHandedOver(t, passes)
	// After the first minute the ticks keep to the scheduled minutes: one in each.
	for _, pass := range passes.ran[1:] {
		n := 0
		for _, read := range f.reads() {
			if read.At >= pass.scheduled && read.At < pass.scheduled+dtMinute {
				n++
			}
		}
		if n != 1 {
			t.Errorf("%d reads in the minute from %d, want 1", n, pass.scheduled)
		}
	}
	if gap := dtMax(dtGaps(f.readInstants())); gap > dtFloorIntervalMS {
		t.Errorf("reads %d ms apart", gap)
	}
}

// tests/dispatch-ticks.test.ts > project ticks at the polling interval > come once in ten minutes at a 10-minute
// interval, and the passes in between hold the dispatcher no longer than a tick
func TestDispatchTicksTickOnceInTenMinutesAtA10MinuteInterval(t *testing.T) {
	t.Parallel()
	f := dtTicketWorkCase(t, "project ticks at the polling interval > come once in ten minutes at a 10-minute interval, and the passes in between hold the dispatcher no longer than a tick", 200, 1)
	passes := f.passes(1, 21, dtScheduleOptions{})
	dtHandedOver(t, passes)
	instants := f.readInstants()
	if len(instants) != 2 || instants[1]-instants[0] != 600_000 {
		t.Fatalf("reads at %v, want two 600000 ms apart", instants)
	}
	// A pass whose project tick is not due only judges stops and ends.
	for _, pass := range passes.ran {
		if pass.ended-pass.begun > 5_000 {
			t.Errorf("the pass scheduled at %d took %d ms", pass.scheduled, pass.ended-pass.begun)
		}
	}
}
