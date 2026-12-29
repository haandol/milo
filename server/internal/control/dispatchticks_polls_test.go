package control

import (
	"fmt"
	"slices"
	"sync"
	"testing"

	"github.com/haandol/milo/server/internal/connectors/events"
	"github.com/haandol/milo/server/internal/store"
)

// dtPolls records when the tracker was polled; each poll answers no events, as the TypeScript fixture's tracker did.
type dtPolls struct {
	mu sync.Mutex
	at []int64
}

func (c *dtCase) recordPolls() *dtPolls {
	polls := &dtPolls{}
	c.w.tracker.mu.Lock()
	defer c.w.tracker.mu.Unlock()
	c.w.tracker.poll = func() (*events.PollResult, error) {
		polls.mu.Lock()
		polls.at = append(polls.at, c.w.clock.Now())
		polls.mu.Unlock()
		return &events.PollResult{}, nil
	}
	return polls
}

func (p *dtPolls) instants() []int64 {
	p.mu.Lock()
	defer p.mu.Unlock()
	return slices.Clone(p.at)
}

// after are the polls later than at.
func (p *dtPolls) after(at int64) []int64 {
	var out []int64
	for _, poll := range p.instants() {
		if poll > at {
			out = append(out, poll)
		}
	}
	return out
}

// tests/dispatch-ticks.test.ts > a connection polled more often than the schedule, across scheduled passes a minute
// apart > is polled at each tick, at most its interval of %i ms after the last, when a tick takes %i ms before its
// first read. An interval shorter than the schedule's minute is out of the bounds now and is read as the 60-second
// floor: the connection is polled once each scheduled pass, at most that interval after the last.
func TestDispatchTicksPollsAConnectionOfAShorterRecordedIntervalOnceAPass(t *testing.T) {
	t.Parallel()
	for _, c := range [][2]int64{{10_000, 200}, {10_000, 1_000}, {25_000, 200}, {25_000, 1_000}} {
		interval, latency := c[0], c[1]
		t.Run(fmt.Sprint(interval, "/", latency), func(t *testing.T) {
			t.Parallel()
			// The case's project has its connection, and its MILO.md sets the interval, observed before the passes.
			f := dtSeed(t, fmt.Sprintf("a connection polled more often than the schedule, across scheduled passes a minute apart > is polled at each tick, at most its interval of %d ms after the last, when a tick takes %d ms before its first read", interval, latency), "dispatchPass", worldOptions{})
			polls := f.recordPolls()
			passes := f.schedule(dtScheduleOptions{start: f.w.clock.Now() + 1_000, passes: 4, latencyMS: latency})
			instants := polls.instants()
			if n := len(instants); int64(n) < 3*dtMinute/dtFloorIntervalMS {
				t.Errorf("%d polls, want %d at least", n, 3*dtMinute/dtFloorIntervalMS)
			}
			if gap := dtMax(dtGaps(instants)); gap > dtFloorIntervalMS {
				t.Errorf("polls %d ms apart: %v", gap, instants)
			}
			dtHandedOver(t, passes)
		})
	}
}

// tests/dispatch-ticks.test.ts > the factory gauges > are queued at every scheduled pass of a quiet installation
// whose project polls every %i ms
func TestDispatchTicksQueuesTheFactoryGaugesAtEveryScheduledPass(t *testing.T) {
	t.Parallel()
	for _, interval := range []int64{30_000, 600_000} {
		t.Run(fmt.Sprint(interval), func(t *testing.T) {
			t.Parallel()
			// A request waiting for a person gives the gauges something to count.
			f := dtSeed(t, fmt.Sprintf("the factory gauges > are queued at every scheduled pass of a quiet installation whose project polls every %d ms", interval), "dispatchPass", worldOptions{Telemetry: true})
			passes := f.schedule(dtScheduleOptions{start: f.w.clock.Now(), passes: 5, latencyMS: 200})
			dtHandedOver(t, passes)
			// One a pass, whatever the project's ticks.
			points := f.w.telemetry.points("milo.factory.in_flight")
			for _, pass := range passes.ran {
				n := 0
				for _, point := range points {
					if point.At >= float64(pass.begun) && point.At <= float64(pass.ended) {
						n++
					}
				}
				if n != 1 {
					t.Errorf("the pass scheduled at %d queued %d gauges, want 1", pass.scheduled, n)
				}
			}
		})
	}
}

// tests/dispatch-ticks.test.ts > a tick that cannot take the controller lease in time > is not counted as run, so
// its project ticks at the first scheduled pass after the lease is let go (interval %i ms)
func TestDispatchTicksCountsNoTickThatCouldNotTakeTheLease(t *testing.T) {
	t.Parallel()
	for _, interval := range []int64{600_000, 120_000, 30_000} {
		t.Run(fmt.Sprint(interval), func(t *testing.T) {
			t.Parallel()
			f := dtTicketWorkCase(t, fmt.Sprintf("a tick that cannot take the controller lease in time > is not counted as run, so its project ticks at the first scheduled pass after the lease is let go (interval %d ms)", interval), 200, 1)
			leases := dtNewLeases(f.w.clock, 200)
			// The project's tick comes due again at this scheduled minute, while another tick holds the lease for 36
			// seconds, longer than the pass waits for it.
			dueMinute := max(1, (interval+dtMinute/2)/dtMinute)
			blocked := f.start + dueMinute*dtMinute
			var statuses []Status
			for n := int64(1); n <= dueMinute+2; n++ {
				at := f.start + n*dtMinute
				f.w.clock.MoveTo(at)
				if at == blocked {
					leases.mu.Lock()
					leases.held = &store.Lease{Name: ControllerLease, Owner: "another tick", Generation: 99, ExpiresAt: at + 35_000}
					leases.mu.Unlock()
				}
				answer, err := DispatchPass(t.Context(), f.app(leases), f.conductors, PassOptions{Now: f.w.clock.Now,
					TelemetryWait: Wait(0), ScheduledAt: MS(at), Sleep: dtAdvancing(f.w.clock)})
				if err != nil {
					t.Fatal(err)
				}
				statuses = append(statuses, answer.Status)
			}
			if !slices.Contains(statuses, Standby) {
				t.Fatalf("statuses %v, want a standby", statuses)
			}
			next := slices.IndexFunc(f.reads(), func(read trackerRead) bool { return read.At > blocked })
			if next < 0 {
				t.Fatal("no read after the blocked minute")
			}
			at := f.reads()[next].At
			if at <= blocked+35_000 {
				t.Errorf("the next read came at %d, while the lease was held", at-blocked)
			}
			// The first pass after the lease was let go ticks the project: one polling interval and a minute at most
			// after the tick before the one it could not run.
			if at-(blocked-interval) > interval+dtMinute+1_000 {
				t.Errorf("the next read came %d ms after the tick before", at-(blocked-interval))
			}
		})
	}
}
