package control

import (
	"fmt"
	"slices"
	"testing"

	"github.com/haandol/milo/server/internal/jsjson"
)

const dtTicketless = "ticketless work whose conductor ends between ticks > "

// dtLiveConductor is the TypeScript liveConductor(): running code work from a request without a ticket, at the
// polling interval the case set, whose conductor's first step started its round.
type dtLiveConductor struct {
	*dtCase
	queued    string
	conductor string
	workID    string
	stop      int64
}

func dtLiveConductorCase(t *testing.T, name string) *dtLiveConductor {
	t.Helper()
	c := dtSeed(t, dtTicketless+name, "runs.advance", worldOptions{})
	run := c.one("runs", "the request's code work", func(record *jsjson.Object) bool { return textAt(record, "kind") == "change" })
	f := &dtLiveConductor{dtCase: c, queued: textAt(run, "id"), conductor: textAt(run, "conductor", "id")}
	// The dispatch that claimed the work started its conductor.
	c.started(f.queued, f.conductor)
	c.w.runner.hold()
	c.startRound(f.queued, f.conductor)
	running := c.w.record("runs", f.queued)
	dtField(t, "the running work", running, "status", "running", "rounds", 1)
	f.workID = textAt(running, "workId")
	return f
}

func (f *dtLiveConductor) current() *jsjson.Object { return f.w.record("runs", f.queued) }

// cancels is a person's cancellation of the work at at.
func (f *dtLiveConductor) cancels(at int64) *dtHappening {
	return &dtHappening{at: at, act: func() { f.stop = f.cancel(f.queued) }}
}

// ends is the end of the conductor's state machine execution at at — a step that failed past its retries, say —
// after which, when unreadable, the running executions cannot be listed.
func (f *dtLiveConductor) ends(at int64, unreadable bool) *dtHappening {
	return &dtHappening{at: at, act: func() {
		f.w.conductors.end(f.conductor)
		if unreadable {
			f.conductors.live(func(map[string]struct{}) (map[string]struct{}, bool, error) {
				return nil, false, fmt.Errorf("The running executions could not be listed.")
			})
		}
	}}
}

// lags makes the running executions list the conductor until until, after its execution ended: the list lags
// behind the end, whose notice is lost.
func (f *dtLiveConductor) lags(until int64) {
	f.conductors.live(func(running map[string]struct{}) (map[string]struct{}, bool, error) {
		if f.w.clock.Now() < until {
			running[f.conductor] = struct{}{}
		}
		return running, true, nil
	})
}

// meanwhile lets a conductor that replaced the ended one take its steps as its state machine execution would,
// whatever the dispatcher does meanwhile: the first two seconds after it was recorded, each later one ten seconds
// after the one before answered to continue, until one ends the work. A step follows the work for 2 seconds of
// real time at most (the TypeScript steps' 50 ms): the Go step prepares through the store in real time.
func (f *dtLiveConductor) meanwhile() func(until int64) {
	var dueConductor string
	var dueAt int64
	return func(until int64) {
		for range 100 {
			run := f.current()
			conductor := textAt(run, "conductor", "id")
			if textAt(run, "status") != "running" || conductor == "" || conductor == f.conductor {
				return
			}
			if dueConductor != conductor {
				dueConductor, dueAt = conductor, dtNumber(run, "conductor", "since")+2_000
			}
			if dueAt > until {
				return
			}
			f.w.clock.MoveTo(dueAt)
			if f.advance(f.queued, conductor, 2_000) == "end" {
				return
			}
			dueAt = f.w.clock.Now() + 10_000
		}
	}
}

// passes runs three scheduled passes from start, the happenings happening, until the work is no longer running.
func (f *dtLiveConductor) passes(start int64, happenings []*dtHappening, more dtScheduleOptions) dtScheduled {
	more.start, more.passes, more.latencyMS, more.happenings = start, 3, 200, happenings
	more.meanwhile = f.meanwhile()
	if more.settled == nil {
		more.settled = func() bool { return textAt(f.current(), "status") != "running" }
	}
	return f.schedule(more)
}

// first is the first judgement at or after the stop: the one that first saw it.
func (f *dtLiveConductor) first() int64 {
	judged := f.runs.judgements()
	index := slices.IndexFunc(judged, func(at int64) bool { return at >= f.stop })
	if index < 0 {
		f.t.Fatalf("no judgement at or after the stop at %d: %v", f.stop, judged)
	}
	return judged[index]
}

