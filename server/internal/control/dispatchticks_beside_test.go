package control

import (
	"context"
	"fmt"
	"slices"
	"strings"
	"sync"
	"testing"

	controlhandler "github.com/haandol/milo/server/internal/api/features/control/handler"
	projectshandler "github.com/haandol/milo/server/internal/api/features/projects/handler"
	"github.com/haandol/milo/server/internal/connectors/events"
	cstore "github.com/haandol/milo/server/internal/contract/store"
)

const dtBeside = "work a tick starts beside itself > "

// dtSlowPoll is the TypeScript slowPoll(): a manual poll of the connection a person asks for, which a tick admits as
// a control job. As it starts, a person moves the ticket out of the work states — nothing tells Milo — and the
// provider answers it only ms later, which meanwhile lets come as the clock passes it. The ticks' own polls answer
// at once.
type dtSlowPoll struct {
	f  *dtTicketWork
	ms int64

	mu         sync.Mutex
	admittedAt *int64
	movedAt    int64
	release    chan struct{}
}

func dtSlowPollOf(f *dtTicketWork, ms int64) *dtSlowPoll {
	poll := &dtSlowPoll{f: f, ms: ms}
	f.w.tracker.mu.Lock()
	defer f.w.tracker.mu.Unlock()
	f.w.tracker.poll = func() (*events.PollResult, error) {
		poll.mu.Lock()
		// A tick's own poll (the intake's scheduled one) and any poll after the manual one answer at once.
		if dtWithin("(*Intake).PollScheduled") || poll.admittedAt != nil {
			poll.mu.Unlock()
			return &events.PollResult{}, nil
		}
		at := f.w.clock.Now()
		poll.admittedAt, poll.movedAt = &at, at
		f.w.tracker.setTicket("701", dtTicket("Backlog", 1))
		release := make(chan struct{})
		poll.release = release
		poll.mu.Unlock()
		<-release
		return &events.PollResult{}, nil
	}
	return poll
}

// dtWithin reports whether the calling goroutine runs inside the function named.
func dtWithin(function string) bool {
	return strings.Contains(stackText(false), function)
}

func (p *dtSlowPoll) admitted() (int64, bool) {
	p.mu.Lock()
	defer p.mu.Unlock()
	if p.admittedAt == nil {
		return 0, false
	}
	return *p.admittedAt, true
}

func (p *dtSlowPoll) moved() int64 {
	p.mu.Lock()
	defer p.mu.Unlock()
	return p.movedAt
}

// meanwhile answers the manual poll once the clock passes ms after it was admitted.
func (p *dtSlowPoll) meanwhile(until int64) {
	p.mu.Lock()
	release := p.release
	if release == nil || p.admittedAt == nil || until < *p.admittedAt+p.ms {
		p.mu.Unlock()
		return
	}
	p.release = nil
	at := *p.admittedAt + p.ms
	p.mu.Unlock()
	p.f.w.clock.MoveTo(at)
	close(release)
	dtSettle(nil)
}

// queue queues the manual poll of the project's connection as its administrator does.
func (p *dtSlowPoll) queue() {
	f := p.f
	connection := textAt(f.one("eventConnections", "the project's connection", nil), "id")
	if _, err := NewJobs(f.w.services).Enqueue(context.Background(), f.admin(), f.project, cstore.EventsPoll, connection, nil, nil); err != nil {
		f.t.Errorf("the poll could not be queued: %v", err)
	}
}

func (p *dtSlowPoll) state() string {
	jobs := p.f.records("controlJobs", nil)
	if len(jobs) == 0 {
		return ""
	}
	return textAt(jobs[0], "state")
}

// pollInterval is the ticket work's project polling interval as applied now: the recorded project polls every 30
// seconds, which the 60-second floor of the polling interval reads as 60 seconds.
func (f *dtTicketWork) pollInterval() int64 {
	f.t.Helper()
	operations, err := projectshandler.ProjectOperations(context.Background(), f.w.services.Ctx, f.project)
	if err != nil {
		f.t.Fatal(err)
	}
	return int64(operations.PollIntervalMS)
}

