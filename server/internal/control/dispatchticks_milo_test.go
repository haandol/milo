package control

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"fmt"
	"slices"
	"sync"
	"testing"

	controlhandler "github.com/haandol/milo/server/internal/api/features/control/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/api/services"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/jsjson"
)

const dtPollingInterval = "a polling interval a MILO.md change sets > "

// dtMoved is the polling interval a written or recorded one is read as: within 60 seconds to 10 minutes, the
// profile contract's bounds since its 60-second floor. The recorded cases wrote and stored intervals of 10 and 30
// seconds, which now move up to the floor.
func dtMoved(interval int64) int64 { return min(max(interval, 60_000), 600_000) }

// dtIntervalChanges are the recorded cases' changes of the polling interval, from and to, that still change it
// under the 60-second floor: the recorded change from 30 to 10 seconds, both now read as 60 seconds, changes nothing
// and is left out.
var dtIntervalChanges = [][2]int64{{600_000, 10_000}, {10_000, 600_000}}

// dtDefinitionSHA is the commit whose MILO.md sets the polling interval given: the one of the case's recorded
// snapshots, or — when the case read it only in a process the recorder did not follow — the TypeScript case's
// sha('poll-after') snapshot, its base files with that MILO.md (see tests/support/fixtures.ts sha and snapshot).
func (c *dtCase) dtDefinitionSHA(interval int64) string {
	c.t.Helper()
	content := fmt.Sprintf("---\npolling:\n  interval_ms: %d\n---\n", interval)
	c.mu.Lock()
	defer c.mu.Unlock()
	var base *rt.RuntimeSnapshot
	for sha, snapshot := range c.snapshots {
		for _, file := range snapshot.Files {
			if file.Path != "MILO.md" || file.Content == nil {
				continue
			}
			if *file.Content == content {
				return sha
			}
			base = snapshot
		}
	}
	if base == nil {
		c.t.Fatalf("the case recorded no snapshot with a MILO.md")
	}
	digest := sha256.Sum256([]byte("poll-after"))
	sha := hex.EncodeToString(digest[:])[:40]
	snapshot := *base
	snapshot.SHA = sha
	snapshot.Files = slices.Clone(base.Files)
	for i, file := range snapshot.Files {
		if file.Path == "MILO.md" {
			text := content
			fileDigest := sha256.Sum256([]byte(text))
			file.Content, file.Digest = &text, hex.EncodeToString(fileDigest[:])
			snapshot.Files[i] = file
		}
	}
	c.snapshots[sha] = &snapshot
	return sha
}

// dtApplied notes when an observation of the factory definitions first applied the interval given (the TypeScript
// spy on factoryDefinitions.observe): once a read of every project's definitions beside the ticks returns with the
// project's definition at that interval.
type dtApplied struct {
	c        *dtCase
	interval int64
	mu       sync.Mutex
	at       *int64
}

func (a *dtApplied) when() (int64, bool) {
	a.mu.Lock()
	defer a.mu.Unlock()
	if a.at == nil {
		return 0, false
	}
	return *a.at, true
}

func (a *dtApplied) note() {
	for _, definition := range a.c.records("factoryDefinitions", func(record *jsjson.Object) bool { return textAt(record, "goal") == "product" }) {
		if dtNumber(definition, "operations", "pollIntervalMs") == a.interval {
			a.mu.Lock()
			if a.at == nil {
				now := a.c.w.clock.Now()
				a.at = &now
			}
			a.mu.Unlock()
		}
	}
}

type dtTrackedDefinitions struct {
	inner   controlhandler.FactoryDefinitions
	applied *dtApplied
}

func (d dtTrackedDefinitions) ObserveAll(ctx context.Context, until float64) error {
	err := d.inner.ObserveAll(ctx, until)
	d.applied.note()
	return err
}

// track notes when the definition reads beside the ticks of the services first apply the interval.
func (c *dtCase) track(loop *controlhandler.LoopServices, interval int64, applied *dtApplied) {
	applied.c, applied.interval = c, interval
	loop.FactoryDefinitions = dtTrackedDefinitions{inner: loop.FactoryDefinitions, applied: applied}
}