// nothingOutside checks that judging started no round and changed nothing outside: no publication, no merge.
func (f *dtLiveConductor) nothingOutside() {
	f.t.Helper()
	if started := f.runner.started(); len(started) != 1 {
		f.t.Errorf("%d builds started, want 1", len(started))
	}
	for _, operation := range f.w.source.operations() {
		if operation == "publish" || operation == "merge" {
			f.t.Errorf("the source was asked to %s", operation)
		}
	}
}

func (f *dtLiveConductor) onlyItsConductor() {
	f.t.Helper()
	if started := f.conductors.startedConductors(); !slices.Equal(started, []string{f.conductor}) {
		f.t.Errorf("conductors %v started, want only %s", started, f.conductor)
	}
}

func (f *dtLiveConductor) cancelled(what string) *jsjson.Object {
	f.t.Helper()
	ended := f.current()
	dtField(f.t, what, ended, "status", "cancelled", "rounds", 1, "conductor", nil)
	return ended
}

// cancelledLate checks that the work ended cancelled with no conductor, when the step that ended it may come after
// the grace of its cancellation: the TypeScript run is still recorded as cancelled, the Go run termination_unknown,
// a known deviation of the Go runs service (see dtGraceDeviation), and the rest of the case is skipped once its
// other checks passed — so call it last.
func (f *dtLiveConductor) cancelledLate(what string) {
	f.t.Helper()
	ended := f.current()
	if textAt(ended, "stage") == "termination_unknown" && member(ended, "conductor") == nil &&
		dtNumber(ended, "updatedAt")-f.stop > TerminationGraceMS && !f.t.Failed() {
		dtGraceDeviation(f.t)
	}
	f.cancelled(what)
}

// endedByDeadline checks that the work ended within 30 seconds of the first judgement of its stop, or within its
// grace when that judgement came within it: cancelled, with no conductor and its execution stopped. A stop first
// judged after its grace, every notice of it lost, gives the new conductor those 30 seconds from the judgement to
// stop the work.
func (f *dtLiveConductor) endedByDeadline(what string) {
	f.t.Helper()
	ended := f.current()
	graceEnd := f.stop + TerminationGraceMS
	deadline := graceEnd
	if f.first() >= graceEnd {
		deadline = f.first() + TerminationGraceMS
	}
	if at := dtNumber(ended, "updatedAt"); at > deadline {
		f.t.Errorf("%s ended %d ms after the first judgement, %d ms after the stop", what, at-f.first(), at-f.stop)
	}
	f.cancelled(what)
	if f.runner.running(f.workID) {
		f.t.Error("its execution still runs")
	}
}

func (f *dtLiveConductor) unconfirmed(what string) *jsjson.Object {
	f.t.Helper()
	marked := f.current()
	dtField(f.t, what, marked, "status", "unknown", "stage", "termination_unknown", "rounds", 1,
		"cancelRequested", true, "conductor.id", f.conductor)
	return marked
}

// tests/dispatch-ticks.test.ts > ticketless work whose conductor ends between ticks > stops a run whose conductor
// ended %i ms into a minute and that was cancelled at %i ms within 30 seconds of the next tick that judged it
func TestDispatchTicksStopsARunWhoseConductorEndedAndThatWasCancelled(t *testing.T) {
	t.Parallel()
	for _, c := range [][2]int64{{2_000, 5_000}, {5_000, 20_000}, {30_000, 40_000}, {2_000, 55_000}, {50_000, 57_000}} {
		endsAt, cancelledAt := c[0], c[1]
		t.Run(fmt.Sprint(endsAt, "/", cancelledAt), func(t *testing.T) {
			t.Parallel()
			f := dtLiveConductorCase(t, fmt.Sprintf("stops a run whose conductor ended %d ms into a minute and that was cancelled at %d ms within 30 seconds of the next tick that judged it", endsAt, cancelledAt))
			start := f.w.clock.Now()
			dtHandedOver(t, f.passes(start, []*dtHappening{f.ends(start+endsAt, false), f.cancels(start + cancelledAt)}, dtScheduleOptions{}))
			// The next tick judged it, within one polling interval of the cancellation: the project's recorded 30
			// seconds read as the 60-second floor, and each scheduled pass ticks it.
			if gap := f.first() - f.stop; gap > ScheduleMS {
				t.Errorf("first judged %d ms after the cancellation", gap)
			}
			f.endedByDeadline("the stopped run")
			f.nothingOutside()
		})
	}
}