// keptReading checks that the ticket's re-reads stayed one polling interval apart — but for slackMS, as long as
// another tick's own steps held the lease when one came due — and that its move stopped the work within one
// polling interval.
func (f *dtTicketWork) keptReading(movedAt, slackMS int64) {
	f.t.Helper()
	interval := f.pollInterval()
	if gap := dtMax(dtGaps(f.readInstants())); gap > interval+slackMS {
		f.t.Errorf("reads %d ms apart", gap)
	}
	dtField(f.t, "the request", f.w.record("requests", f.requests[0]), "hold.reason", "inactive")
	stopping := f.run(0)
	dtField(f.t, "the run", stopping, "cancelRequested", true)
	if gap := dtNumber(stopping, "cancelRequestedAt") - movedAt; gap > interval {
		f.t.Errorf("the stop was asked for %d ms after the move", gap)
	}
}

// tests/dispatch-ticks.test.ts > work a tick starts beside itself > keeps the tickets of running work read 30
// seconds apart while a control job that %s admits takes 45 seconds
func TestDispatchTicksKeepsReadingWhileAJobATickAdmitsTakes45Seconds(t *testing.T) {
	t.Parallel()
	for _, c := range []struct {
		where    string
		queuedAt int64
	}{{"the first tick of a scheduled pass", -1_000}, {"the last tick of a scheduled pass", 10_000}} {
		t.Run(c.where, func(t *testing.T) {
			t.Parallel()
			f := dtTicketWorkCase(t, dtBeside+fmt.Sprintf("keeps the tickets of running work read 30 seconds apart while a control job that %s admits takes 45 seconds", c.where), 200, 1)
			poll := dtSlowPollOf(f, 45_000)
			queues := &dtHappening{at: f.start + dtMinute + c.queuedAt, act: poll.queue}
			passes := f.passes(1, 3, dtScheduleOptions{happenings: []*dtHappening{queues}, meanwhile: poll.meanwhile})
			if passes.refused != 0 {
				t.Errorf("%d ticks found the lease held", passes.refused)
			}
			for index, pass := range passes.ran {
				if index > 0 && pass.begun < passes.ran[index-1].ended {
					t.Errorf("the pass scheduled at %d began before the one before it ended", pass.scheduled)
				}
			}
			if _, ok := poll.admitted(); !ok {
				t.Fatal("no tick admitted the poll")
			}
			if state := poll.state(); state != "completed" {
				t.Errorf("the job is %s, want completed", state)
			}
			f.keptReading(poll.moved(), 0)
		})
	}
}

// tests/dispatch-ticks.test.ts > work a tick starts beside itself > keeps the tickets of running work read 30
// seconds apart, every scheduled pass handing over in time, while a manual poll that cannot continue later takes %i
// ms in a pass of its own
func TestDispatchTicksRunsAManualPollInAPassOfItsOwn(t *testing.T) {
	t.Parallel()
	for _, ms := range []int64{45_000, 280_000} {
		t.Run(fmt.Sprint(ms), func(t *testing.T) {
			t.Parallel()
			f := dtTicketWorkCase(t, dtBeside+fmt.Sprintf("keeps the tickets of running work read 30 seconds apart, every scheduled pass handing over in time, while a manual poll that cannot continue later takes %d ms in a pass of its own", ms), 200, 1)
			poll := dtSlowPollOf(f, ms)
			// The poll is queued, and its own announcement lost, ten seconds into a scheduled pass.
			queues := &dtHappening{at: f.start + dtMinute + 10_000, act: poll.queue}
			var announced []int64
			passes := f.passes(1, int((ms+dtMinute-1)/dtMinute)+3, dtScheduleOptions{happenings: []*dtHappening{queues},
				meanwhile: poll.meanwhile, announced: &announced})
			// No scheduled pass ran it or waited for it: each ended before the next scheduled instant, so well inside the
			// dispatcher's 300 seconds, and the scheduled pass that found it queued announced it. The pass of its own
			// judges stops beside the poll every ten seconds, holding the controller lease for that judgement's steps
			// only: a scheduled tick that comes at such an instant waits for it once, a lease round trip.
			if passes.refused > len(passes.ran) {
				t.Errorf("%d ticks found the lease held by another in %d passes", passes.refused, len(passes.ran))
			}
			passes.refused = 0
			dtHandedOver(t, passes)
			if len(announced) == 0 || announced[0]-(f.start+dtMinute+10_000) > dtMinute {
				t.Errorf("announced at %v, want within a minute of the queueing", announced)
			}
			if _, ok := poll.admitted(); !ok {
				t.Fatal("no pass admitted the poll")
			}
			if state := poll.state(); state != "completed" {
				t.Errorf("the job is %s, want completed", state)
			}
			f.keptReading(poll.moved(), LeaseRetryMS)
		})
	}
}

