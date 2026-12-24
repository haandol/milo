package control

import (
	"context"
	"math"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/haandol/milo/server/internal/jsjson"
)

// A project this process never ticked is due at once, by the polling interval in effect now (60 seconds by
// default); a tick counts for the scheduled instant of the pass that ran it, so latency does not stretch the
// interval.
func TestTickedSchedulesTheNextTickAnIntervalAfterTheInstantItCountsFor(t *testing.T) {
	t.Parallel()
	w := newWorld(t, worldOptions{})
	ctx := t.Context()
	first, err := NextTick(ctx, w.services, "project-1")
	if err != nil || !math.IsInf(first.Due, -1) || first.Interval != 60_000 {
		t.Fatalf("first tick %+v, %v", first, err)
	}
	for _, at := range []float64{1_000, 61_000, 180_000} {
		if err := Ticked(ctx, w.services, []string{"project-1"}, at); err != nil {
			t.Fatal(err)
		}
		next, err := NextTick(ctx, w.services, "project-1")
		if err != nil || next.Due != at+60_000 || next.Interval != 60_000 {
			t.Fatalf("ticked for %v: next %+v", at, next)
		}
	}
	// The ticks are kept per services: another composition ticks its projects at once.
	other := newWorld(t, worldOptions{})
	if next, err := NextTick(ctx, other.services, "project-1"); err != nil || !math.IsInf(next.Due, -1) {
		t.Fatalf("another composition's tick %+v, %v", next, err)
	}
	forget(w.services)
	if next, err := NextTick(ctx, w.services, "project-1"); err != nil || !math.IsInf(next.Due, -1) {
		t.Fatalf("a forgotten tick %+v, %v", next, err)
	}
}

// The schedule's minutes: a pass runs the ticks of the scheduled instant it started for, or the last one before it
// started, ends by five seconds before the next one, and a pass a notification starts stays for a grace and its
// handoff at most, never past its limit.
func TestAPassIsTimedByTheScheduledInstantItRunsAndTheNextOne(t *testing.T) {
	t.Parallel()
	for _, c := range []struct {
		name                           string
		projects                       bool
		phase, started, handoffBy      float64
		instant, next, handoff, ending float64
	}{
		{"scheduled at its instant", true, 0, 0, math.Inf(1), 0, 60_000, 55_000, 60_000},
		{"scheduled, started late", true, 0, 12_000, math.Inf(1), 0, 60_000, 55_000, 60_000},
		{"scheduled, started a minute late", true, 0, 72_000, math.Inf(1), 60_000, 120_000, 115_000, 120_000},
		{"scheduled at its limit", true, 0, 0, 20_000, 0, 60_000, 20_000, 20_000},
		{"notified", false, 7_000, 7_000, math.Inf(1), 7_000, 67_000, 62_000, 42_000},
		{"notified at its limit", false, 7_000, 7_000, 10_000, 7_000, 67_000, 10_000, 10_000},
	} {
		p := &tickPass{plan: passPlan{phase: c.phase, projects: c.projects}, started: c.started, limit: c.handoffBy}
		p.minute(p.scheduledAfter(c.started))
		next, handoff, end := p.timing()
		if p.instant != c.instant || next != c.next || handoff != c.handoff || end != c.ending {
			t.Errorf("%s: instant %v next %v handoff %v end %v", c.name, p.instant, next, handoff, end)
		}
	}
}

// A scheduled pass ticks every active project whose tick comes due before the next scheduled pass, which would
// run it late, and no other: a project polled every 90 seconds ticks at the scheduled minute before each of its
// ticks comes due, never more than its interval after the last one.
func TestTheProjectsDueAreThoseWhoseTickComesBeforeTheNextScheduledPass(t *testing.T) {
	t.Parallel()
	c := recordedTest(t, "records the gauges once a scheduled pass, and a run end as progress")
	w := amWorld(t, c.call(t, "dispatchPass", 0), worldOptions{})
	ctx := t.Context()
	project := textAt(amOne(t, w, "projects", func(*jsjson.Object) bool { return true }), "id")
	due, err := DueProjects(ctx, w.services, 60_000)
	if err != nil || !due[project] {
		t.Fatalf("a project never ticked: %v, %v", due, err)
	}
	schedule(w.services, project, ScheduledTick{Due: 90_000, Interval: 90_000})
	if due, err := DueProjects(ctx, w.services, 90_000); err != nil || due[project] {
		t.Fatalf("due at the next pass's instant, before it: %v, %v", due, err)
	}
	if due, err := DueProjects(ctx, w.services, 120_000); err != nil || !due[project] {
		t.Fatalf("due before the next pass's instant: %v, %v", due, err)
	}
}