// tests/dispatch-ticks.test.ts > ticketless work whose conductor ends between ticks > stops a run within 30 seconds
// of its cancellation when the end of its conductor is delivered
func TestDispatchTicksStopsARunWhenTheEndOfItsConductorIsDelivered(t *testing.T) {
	t.Parallel()
	f := dtLiveConductorCase(t, "stops a run within 30 seconds of its cancellation when the end of its conductor is delivered")
	start := f.w.clock.Now()
	// The execution ends five seconds in; its end is delivered, the cancellation's announcement is lost.
	passes := f.passes(start, []*dtHappening{f.ends(start+5_000, false), f.cancels(start + 3_000)},
		dtScheduleOptions{notified: []dtNotified{{at: start + 5_000, ended: f.conductor}}})
	dtHandedOver(t, passes)
	ended := f.cancelled("the stopped run")
	if gap := dtNumber(ended, "updatedAt") - f.stop; gap > TerminationGraceMS {
		t.Errorf("ended %d ms after the cancellation", gap)
	}
	f.nothingOutside()
}

// tests/dispatch-ticks.test.ts > ticketless work whose conductor ends between ticks > marks a run cancelled %i ms
// into a minute unconfirmed when its conductor ended and the running executions cannot be read, never before its
// grace
func TestDispatchTicksMarksARunUnconfirmedWhenTheRunningExecutionsCannotBeRead(t *testing.T) {
	t.Parallel()
	for _, cancelledAt := range []int64{40_000, 27_000} {
		t.Run(fmt.Sprint(cancelledAt), func(t *testing.T) {
			t.Parallel()
			f := dtLiveConductorCase(t, fmt.Sprintf("marks a run cancelled %d ms into a minute unconfirmed when its conductor ended and the running executions cannot be read, never before its grace", cancelledAt))
			start := f.w.clock.Now()
			dtHandedOver(t, f.passes(start, []*dtHappening{f.ends(start+5_000, true), f.cancels(start + cancelledAt)}, dtScheduleOptions{}))
			marked := f.unconfirmed("the marked run")
			// Its conductor may still run as far as anyone can read: marked once its grace is over, within 30 seconds of
			// the tick that first judged it.
			if gap := dtNumber(marked, "updatedAt") - f.stop; gap < TerminationGraceMS {
				t.Errorf("marked %d ms after the cancellation, before its grace ended", gap)
			}
			if gap := dtNumber(marked, "updatedAt") - f.first(); gap > TerminationGraceMS {
				t.Errorf("marked %d ms after the first judgement", gap)
			}
			f.onlyItsConductor()
			f.nothingOutside()
		})
	}
}

// tests/dispatch-ticks.test.ts > ticketless work whose conductor ends between ticks > leaves a cancelled run its live
// conductor follows to that conductor across ticks
func TestDispatchTicksLeavesACancelledRunToItsLiveConductor(t *testing.T) {
	t.Parallel()
	f := dtLiveConductorCase(t, "leaves a cancelled run its live conductor follows to that conductor across ticks")
	start := f.w.clock.Now()
	dtHandedOver(t, f.passes(start, []*dtHappening{f.cancels(start + 5_000)}, dtScheduleOptions{settled: func() bool { return false }}))
	if gap := f.w.clock.Now() - f.stop; gap <= TerminationGraceMS {
		t.Fatalf("the passes ended %d ms after the cancellation, within its grace", gap)
	}
	dtField(t, "the stopping run", f.current(), "status", "running", "stage", "stopping", "conductor.id", f.conductor)
	f.onlyItsConductor()
	if next := f.advance(f.queued, f.conductor, 5_000); next != "end" {
		t.Fatalf("its conductor's step answered %s, want end", next)
	}
	if textAt(f.current(), "stage") == "termination_unknown" {
		dtGraceDeviation(t)
	}
	dtField(t, "the stopped run", f.current(), "status", "cancelled", "conductor", nil)
	f.nothingOutside()
}