// tests/dispatch-ticks.test.ts > work a tick starts beside itself > runs a manual poll whose own and first scheduled
// announcements are lost one scheduled pass later, at a polling interval of %i ms
func TestDispatchTicksRunsAManualPollWhoseAnnouncementsAreLost(t *testing.T) {
	t.Parallel()
	for _, interval := range []int64{30_000, 600_000} {
		t.Run(fmt.Sprint(interval), func(t *testing.T) {
			t.Parallel()
			f := dtTicketWorkCase(t, dtBeside+fmt.Sprintf("runs a manual poll whose own and first scheduled announcements are lost one scheduled pass later, at a polling interval of %d ms", interval), 200, 1)
			poll := dtSlowPollOf(f, 5_000)
			// The poll is queued, and its own announcement lost, ten seconds into a minute; so is the first announcement a
			// scheduled pass makes for it.
			queuedAt := f.start + dtMinute + 10_000
			queues := &dtHappening{at: queuedAt, act: poll.queue}
			var announced []int64
			passes := f.passes(1, 4, dtScheduleOptions{happenings: []*dtHappening{queues}, meanwhile: poll.meanwhile,
				announced: &announced, lost: 1})
			dtHandedOver(t, passes)
			// The scheduled pass after the one whose announcement was lost announced it again, and its pass ran it.
			if len(announced) < 2 {
				t.Fatalf("announced at %v, want twice at least", announced)
			}
			lostAt, again := announced[0], announced[1]
			if lostAt-queuedAt > dtMinute || again-lostAt > dtMinute {
				t.Errorf("announced %d and %d ms after the queueing", lostAt-queuedAt, again-queuedAt)
			}
			admittedAt, ok := poll.admitted()
			if !ok || admittedAt-again > 1_000 {
				t.Errorf("admitted %d ms after the second announcement (%v)", admittedAt-again, ok)
			}
			if state := poll.state(); state != "completed" {
				t.Errorf("the job is %s, want completed", state)
			}
			// Only the announced passes take it: once, so it ran once.
			if jobs := f.records("controlJobs", nil); len(jobs) != 1 {
				t.Errorf("%d jobs", len(jobs))
			}
		})
	}
}

