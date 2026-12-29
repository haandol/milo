package control

import (
	"fmt"
	"slices"
	"testing"

	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

const dtBecomesReady = "work that becomes ready while another project ticks > "

// dtTwoProjects is the TypeScript twoProjects(): running code work A of a project polled every 30 seconds, which a
// scheduled pass ticks, and a second project polled every ten minutes whose request B is analysed at analyse's
// instant — or before A takes its place, with ready — and then waits for its code work.
type dtTwoProjects struct {
	*dtCase
	first             int64
	other             string
	queued, conductor string
}

func dtTwoProjectsCase(t *testing.T, name string, concurrency int) *dtTwoProjects {
	t.Helper()
	c := dtSeed(t, dtBecomesReady+name, "dispatchPass", worldOptions{Concurrency: concurrency})
	f := &dtTwoProjects{dtCase: c}
	f.other = textAt(c.one("projects", "the other project", func(record *jsjson.Object) bool {
		return textAt(record, "name") == "Other project"
	}), "id")
	busy := textAt(c.one("projects", "the busy project", func(record *jsjson.Object) bool {
		return textAt(record, "name") == "Busy project"
	}), "id")
	f.queued = textAt(c.one("runs", "A's code work", func(record *jsjson.Object) bool {
		return textAt(record, "kind") == "change" && textAt(record, "projectId") == busy
	}), "id")
	c.w.runner.hold()
	f.first = c.w.clock.Now()
	c.schedule(dtScheduleOptions{start: f.first, passes: 1, latencyMS: 200})
	f.conductor = textAt(c.w.record("runs", f.queued), "conductor", "id")
	c.startRound(f.queued, f.conductor)
	return f
}

// isB is whether a record is of B, the other project's request, or its analysis.
func (f *dtTwoProjects) isB(record *jsjson.Object) bool {
	return textAt(record, "projectId") == f.other
}

// analyse is B's coming at at and its analysis at once, which makes it ready: the records the TypeScript case's
// analysis wrote are written as it recorded them — the request, its analysis run and its review session.
func (f *dtTwoProjects) analyse(at int64) *dtHappening {
	return &dtHappening{at: at, act: func() {
		requests := f.later("requests", func(record *jsjson.Object) bool {
			return f.isB(record) && textAt(record, "title") == "Fix readme"
		})
		if len(requests) != 1 {
			f.t.Errorf("the case recorded %d requests B", len(requests))
			return
		}
		b := textAt(parsedObject(f.t, requests[0]), "id")
		f.write("requests", requests)
		f.write("runs", f.later("runs", func(record *jsjson.Object) bool {
			return textAt(record, "requestId") == b && textAt(record, "kind") == "analysis"
		}))
		f.write("reviews", f.later("reviews", func(record *jsjson.Object) bool { return textAt(record, "requestId") == b }))
		dtField(f.t, "B", f.w.record("requests", b), "state", "ready")
	}}
}

// work is B's code work; nil while there is none.
func (f *dtTwoProjects) work() *jsjson.Object {
	found := f.records("runs", func(record *jsjson.Object) bool {
		return f.isB(record) && textAt(record, "kind") == "change"
	})
	if len(found) == 0 {
		return nil
	}
	return found[0]
}

// tests/dispatch-ticks.test.ts > work that becomes ready while another project ticks > starts at once when its
// readiness is announced %i ms into a minute, and only once when the next tick runs
func TestDispatchTicksStartsWorkAtOnceWhenItsReadinessIsAnnounced(t *testing.T) {
	t.Parallel()
	for _, offset := range []int64{3_000, 23_000, 57_000} {
		t.Run(fmt.Sprint(offset), func(t *testing.T) {
			t.Parallel()
			f := dtTwoProjectsCase(t, fmt.Sprintf("starts at once when its readiness is announced %d ms into a minute, and only once when the next tick runs", offset), 0)
			readyAt := f.first + dtMinute + offset
			passes := f.schedule(dtScheduleOptions{start: f.first + dtMinute, passes: 2, latencyMS: 200,
				happenings: []*dtHappening{f.analyse(readyAt)}, notified: []dtNotified{{at: readyAt}}})
			dtHandedOver(t, passes)
			work := f.work()
			if work == nil {
				t.Fatal("B has no code work")
			}
			dtField(t, "B's work", work, "status", "running", "conductor.confirmed", true)
			// The announced pass claimed it as it came, while the other project's pass waited between its ticks.
			if at, ok := f.conductors.firstStarted(textAt(work, "id")); !ok || at-readyAt > 1_000 {
				t.Errorf("its conductor started %d ms after its readiness (%v)", at-readyAt, ok)
			}
			started := f.conductors.startedRuns()
			slices.Sort(started)
			want := []string{f.queued, textAt(work, "id")}
			slices.Sort(want)
			if !slices.Equal(started, want) {
				t.Errorf("conductors of %v started, want one each of %v", started, want)
			}
		})
	}
}

// tests/dispatch-ticks.test.ts > work that becomes ready while another project ticks > starts as soon as a tick that
// holds the lease when its readiness is announced lets it go
func TestDispatchTicksStartsReadyWorkOnceTheTickHoldingTheLeaseLetsItGo(t *testing.T) {
	t.Parallel()
	f := dtTwoProjectsCase(t, "starts as soon as a tick that holds the lease when its readiness is announced lets it go", 0)
	readyAt := f.first + dtMinute + 13_000
	leases := dtNewLeases(f.w.clock, 200)
	// A tick holds the lease for two more seconds when the announcement comes.
	holds := &dtHappening{at: readyAt, act: func() {
		leases.mu.Lock()
		leases.held = &store.Lease{Name: ControllerLease, Owner: "a long tick", Generation: 99, ExpiresAt: readyAt + 2_000}
		leases.mu.Unlock()
	}}
	passes := f.schedule(dtScheduleOptions{start: f.first + dtMinute, passes: 1, latencyMS: 200,
		happenings: []*dtHappening{f.analyse(readyAt), holds}, notified: []dtNotified{{at: readyAt}}, leases: leases})
	if len(passes.ran) != 1 {
		t.Fatalf("%d passes ran", len(passes.ran))
	}
	work := f.work()
	if work == nil {
		t.Fatal("B has no code work")
	}
	at, ok := f.conductors.firstStarted(textAt(work, "id"))
	if !ok || at-readyAt < 2_000 || at-readyAt > 3_000 {
		t.Errorf("its conductor started %d ms after its readiness (%v), want 2 to 3 seconds", at-readyAt, ok)
	}
}

// tests/dispatch-ticks.test.ts > work that becomes ready while another project ticks > keeps ready work waiting while
// the installation has no free place, and starts it once a conductor end frees one
func TestDispatchTicksStartsReadyWorkOnceAConductorEndFreesAPlace(t *testing.T) {
	t.Parallel()
	// B was ready before the first pass, which queued its work behind A's, which holds the only place.
	f := dtTwoProjectsCase(t, "keeps ready work waiting while the installation has no free place, and starts it once a conductor end frees one", 1)
	if work := f.work(); work == nil || textAt(work, "status") != "queued" {
		t.Fatalf("B's work is %v, want queued", work)
	}
	endsAt := f.first + dtMinute + 25_000
	together := 0
	finishes := &dtHappening{at: endsAt, act: func() {
		f.w.runner.release()
		if next := f.advance(f.queued, f.conductor, 5_000); next != "end" {
			t.Errorf("A's step answered %s, want end", next)
		}
		f.w.conductors.end(f.conductor)
	}}
	passes := f.schedule(dtScheduleOptions{start: f.first + dtMinute, passes: 2, latencyMS: 200,
		happenings: []*dtHappening{finishes}, notified: []dtNotified{{at: endsAt, ended: f.conductor}},
		meanwhile: func(int64) {
			running := f.records("runs", func(record *jsjson.Object) bool { return textAt(record, "status") == "running" })
			if len(running) > 1 {
				together++
			}
		}})
	dtHandedOver(t, passes)
	if together != 0 {
		t.Errorf("two runs ran together %d times", together)
	}
	work := f.work()
	at, ok := f.conductors.firstStarted(textAt(work, "id"))
	if !ok || at < endsAt || at-endsAt > 1_000 {
		t.Errorf("its conductor started %d ms after the end (%v), want within a second", at-endsAt, ok)
	}
	if started := f.conductors.startedRuns(); !slices.Equal(started, []string{f.queued, textAt(work, "id")}) {
		t.Errorf("conductors of %v started, want A's then B's", started)
	}
}