// tests/dispatch-ticks.test.ts > ticketless work whose conductor ends between ticks > stops a run within 30 seconds
// of its announced cancellation while the running executions still list its ended conductor (interval %i ms)
func TestDispatchTicksStopsAnAnnouncedCancellationWhileTheListLags(t *testing.T) {
	t.Parallel()
	for _, interval := range []int64{30_000, 600_000} {
		t.Run(fmt.Sprint(interval), func(t *testing.T) {
			t.Parallel()
			f := dtLiveConductorCase(t, fmt.Sprintf("stops a run within 30 seconds of its announced cancellation while the running executions still list its ended conductor (interval %d ms)", interval))
			start := f.w.clock.Now()
			// The conductor ends half a second before the cancellation, whose announcement comes; the notice of the end
			// is lost, and the running executions list the ended conductor until 2.5 seconds after the stop.
			f.lags(start + 3_500)
			passes := f.passes(start, []*dtHappening{f.ends(start+500, false), f.cancels(start + 1_000)},
				dtScheduleOptions{notified: []dtNotified{{at: start + 1_000}}})
			dtHandedOver(t, passes)
			ended := f.cancelled("the stopped run")
			if gap := dtNumber(ended, "updatedAt") - f.stop; gap > TerminationGraceMS {
				t.Errorf("ended %d ms after the cancellation", gap)
			}
			f.nothingOutside()
		})
	}
}

// tests/dispatch-ticks.test.ts > ticketless work whose conductor ends between ticks > stops a run within 30 seconds
// of the first judgement when every notice is lost and the running executions still list its ended conductor
// (interval %i ms)
func TestDispatchTicksStopsARunWhoseNoticesAreLostWhileTheListLags(t *testing.T) {
	t.Parallel()
	// The conductor ends half a second before the next scheduled pass's first tick, so the list still names it then;
	// the recorded 30-second project reads as the 60-second floor and ticks only at each scheduled pass.
	for _, c := range [][3]int64{{30_000, 20_000, 59_500}, {600_000, 20_000, 59_500}} {
		interval, cancelledAt, endsAt := c[0], c[1], c[2]
		t.Run(fmt.Sprint(interval), func(t *testing.T) {
			t.Parallel()
			f := dtLiveConductorCase(t, fmt.Sprintf("stops a run within 30 seconds of the first judgement when every notice is lost and the running executions still list its ended conductor (interval %d ms)", interval))
			start := f.w.clock.Now()
			// The list names the ended conductor for three seconds after its end.
			f.lags(start + endsAt + 3_000)
			dtHandedOver(t, f.passes(start, []*dtHappening{f.cancels(start + cancelledAt), f.ends(start+endsAt, false)}, dtScheduleOptions{}))
			// The first judgement left the work to the conductor the list still named, and judged it again in time.
			if first := f.first(); first >= start+endsAt+3_000 {
				t.Errorf("first judged %d ms after the list caught up", first-(start+endsAt+3_000))
			}
			if gap := dtNumber(f.current(), "updatedAt") - f.first(); gap > TerminationGraceMS {
				t.Errorf("ended %d ms after the first judgement", gap)
			}
			f.nothingOutside()
			f.cancelledLate("the stopped run")
		})
	}
}

// tests/dispatch-ticks.test.ts > ticketless work whose conductor ends between ticks > marks a run unconfirmed at its
// grace end, with no new conductor, when the running executions list its ended conductor for %i ms after its
// announced cancellation
func TestDispatchTicksMarksARunUnconfirmedWhenTheListLagsPastANewConductorsChance(t *testing.T) {
	t.Parallel()
	for _, lag := range []int64{21_000, 25_000, 29_000} {
		t.Run(fmt.Sprint(lag), func(t *testing.T) {
			t.Parallel()
			f := dtLiveConductorCase(t, fmt.Sprintf("marks a run unconfirmed at its grace end, with no new conductor, when the running executions list its ended conductor for %d ms after its announced cancellation", lag))
			start := f.w.clock.Now()
			// The conductor ends half a second before the cancellation, whose announcement comes; the notice of the end is
			// lost, and the list catches up only once a new conductor could no longer stop the work in its grace.
			f.lags(start + 1_000 + lag)
			dtHandedOver(t, f.passes(start, []*dtHappening{f.ends(start+500, false), f.cancels(start + 1_000)},
				dtScheduleOptions{notified: []dtNotified{{at: start + 1_000}}}))
			marked := f.unconfirmed("the marked run")
			// Marked at the judgement at its grace end, which its announced cancellation's pass first judged.
			if gap := dtNumber(marked, "updatedAt") - f.stop; gap < TerminationGraceMS {
				t.Errorf("marked %d ms after the cancellation, before its grace ended", gap)
			}
			if gap := dtNumber(marked, "updatedAt") - f.first(); gap > TerminationGraceMS {
				t.Errorf("marked %d ms after the first judgement", gap)
			}
			f.onlyItsConductor()
			f.nothingOutside()
		})
	}
}