// tests/dispatch-ticks.test.ts > work a tick starts beside itself > keeps the tickets of running work read 30
// seconds apart while a control job that the pass of an announcement %i ms into a minute admits takes 45 seconds
func TestDispatchTicksKeepsReadingWhileAJobAnAnnouncedPassAdmitsTakes45Seconds(t *testing.T) {
	t.Parallel()
	for _, offset := range []int64{10_000, 29_900} {
		t.Run(fmt.Sprint(offset), func(t *testing.T) {
			t.Parallel()
			f := dtTicketWorkCase(t, dtBeside+fmt.Sprintf("keeps the tickets of running work read 30 seconds apart while a control job that the pass of an announcement %d ms into a minute admits takes 45 seconds", offset), 200, 1)
			poll := dtSlowPollOf(f, 45_000)
			leases := dtNewLeases(f.w.clock, 200)
			// The announcement's pass runs beside the scheduled one, as the conductor step runs it.
			var beside sync.WaitGroup
			var answer Answer
			var failure error
			var held int64
			announces := &dtHappening{at: f.start + dtMinute + offset, act: func() {
				poll.queue()
				begun := f.w.clock.Now()
				beside.Go(func() {
					answer, failure = DispatchPass(context.Background(), f.app(leases), f.conductors, PassOptions{Now: f.w.clock.Now,
						TelemetryWait: Wait(0), Notified: true, Sleep: dtAdvancing(f.w.clock)})
				})
				// Its tick lets the controller lease go once its own steps ended, its job still running.
				dtWaitFor(t, "the poll's admission", func() bool { _, ok := poll.admitted(); return ok })
				dtWaitFor(t, "the lease's release", func() bool { return leases.controller() == nil })
				held = f.w.clock.Now() - begun
			}}
			passes := f.passes(1, 3, dtScheduleOptions{happenings: []*dtHappening{announces}, meanwhile: poll.meanwhile, leases: leases})
			beside.Wait()
			if failure != nil || answer.Status != Dispatched {
				t.Errorf("the announced pass answered %v, %v", answer, failure)
			}
			// The announcement's tick held the lease for its own steps only, not for its 45-second job.
			if held >= 1_000 {
				t.Errorf("the announced tick held the lease for %d ms", held)
			}
			dtHandedOver(t, passes)
			if state := poll.state(); state != "completed" {
				t.Errorf("the job is %s, want completed", state)
			}
			f.keptReading(poll.moved(), held)
		})
	}
}

// dtSlowBeside is the TypeScript slowBeside(): the factory-definition reads, or the ticket write-back, that a tick
// starts beside itself from at on take ms once: the provider answers only then, which meanwhile lets come as the
// clock passes it.
type dtSlowBeside struct {
	f  *dtTicketWork
	at int64
	ms int64

	mu        sync.Mutex
	startedAt *int64
	endedAt   *int64
	release   chan struct{}
}

func dtSlowBesideOf(f *dtTicketWork, work string, at, ms int64) *dtSlowBeside {
	slow := &dtSlowBeside{f: f, at: at, ms: ms}
	f.w.rewireLoop(func(loop *controlhandler.LoopServices) {
		if work == "definitions" {
			loop.FactoryDefinitions = dtSlowDefinitions{inner: loop.FactoryDefinitions, slow: slow}
		} else {
			loop.Tickets = dtSlowWriteBack{inner: loop.Tickets, slow: slow}
		}
	})
	return slow
}

// hold holds the work once, from at on, until meanwhile answers it; false when the work goes on as it would.
func (s *dtSlowBeside) hold() bool {
	s.mu.Lock()
	if s.startedAt != nil || s.f.w.clock.Now() < s.at {
		s.mu.Unlock()
		return false
	}
	now := s.f.w.clock.Now()
	s.startedAt = &now
	release := make(chan struct{})
	s.release = release
	s.mu.Unlock()
	<-release
	s.mu.Lock()
	ended := s.f.w.clock.Now()
	s.endedAt = &ended
	s.mu.Unlock()
	return true
}

func (s *dtSlowBeside) meanwhile(until int64) {
	s.mu.Lock()
	release := s.release
	if release == nil || s.startedAt == nil || until < *s.startedAt+s.ms {
		s.mu.Unlock()
		return
	}
	s.release = nil
	at := *s.startedAt + s.ms
	s.mu.Unlock()
	s.f.w.clock.MoveTo(at)
	close(release)
	dtSettle(nil)
}

func (s *dtSlowBeside) ran() (started, ended bool) {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.startedAt != nil, s.endedAt != nil
}

type dtSlowDefinitions struct {
	inner controlhandler.FactoryDefinitions
	slow  *dtSlowBeside
}

func (d dtSlowDefinitions) ObserveAll(ctx context.Context, until float64) error {
	if d.slow.hold() {
		return nil
	}
	return d.inner.ObserveAll(ctx, until)
}

type dtSlowWriteBack struct {
	inner controlhandler.TicketWriteBack
	slow  *dtSlowBeside
}