// tests/dispatch-ticks.test.ts > a polling interval a MILO.md change sets > times the polls after the tick that
// applied it: from %i ms to %i ms
func TestDispatchTicksTimesThePollsAfterTheTickThatAppliedANewInterval(t *testing.T) {
	t.Parallel()
	for _, c := range dtIntervalChanges {
		writtenBefore, written := c[0], c[1]
		before, after := dtMoved(writtenBefore), dtMoved(written)
		t.Run(fmt.Sprint(writtenBefore, "/", written), func(t *testing.T) {
			t.Parallel()
			// The project's connection, and its MILO.md at the interval before, observed before the passes.
			f := dtSeed(t, dtPollingInterval+fmt.Sprintf("times the polls after the tick that applied it: from %d ms to %d ms", writtenBefore, written), "dispatchPass", worldOptions{})
			profiles := len(f.records("profiles", nil))
			polls := f.recordPolls()
			applied := &dtApplied{}
			f.w.rewireLoop(func(loop *controlhandler.LoopServices) { f.track(loop, after, applied) })
			second := f.dtDefinitionSHA(written)
			// A MILO.md that changes only the polling interval is merged 150 seconds in.
			start := f.w.clock.Now() + 1_000
			merges := &dtHappening{at: start + 150_000, act: func() { f.branch.Store(second) }}
			passes := 6
			if max(before, after) == 600_000 {
				passes = 24
			}
			f.schedule(dtScheduleOptions{start: start, passes: passes, latencyMS: 200, happenings: []*dtHappening{merges},
				settled: func() bool {
					at, ok := applied.when()
					return ok && len(polls.after(at)) >= 2
				}})
			appliedAt, ok := applied.when()
			if !ok {
				t.Fatal("no read applied the new interval")
			}
			later := polls.after(appliedAt)
			if len(later) == 0 {
				t.Fatal("no poll after the new interval applied")
			}
			if after < before {
				// The very next poll keeps the new, shorter interval, and so do the ones after it.
				if gap := later[0] - appliedAt; gap > after+HandoffMS {
					t.Errorf("the next poll came %d ms after the change applied", gap)
				}
				if gap := dtMax(dtGaps(later)); gap > after {
					t.Errorf("polls %d ms apart after the change", gap)
				}
			} else if gap := later[0] - appliedAt; gap < after-1_000 {
				// No poll comes before the new, longer interval has passed.
				t.Errorf("the next poll came %d ms after the change applied", gap)
			}
			// A change of the polling interval alone makes no profile candidate.
			if n := len(f.records("profiles", nil)); n != profiles {
				t.Errorf("%d profiles, want %d", n, profiles)
			}
		})
	}
}

// dtHeldReads holds the source's reads of a commit's snapshot: each answers two seconds after it starts, while the
// dispatcher goes on, once answer lets the clock pass that instant.
type dtHeldReads struct {
	c       *dtCase
	mu      sync.Mutex
	pending []dtHeldRead
}

type dtHeldRead struct {
	at      int64
	release chan struct{}
}

func (c *dtCase) holdSnapshots(sha string) *dtHeldReads {
	held := &dtHeldReads{c: c}
	c.mu.Lock()
	defer c.mu.Unlock()
	c.snapshotHook = func(read string) {
		if read != sha {
			return
		}
		release := make(chan struct{})
		held.mu.Lock()
		held.pending = append(held.pending, dtHeldRead{at: c.w.clock.Now() + 2_000, release: release})
		held.mu.Unlock()
		<-release
	}
	return held
}

func (h *dtHeldReads) waiting() bool {
	h.mu.Lock()
	defer h.mu.Unlock()
	return len(h.pending) > 0
}

// answer answers the reads due by until, the earliest first, each at its instant.
func (h *dtHeldReads) answer(until int64) {
	for {
		h.mu.Lock()
		index := -1
		for i, read := range h.pending {
			if read.at <= until && (index < 0 || read.at < h.pending[index].at) {
				index = i
			}
		}
		if index < 0 {
			h.mu.Unlock()
			return
		}
		due := h.pending[index]
		h.pending = append(h.pending[:index], h.pending[index+1:]...)
		h.mu.Unlock()
		h.c.w.clock.MoveTo(due.at)
		close(due.release)
		dtSettle(nil)
	}
}

// release answers every read still held, so nothing waits on the case once it ended.
func (h *dtHeldReads) release() {
	h.mu.Lock()
	defer h.mu.Unlock()
	for _, read := range h.pending {
		close(read.release)
	}
	h.pending = nil
}

// otherProcess is another process's composition of the services over the case's store and ports, as the
// conductor step's Lambda runs one: its own project ticks and reads.
func (c *dtCase) otherProcess(change func(loop *controlhandler.LoopServices)) *services.Services {
	c.t.Helper()
	w := c.w
	composed, err := services.NewContext(platform.Dependencies{Store: w.store, Source: w.source, Events: w.tracker, Runner: c.runner,
		Origins: []string{"https://api.github.com", "https://codecommit.ap-northeast-1.amazonaws.com"}, Concurrency: 2, Now: w.clock.Now})
	if err != nil {
		c.t.Fatal(err)
	}
	other, err := services.New(composed)
	if err != nil {
		c.t.Fatal(err)
	}
	loop := other.LoopServices
	change(&loop)
	other.LoopServices = loop
	other.Loop = controlhandler.NewLoop(other.Ctx, loop)
	c.t.Cleanup(func() {
		_ = other.Close(context.Background())
		forget(other)
	})
	return other
}