// An idle scheduled pass — no work runs, nothing is queued, no read or stop is due — runs its one tick and ends at
// once: it never waits for a later tick, which the next scheduled pass runs.
func TestAnIdleScheduledPassEndsWithoutWaiting(t *testing.T) {
	t.Parallel()
	w := newWorld(t, worldOptions{Now: 1_800_000_000_000})
	start := w.clock.Now()
	slept := 0
	answer, err := w.pass(PassOptions{ScheduledAt: MS(start), Announce: func(context.Context) error { return nil },
		Sleep: func(context.Context, float64, <-chan struct{}) { slept++ }})
	if err != nil || answer.Status != Dispatched {
		t.Fatalf("answer %+v, %v", answer, err)
	}
	if slept != 0 || w.clock.Now() != start {
		t.Fatalf("slept %d times, the clock moved %d ms", slept, w.clock.Now()-start)
	}
}

// A scheduled pass runs the tick of a project polled every 90 seconds that comes due half a minute after its
// instant at once, counted for that instant, and ends: it does not stay awake until the tick comes due.
func TestAScheduledPassRunsATickDueBeforeTheNextPassAtOnceAndEnds(t *testing.T) {
	t.Parallel()
	c := recordedTest(t, "records the gauges once a scheduled pass, and a run end as progress")
	w := amWorld(t, c.call(t, "dispatchPass", 0), worldOptions{})
	// The definition reads and tracker reads the tick starts beside itself answer at once: the pass decides once
	// they landed, whatever the store's writes of them take in real time.
	w.landing = landedAll(t)
	project := textAt(amOne(t, w, "projects", func(*jsjson.Object) bool { return true }), "id")
	start := w.clock.Now()
	schedule(w.services, project, ScheduledTick{Due: float64(start + 30_000), Interval: 90_000})
	slept := 0
	answer, err := w.pass(PassOptions{ScheduledAt: MS(start), Announce: func(context.Context) error { return nil },
		Sleep: func(context.Context, float64, <-chan struct{}) { slept++ }})
	if err != nil || answer.Status != Dispatched {
		t.Fatalf("answer %+v, %v", answer, err)
	}
	if slept != 0 {
		t.Fatalf("slept %d times", slept)
	}
	if next, err := NextTick(t.Context(), w.services, project); err != nil || next.Due != float64(start)+60_000 {
		t.Fatalf("next tick %+v, %v", next, err)
	}
}

// Earliest is the earliest known instant.
func TestEarliestIsTheEarliestKnownInstant(t *testing.T) {
	t.Parallel()
	at := func(v float64) *float64 { return &v }
	if got := Earliest(nil, nil); got != nil {
		t.Fatalf("answered %v", *got)
	}
	if got := Earliest(at(5), nil, at(3), at(4)); got == nil || *got != 3 {
		t.Fatalf("answered %v", got)
	}
}

// Work beside a tick runs each time its wait has passed, never overlapping itself, a failing run is made again at
// the next instant, and nothing runs once stop returned, which waits for the run in progress (-race).
func TestWorkBesideATickNeverOverlapsAndStopsForGood(t *testing.T) {
	t.Parallel()
	var running, overlaps, runs atomic.Int32
	var mu sync.Mutex
	stop := besideWork(func() time.Duration { return time.Millisecond }, func() {
		if running.Add(1) > 1 {
			overlaps.Add(1)
		}
		runs.Add(1)
		time.Sleep(2 * time.Millisecond)
		running.Add(-1)
		mu.Lock()
		defer mu.Unlock()
		if runs.Load() == 2 {
			panic("a failing run")
		}
	}, nil)
	eventually(t, "five runs", func() bool { return runs.Load() >= 5 })
	stop()
	after := runs.Load()
	time.Sleep(10 * time.Millisecond)
	if overlaps.Load() != 0 || runs.Load() != after || running.Load() != 0 {
		t.Fatalf("overlaps %d, runs %d then %d, running %d", overlaps.Load(), after, runs.Load(), running.Load())
	}
	stop()
}