func (d dtSlowWriteBack) ReconcileAll(ctx context.Context, until float64) error {
	if d.slow.hold() {
		return nil
	}
	return d.inner.ReconcileAll(ctx, until)
}

// tests/dispatch-ticks.test.ts > work a tick starts beside itself > ends every scheduled pass at its handoff and
// keeps the tickets of running work read 30 seconds apart while the %s a tick starts beside itself take %i ms
func TestDispatchTicksEndsEveryPassAtItsHandoffWhileSlowWorkGoesOnBeside(t *testing.T) {
	t.Parallel()
	for _, c := range []struct {
		work string
		ms   int64
	}{{"definitions", 280_000}, {"definitions", 330_000}, {"write-back", 280_000}} {
		t.Run(fmt.Sprint(c.work, "/", c.ms), func(t *testing.T) {
			t.Parallel()
			f := dtTicketWorkCase(t, dtBeside+fmt.Sprintf("ends every scheduled pass at its handoff and keeps the tickets of running work read 30 seconds apart while the %s a tick starts beside itself take %d ms", c.work, c.ms), 200, 1)
			slow := dtSlowBesideOf(f, c.work, f.start+dtMinute+5_000, c.ms)
			passes := f.passes(1, int((c.ms+dtMinute-1)/dtMinute)+2, dtScheduleOptions{meanwhile: slow.meanwhile, announced: &[]int64{}})
			if started, ended := slow.ran(); !started || !ended {
				t.Fatalf("the slow work started %v, ended %v", started, ended)
			}
			// No scheduled pass waited for it: each ended before the next scheduled instant, whose ticks kept their time.
			dtHandedOver(t, passes)
			if gap := dtMax(dtGaps(f.readInstants())); gap > f.pollInterval() {
				t.Errorf("reads %d ms apart", gap)
			}
			dtField(t, "the run", f.run(0), "status", "running", "cancelRequested", false)
		})
	}
}

// tests/dispatch-ticks.test.ts > work a tick starts beside itself > marks a stop whose notices are all lost within
// 30 seconds of its first judgement while the definition reads beside the ticks take 330 seconds
func TestDispatchTicksMarksALostStopWhileSlowDefinitionReadsGoOn(t *testing.T) {
	t.Parallel()
	f := dtTicketWorkCase(t, dtBeside+"marks a stop whose notices are all lost within 30 seconds of its first judgement while the definition reads beside the ticks take 330 seconds", 200, 1)
	slow := dtSlowBesideOf(f, "definitions", f.start+dtMinute+5_000, 330_000)
	// The run's conductor ends with its notice lost, the running executions cannot be read, and the run is cancelled
	// 221 seconds in, that notice lost too.
	conductor := textAt(f.run(0), "conductor", "id")
	ends := &dtHappening{at: f.start + dtMinute + 200_000, act: func() {
		f.w.conductors.end(conductor)
		f.conductors.live(func(map[string]struct{}) (map[string]struct{}, bool, error) {
			return nil, false, fmt.Errorf("The running executions could not be listed.")
		})
	}}
	var stop int64
	cancels := &dtHappening{at: f.start + dtMinute + 221_000, act: func() { stop = f.cancel(f.queued[0]) }}
	passes := f.passes(1, 7, dtScheduleOptions{happenings: []*dtHappening{ends, cancels}, meanwhile: slow.meanwhile, announced: &[]int64{}})
	dtHandedOver(t, passes)
	judged := f.runs.judgements()
	index := slices.IndexFunc(judged, func(at int64) bool { return at >= stop })
	if index < 0 {
		t.Fatal("no judgement after the stop")
	}
	first := judged[index]
	marked := f.run(0)
	dtField(t, "the marked run", marked, "status", "unknown", "stage", "termination_unknown", "conductor.id", conductor)
	if gap := dtNumber(marked, "updatedAt") - first; gap > TerminationGraceMS {
		t.Errorf("marked %d ms after the first judgement", gap)
	}
	if gap := dtNumber(marked, "updatedAt") - stop; gap < TerminationGraceMS {
		t.Errorf("marked %d ms after the stop, before its grace ended", gap)
	}
}