// tests/dispatch-ticks.test.ts > a polling interval a MILO.md change sets > keeps the poll already scheduled and
// times the ones after it by the interval from %i ms to %i ms that %s applies
//
// The interval a read applies after the project's next poll was scheduled times the polls scheduled after it; the
// one already scheduled keeps its time (Symphony SPEC 5.3.2, 16.2), in both directions.
func TestDispatchTicksKeepsThePollAlreadyScheduledWhenALateReadAppliesANewInterval(t *testing.T) {
	t.Parallel()
	type variant struct {
		before, after int64
		where         string
	}
	var variants []variant
	for _, where := range []string{"a read that lands two seconds after its tick", "a pass a change announcement starts"} {
		for _, c := range dtIntervalChanges {
			variants = append(variants, variant{c[0], c[1], where})
		}
	}
	for _, v := range variants {
		t.Run(fmt.Sprint(v.before, "/", v.after, "/", v.where), func(t *testing.T) {
			t.Parallel()
			notified := v.where == "a pass a change announcement starts"
			f := dtSeed(t, dtPollingInterval+fmt.Sprintf("keeps the poll already scheduled and times the ones after it by the interval from %d ms to %d ms that %s applies", v.before, v.after, v.where), "dispatchPass", worldOptions{})
			clock := f.w.clock
			profiles := len(f.records("profiles", nil))
			second := f.dtDefinitionSHA(v.after)
			// The intervals as they are read: what was written moves to the bounds.
			v.before, v.after = dtMoved(v.before), dtMoved(v.after)
			// The provider read of the merged commit's snapshot answers two seconds after it starts, while the dispatcher
			// goes on.
			held := f.holdSnapshots(second)
			defer held.release()
			polls := f.recordPolls()
			applied := &dtApplied{}
			f.w.rewireLoop(func(loop *controlhandler.LoopServices) { f.track(loop, v.after, applied) })
			leases := dtNewLeases(clock, 200)
			// A MILO.md that changes only the polling interval is merged 150 seconds in; with notified, its announcement
			// starts a pass of the conductor step a second later, whose process reads the definition first.
			start := clock.Now() + 1_000
			mergeAt := start + 150_000
			merged, announced := false, false
			merge := func(until int64) {
				if !merged && mergeAt <= until {
					merged = true
					clock.MoveTo(mergeAt)
					f.branch.Store(second)
				}
				if !notified || announced || mergeAt+1_000 > until {
					return
				}
				announced = true
				clock.MoveTo(mergeAt + 1_000)
				other := f.otherProcess(func(loop *controlhandler.LoopServices) { f.track(loop, v.after, applied) })
				var answer Answer
				var failure error
				done := make(chan struct{})
				go func() {
					defer close(done)
					answer, failure = DispatchPass(context.Background(), Application{Store: leases, Services: other}, f.conductors,
						PassOptions{Now: clock.Now, TelemetryWait: Wait(0), Notified: true,
							Sleep: func(_ context.Context, ms float64, _ <-chan struct{}) {
								held.answer(clock.Now() + int64(ms))
								clock.Add(int64(ms))
							}})
				}()
				// Its read of the merged commit answers two seconds after it starts, while that pass waits for it.
				for n := 0; n < 20 && !held.waiting(); n++ {
					dtSettle(nil)
				}
				held.answer(clock.Now() + 2_000)
				<-done
				if failure != nil || answer.Status != Dispatched {
					t.Errorf("the announced pass answered %v, %v", answer, failure)
				}
				other.Loop.Settled()
			}
			sleep := func(_ context.Context, ms float64, wake <-chan struct{}) {
				until := clock.Now() + int64(ms)
				if dtSettle(wake) {
					return
				}
				merge(until)
				held.answer(until)
				clock.MoveTo(until)
			}
			passes := 7
			if max(v.before, v.after) == 600_000 {
				passes = 26
			}
			for n := range passes {
				at := start + int64(n)*dtMinute
				dtSettle(nil)
				merge(at)
				held.answer(at)
				clock.MoveTo(at)
				if _, err := DispatchPass(context.Background(), f.app(leases), f.conductors, PassOptions{Now: clock.Now,
					TelemetryWait: Wait(0), ScheduledAt: MS(at), Sleep: sleep}); err != nil {
					t.Fatal(err)
				}
				if at, ok := applied.when(); ok && len(polls.after(at)) >= 2 {
					break
				}
			}
			appliedAt, ok := applied.when()
			if !ok {
				t.Fatal("no read applied the new interval")
			}
			last := int64(0)
			for _, poll := range polls.instants() {
				if poll <= appliedAt {
					last = max(last, poll)
				}
			}
			later := polls.after(appliedAt)
			if len(later) < 2 {
				t.Fatalf("polls %v after the change applied at %d", later, appliedAt)
			}
			// The next poll comes when it was scheduled, by the interval before; the one after it by the new interval.
			if gap := later[0] - (last + v.before); gap < -1_000 || gap > 1_000 {
				t.Errorf("the next poll came %d ms off its scheduled time", gap)
			}
			if gap := later[1] - later[0] - v.after; gap < -1_000 || gap > 1_000 {
				t.Errorf("the poll after it came %d ms off the new interval", gap)
			}
			// A change of the polling interval alone makes no profile candidate.
			if n := len(f.records("profiles", nil)); n != profiles {
				t.Errorf("%d profiles, want %d", n, profiles)
			}
		})
	}
}