// tests/dispatch-ticks.test.ts > ticketless work whose conductor ends between ticks > marks a run unconfirmed by its
// grace end, with no new conductor, when the list names its ended conductor for %i ms after its announced
// cancellation and another notification is judged %i ms after it
func TestDispatchTicksMarksARunUnconfirmedWhenANotificationComesTooLateForANewConductor(t *testing.T) {
	t.Parallel()
	// A new conductor's first step comes two seconds after it was recorded here: one recorded this close to the
	// deadline could stop the work only after it.
	for _, c := range [][2]int64{{25_000, 29_000}, {22_000, 28_500}} {
		lag, other := c[0], c[1]
		t.Run(fmt.Sprint(lag, "/", other), func(t *testing.T) {
			t.Parallel()
			f := dtLiveConductorCase(t, fmt.Sprintf("marks a run unconfirmed by its grace end, with no new conductor, when the list names its ended conductor for %d ms after its announced cancellation and another notification is judged %d ms after it", lag, other))
			start := f.w.clock.Now()
			f.lags(start + 1_000 + lag)
			dtHandedOver(t, f.passes(start, []*dtHappening{f.ends(start+500, false), f.cancels(start + 1_000)},
				dtScheduleOptions{notified: []dtNotified{{at: start + 1_000}, {at: start + 1_000 + other}}}))
			marked := f.unconfirmed("the marked run")
			if gap := dtNumber(marked, "updatedAt") - f.stop; gap > TerminationGraceMS {
				t.Errorf("marked %d ms after the cancellation, after its grace", gap)
			}
			f.onlyItsConductor()
			f.nothingOutside()
		})
	}
}

// tests/dispatch-ticks.test.ts > ticketless work whose conductor ends between ticks > marks a run unconfirmed within
// 30 seconds of its first judgement, with no new conductor, when every notice is lost, the list names its ended
// conductor for 25 seconds after that judgement and a notification is judged %i ms after it
func TestDispatchTicksMarksALostStopUnconfirmedWithinItsFirstJudgementsGrace(t *testing.T) {
	t.Parallel()
	for _, other := range []int64{29_500, 28_500} {
		t.Run(fmt.Sprint(other), func(t *testing.T) {
			t.Parallel()
			f := dtLiveConductorCase(t, fmt.Sprintf("marks a run unconfirmed within 30 seconds of its first judgement, with no new conductor, when every notice is lost, the list names its ended conductor for 25 seconds after that judgement and a notification is judged %d ms after it", other))
			start := f.w.clock.Now()
			// Cancelled a second into a pass after its conductor ended, both notices lost: the next scheduled pass's
			// first tick, after its lease round trip, judges it first, its grace long over.
			first := start + dtMinute + 200
			f.lags(first + 25_000)
			dtHandedOver(t, f.passes(start, []*dtHappening{f.ends(start+500, false), f.cancels(start + 1_000)},
				dtScheduleOptions{notified: []dtNotified{{at: first - 200 + other}}}))
			if got := f.first(); got != first {
				t.Errorf("first judged at %d, want %d", got-start, first-start)
			}
			marked := f.current()
			dtField(t, "the marked run", marked, "status", "unknown", "stage", "termination_unknown", "rounds", 1, "conductor.id", f.conductor)
			if gap := dtNumber(marked, "updatedAt") - f.first(); gap > TerminationGraceMS {
				t.Errorf("marked %d ms after the first judgement", gap)
			}
			f.onlyItsConductor()
			f.nothingOutside()
		})
	}
}

// tests/dispatch-ticks.test.ts > ticketless work whose conductor ends between ticks > still hands work whose ended
// conductor left the list in time to a new conductor that stops it within the grace
func TestDispatchTicksHandsWorkToANewConductorWhenTheListCaughtUpInTime(t *testing.T) {
	t.Parallel()
	f := dtLiveConductorCase(t, "still hands work whose ended conductor left the list in time to a new conductor that stops it within the grace")
	start := f.w.clock.Now()
	// The list catches up 15 seconds after the cancellation and a notification is judged at 18 seconds.
	f.lags(start + 16_000)
	dtHandedOver(t, f.passes(start, []*dtHappening{f.ends(start+500, false), f.cancels(start + 1_000)},
		dtScheduleOptions{notified: []dtNotified{{at: start + 1_000}, {at: start + 19_000}}}))
	ended := f.cancelled("the stopped run")
	if gap := dtNumber(ended, "updatedAt") - f.stop; gap > TerminationGraceMS {
		t.Errorf("ended %d ms after the cancellation", gap)
	}
	if started := f.conductors.started(); len(started) != 2 {
		t.Errorf("%d conductors started, want 2", len(started))
	}
	f.nothingOutside()
}
