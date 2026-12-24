package control

import (
	"context"
	"math"
	"slices"
	"sync"
	"time"

	controlhandler "github.com/haandol/milo/server/internal/api/features/control/handler"
	runshandler "github.com/haandol/milo/server/internal/api/features/runs/handler"
	ticketshandler "github.com/haandol/milo/server/internal/api/features/tickets/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/api/platform/ports"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	"github.com/haandol/milo/server/internal/api/services"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/store"
)

// Store is the part of the canonical store a pass uses: the leases it holds and the guard every guarded
// transaction checks.
type Store interface {
	AcquireLease(ctx context.Context, name, owner string, now, durationMs int64) (*store.Lease, error)
	RenewLease(ctx context.Context, lease store.Lease, now, durationMs int64) (*store.Lease, error)
	ReleaseLease(ctx context.Context, lease store.Lease) error
	AssertLease(ctx context.Context, lease store.Lease, now int64) error
	SetLeaseGuard(guard store.Guard)
}

var _ Store = (*store.Store)(nil)

// Application is what a pass runs on: the store its leases are held in and the composed services.
type Application struct {
	Store    Store
	Services *services.Services
	// runs and telemetry stand in for the services' runs and factory telemetry when set, and landing for the
	// pass's real-time wait for what lands at once (see landWithin).
	runs      passRuns
	telemetry passTelemetry
	landing   landing
}

// passRuns is what a pass asks of the runs service.
type passRuns interface {
	JudgeStops(ctx context.Context, conductors ports.ConductorPort, horizon *float64) (*float64, error)
	Dispatch(ctx context.Context, conductors ports.ConductorPort, options runshandler.DispatchOptions) (*float64, error)
	RecoverPublications(ctx context.Context, admittedBefore float64) error
	ConfirmEnds(ctx context.Context) error
}

// passTelemetry is what a pass asks of the factory telemetry.
type passTelemetry interface {
	Snapshot(ctx context.Context) error
	AlarmSnapshot(ctx context.Context) error
	Send(wait time.Duration)
}

func (a Application) passRuns() passRuns {
	if a.runs != nil {
		return a.runs
	}
	return a.Services.Runs
}

func (a Application) passTelemetry() passTelemetry {
	if a.telemetry != nil {
		return a.telemetry
	}
	return a.Services.FactoryTelemetry
}

func (a Application) passLanding() landing {
	if a.landing != nil {
		return a.landing
	}
	return landWithin
}

// landing lets what a pass started beside its ticks that answers at once land before the pass decides how long it
// waits: signal closes once something landed, and landed reports, without waiting, whether all of it has.
type landing func(signal func() <-chan struct{}, landed func() bool)

// landWithin waits for signal to close, within landingWait of real time and never longer, as the TypeScript pass
// lets what answers at once land within one turn of its event loop (a race with setImmediate).
func landWithin(signal func() <-chan struct{}, _ func() bool) {
	timer := time.NewTimer(landingWait)
	defer timer.Stop()
	select {
	case <-signal():
	case <-timer.C:
	}
}

// TickKind is what a tick does: Judge only judges work that has to stop and writes what the reads beside the
// ticks landed while the pass held no lease for it; Claim also queues and claims work, once a read landed
// something a tick should see; Cleanup does the duties every tick has; Full also queues and claims work,
// reconciles the due projects' pull requests and admits jobs. Every tick but Judge starts the tracker reads due
// then, a claiming one once its claim picked its work.
type TickKind string

// The tick kinds.
const (
	Judge   TickKind = "judge"
	Claim   TickKind = "claim"
	Cleanup TickKind = "cleanup"
	Full    TickKind = "full"
)

// Sleep waits ms milliseconds of the pass's clock, or until wake closes (a tracker read beside the ticks landed)
// or ctx ends.
type Sleep func(ctx context.Context, ms float64, wake <-chan struct{})

// passPlan is how a pass runs, from its options.
type passPlan struct {
	budgetMS    float64
	every       time.Duration
	phase       float64
	handoffBy   float64
	projects    bool
	leaseWaitMS float64
	announce    func(ctx context.Context) error
	// renew is how often, in real time, the pass renews the leases it holds.
	renew time.Duration
}

// background is the work beside a pass's ticks while it runs: the background lease it holds, and its control
// jobs.
type background struct {
	mu    sync.Mutex
	lease *store.Lease
	jobs  *Jobs
	stop  chan struct{}
	ended chan struct{}
}

func (b *background) held() store.Lease {
	b.mu.Lock()
	defer b.mu.Unlock()
	return *b.lease
}

// tickPass is one pass's ticks.
type tickPass struct {
	app        Application
	s          *services.Services
	runs       passRuns
	telemetry  passTelemetry
	st         Store
	conductors ports.ConductorPort
	now        func() float64
	sleep      Sleep
	land       landing
	plan       passPlan

	started        float64
	budgetEnd      float64
	limit          float64
	detachableOnly bool
	owner          string

	mu sync.Mutex
	// instant is the scheduled instant this pass runs the ticks of, and next the scheduled pass after it; handoff
	// and end follow from next (see minute).
	instant, next, handoff, end float64
	// stops is the next stop or grace end the last judgement answered, while it is still to come.
	stops *float64
	// tickLease is the controller lease of the tick running now, if one runs.
	tickLease *store.Lease
	// work is the work beside the ticks this pass holds the background lease for.
	work *background
	// readsLease is the lease a scheduled pass holds for what its tracker reads land.
	readsLease *store.Lease
	session    *ticketshandler.ReadSession
	deferring  bool
}

func (p *tickPass) scheduledAfter(at float64) float64 {
	return p.plan.phase + ScheduleMS*(math.Floor((at-p.plan.phase)/ScheduleMS)+1)
}

// minute times the pass by the scheduled instant of the pass after it: the pass runs the ticks of the scheduled
// instant before that one, and ends by its handoff.
func (p *tickPass) minute(scheduled float64) {
	p.mu.Lock()
	defer p.mu.Unlock()
	p.next = scheduled
	p.instant = math.Max(p.plan.phase, p.next-ScheduleMS)
	p.handoff = math.Min(p.next-HandoffMS, p.limit)
	// A scheduled pass judges a stop or grace end it knows of only until the next scheduled pass, whose first tick
	// judges it then; a pass a notification starts stays to judge a stop of the work it judged for as long as a
	// grace, and longer only for a stop or grace end it knows of (see setStops).
	if p.plan.projects {
		p.end = math.Min(p.next, p.limit)
	} else {
		p.end = math.Min(p.started+TerminationGraceMS+HandoffMS, p.limit)
	}
}

func (p *tickPass) timing() (next, handoff, end float64) {
	p.mu.Lock()
	defer p.mu.Unlock()
	return p.next, p.handoff, p.end
}

func (p *tickPass) stopsAt() *float64 {
	p.mu.Lock()
	defer p.mu.Unlock()
	return p.stops
}

// setStops remembers the next stop or grace end a judgement answered (nil for none). A pass a notification
// starts that learns of one may be the first to judge a stop whose notice was lost, late in its own grace-long
// stay: it then stays until a scheduled pass has surely judged that stop too — the scheduled pass after this
// instant, at most ScheduleMS away — so a deadline the dispatcher judged is always watched to its end
// (specs/run-machine finding 2). It never stays longer than ScheduleMS past its own grace-long stay, which covers
// every stop it first judges within that stay: work whose live conductor is left to stop it would otherwise keep
// it awake, judging again every ListedRejudgeMS, while the scheduled passes watch that work too. A pass that knows
// of none ends at once, as before.
func (p *tickPass) setStops(at *float64) {
	p.mu.Lock()
	defer p.mu.Unlock()
	p.stops = at
	if at != nil && !p.plan.projects {
		watched := math.Min(p.now()+ScheduleMS+HandoffMS, p.started+TerminationGraceMS+HandoffMS+ScheduleMS+HandoffMS)
		p.end = math.Max(p.end, math.Min(watched, p.limit))
	}
}

func (p *tickPass) current() *ticketshandler.ReadSession {
	p.mu.Lock()
	defer p.mu.Unlock()
	return p.session
}

func (p *tickPass) backgroundWork() *background {
	p.mu.Lock()
	defer p.mu.Unlock()
	return p.work
}

// horizon is by when the dispatcher judges again for certain: the next scheduled pass's first tick.
func (p *tickPass) horizon() float64 { return p.scheduledAfter(p.now()) + HandoffMS }

// judge judges work that has to stop up to until and remembers the next instant a judgement is due.
func (p *tickPass) judge(ctx context.Context, until float64) {
	at := p.now()
	answer, err := p.runs.JudgeStops(ctx, p.conductors, &until)
	// A judgement that fails is made again at the next instant; it is logged meanwhile.
	p.s.Ctx.LogUnrecorded("stop_judgement", err, platform.LogKeys{})
	// Only an instant after this judgement is a reason to judge again sooner.
	if err != nil || answer == nil || !(*answer > at) {
		p.setStops(nil)
		return
	}
	p.setStops(answer)
}

// guard admits a write only under a lease the pass holds: a tick's under the controller lease, the work beside
// the ticks' under the background lease once the tick let the controller lease go, what the tracker reads beside
// the ticks landed under the reads lease. Nothing is written unleased.
func (p *tickPass) guard(ctx context.Context) error {
	p.mu.Lock()
	var lease *store.Lease
	switch {
	case p.tickLease != nil:
		lease = p.tickLease
	case p.work != nil:
		held := p.work.held()
		lease = &held
	case p.readsLease != nil:
		lease = p.readsLease
	}
	p.mu.Unlock()
	if lease == nil {
		return domain.NewError(domain.NotReady)
	}
	return p.st.AssertLease(ctx, *lease, int64(p.now()))
}

// renewReads renews the reads lease; one lost meanwhile is let go, and the pass's ticks write what its reads land.
func (p *tickPass) renewReads(ctx context.Context) {
	p.mu.Lock()
	held := p.readsLease
	p.mu.Unlock()
	if held == nil {
		return
	}
	renewed, err := p.st.RenewLease(ctx, *held, int64(p.now()), LeaseMS)
	if err != nil {
		renewed = nil
	}
	p.mu.Lock()
	if p.readsLease == held {
		p.readsLease = renewed
	}
	p.mu.Unlock()
}

// takeReads takes the reads lease for a scheduled pass that holds none, or renews it; another process may hold it.
func (p *tickPass) takeReads(ctx context.Context) {
	if !p.plan.projects || p.current().Ended() {
		return
	}
	p.mu.Lock()
	held := p.readsLease != nil
	p.mu.Unlock()
	if held {
		p.renewReads(ctx)
		return
	}
	lease, err := p.st.AcquireLease(ctx, ReadsLease, p.owner, int64(p.now()), LeaseMS)
	if err != nil {
		lease = nil
	}
	p.mu.Lock()
	p.readsLease = lease
	p.mu.Unlock()
}

// openReads opens the tracker reads beside the ticks of this pass (see ticketshandler.ReadSession): a scheduled
// pass reads each connection whose interval passes before the next scheduled pass, ending LandingMS before it
// hands over, a pass a notification starts the tickets of the work it is about to start until that long before it
// ends.
func (p *tickPass) openReads() *ticketshandler.ReadSession {
	return p.s.TrackerReads.Open(ticketshandler.PassReads{
		Periodic: p.plan.projects,
		Until: func() int64 {
			_, handoff, end := p.timing()
			if p.plan.projects {
				return int64(handoff - ticketshandler.LandingMS)
			}
			return int64(end - ticketshandler.LandingMS)
		},
		Next: func() (int64, bool) {
			if !p.plan.projects {
				return 0, false
			}
			next, _, _ := p.timing()
			return int64(next), true
		},
		Interval: func(ctx context.Context, projectID string) (float64, error) {
			tick, err := NextTick(ctx, p.s, projectID)
			return tick.Interval, err
		},
		Leased: func(ctx context.Context) (bool, error) {
			p.mu.Lock()
			held := p.readsLease
			p.mu.Unlock()
			if held != nil && float64(held.ExpiresAt)-p.now() < LeaseMS/2 {
				p.renewReads(ctx)
			}
			p.mu.Lock()
			defer p.mu.Unlock()
			return p.readsLease != nil, nil
		},
	})
}

// releaseReads closes the reads of the pass as it hands over or ends: what they land later is let go, a write of
// what landed still under way ends first, and then the reads lease.
func (p *tickPass) releaseReads(ctx context.Context) {
	session := p.current()
	session.Close()
	session.Drain()
	p.mu.Lock()
	held := p.readsLease
	p.readsLease = nil
	p.mu.Unlock()
	if held != nil {
		_ = p.st.ReleaseLease(ctx, *held)
	}
}

// renewBackground renews the background lease this pass holds, at each tick and on a timer between them.
func (p *tickPass) renewBackground(ctx context.Context) {
	held := p.backgroundWork()
	if held == nil {
		return
	}
	renewed, err := p.st.RenewLease(ctx, held.held(), int64(p.now()), LeaseMS)
	if err == nil && renewed != nil && p.backgroundWork() == held {
		held.mu.Lock()
		held.lease = renewed
		held.mu.Unlock()
	}
}

// takeBackground answers the control jobs of the work beside the ticks, when this pass holds the background lease
// or takes it now; nil while another process's work runs beside its own ticks. A pass that takes it afresh first
// recovers the jobs an ended process left (see Jobs.Recover): none of its own runs yet.
func (p *tickPass) takeBackground(ctx context.Context) (*Jobs, error) {
	if held := p.backgroundWork(); held != nil {
		p.renewBackground(ctx)
		return held.jobs, nil
	}
	lease, err := p.st.AcquireLease(ctx, BackgroundLease, p.owner, int64(p.now()), LeaseMS)
	if err != nil || lease == nil {
		return nil, nil
	}
	held := &background{lease: lease, jobs: NewJobs(p.s), stop: make(chan struct{}), ended: make(chan struct{})}
	p.mu.Lock()
	p.work = held
	p.mu.Unlock()
	go func() {
		defer close(held.ended)
		ticker := time.NewTicker(p.plan.renew)
		defer ticker.Stop()
		for {
			select {
			case <-held.stop:
				return
			case <-ticker.C:
				p.renewBackground(context.WithoutCancel(ctx))
			}
		}
	}()
	if err := held.jobs.Recover(ctx); err != nil {
		return nil, err
	}
	return held.jobs, nil
}

// settled closes once the work beside the ticks has settled: its control jobs, and what the control loop started
// beside.
func (p *tickPass) settled(jobs *Jobs) <-chan struct{} {
	done := make(chan struct{})
	go func() {
		defer close(done)
		_ = jobs.Idle()
		p.s.Loop.Settled()
	}()
	return done
}

// quiet reports whether the work beside the ticks has settled by now, letting what settles at once settle first
// (see landing) and never waiting longer for it.
func (p *tickPass) quiet() bool {
	held := p.backgroundWork()
	if held == nil {
		return true
	}
	settled := func() bool { return held.jobs.Quiet() && p.s.Loop.Quiet() }
	if settled() {
		return true
	}
	p.land(func() <-chan struct{} { return p.settled(held.jobs) }, settled)
	return settled()
}

// announceDeferred announces the control jobs only a pass of their own runs that this pass found queued, once it
// holds no background lease, so that pass can take the lease and run them; an announcement that fails or is lost
// on its way is made again by the next scheduled pass, which finds them still queued.
func (p *tickPass) announceDeferred(ctx context.Context) {
	p.mu.Lock()
	if !p.deferring || p.plan.announce == nil || p.work != nil {
		p.mu.Unlock()
		return
	}
	p.deferring = false
	p.mu.Unlock()
	// The next scheduled pass announces them again.
	p.s.Ctx.LogUnrecorded("job_announcement", safely(func() error { return p.plan.announce(ctx) }), platform.LogKeys{})
}

// releaseBackground lets the background lease go once the work beside the ticks ended (see quiet); then it
// announces the control jobs this pass left queued (see announceDeferred).
func (p *tickPass) releaseBackground(ctx context.Context) {
	p.mu.Lock()
	held := p.work
	p.work = nil
	p.mu.Unlock()
	if held == nil {
		return
	}
	close(held.stop)
	<-held.ended
	_ = p.st.ReleaseLease(ctx, held.held())
	p.announceDeferred(ctx)
}

// claim claims queued work for new conductors (see ticketshandler.Claims): the work that would take the free
// places now is picked in order, ticket work keeping its place while a read of its ticket sent after the pick goes
// on beside the tick, and a later tick claims it once that read lands. Then the tracker reads due now start beside
// the tick, which waits for none of them: a re-read due now reads the tickets of the work picked as well, and each
// connection's other picked tickets are read together.
func (p *tickPass) claim(ctx context.Context) error {
	claims := p.current().Claims()
	next, err := p.runs.Dispatch(ctx, p.conductors, runshandler.DispatchOptions{Picks: claims.Pick})
	if err == nil {
		p.setStops(next)
	}
	if read := claims.Read(ctx); read != nil {
		return read
	}
	return err
}

// besideWork runs work beside a tick, whatever the tick is doing meanwhile, each time the wait next answers — in
// real time, asked again after every run — has passed. Runs never overlap, one that panics is told to panicked
// (when given) and simply made again at the next instant, and nothing runs once the returned stop was called;
// stop waits for a run in progress.
func besideWork(next func() time.Duration, work func(), panicked func(error)) (stop func()) {
	halt := make(chan struct{})
	ended := make(chan struct{})
	go func() {
		defer close(ended)
		for {
			timer := time.NewTimer(max(0, next()))
			select {
			case <-halt:
				timer.Stop()
				return
			case <-timer.C:
			}
			select {
			case <-halt:
				return
			default:
			}
			if err := safely(func() error {
				work()
				return nil
			}); err != nil && panicked != nil {
				panicked(err)
			}
		}
	}()
	var once sync.Once
	return func() {
		once.Do(func() { close(halt) })
		<-ended
	}
}

// judgeWait is how long, in real time, a wait beside a tick lets pass before it judges stops: the pass's busy
// judgement interval, or less when a stop it knows of comes sooner.
func (p *tickPass) judgeWait() time.Duration {
	wait := p.plan.every
	if stops := p.stopsAt(); stops != nil {
		sooner := time.Duration((*stops - p.now()) * float64(time.Millisecond))
		wait = min(wait, sooner)
	}
	return wait
}

// unrecorded logs a panic of the named work beside a tick (see platform.Context.LogUnrecorded).
func (p *tickPass) unrecorded(part string) func(error) {
	return func(err error) { p.s.Ctx.LogUnrecorded(part, err, platform.LogKeys{}) }
}

// tick runs one tick for the projects due (none for a judgement or the duties alone), holding the controller
// lease while its own steps run; false when another tick held the lease for longer than the pass waits for it.
// What it starts beside itself goes on without that lease, and no tick waits for it.
func (p *tickPass) tick(ctx context.Context, due map[string]bool, kind TickKind, first bool) (bool, error) {
	var lease *store.Lease
	for until := p.now() + p.plan.leaseWaitMS; ; {
		owner, err := platform.RandomUUID()
		if err != nil {
			return false, err
		}
		if lease, err = p.st.AcquireLease(ctx, ControllerLease, owner, int64(p.now()), LeaseMS); err != nil {
			return false, err
		}
		if lease != nil || p.now() >= until {
			break
		}
		p.sleep(ctx, math.Min(LeaseRetryMS, until-p.now()), nil)
	}
	if lease == nil {
		return false, nil
	}
	acquired := lease
	p.mu.Lock()
	p.tickLease = acquired
	p.mu.Unlock()
	detached := context.WithoutCancel(ctx)
	halt := make(chan struct{})
	renewed := make(chan struct{})
	go func() {
		defer close(renewed)
		ticker := time.NewTicker(p.plan.renew)
		defer ticker.Stop()
		for {
			select {
			case <-halt:
				return
			case <-ticker.C:
				p.mu.Lock()
				held := p.tickLease
				p.mu.Unlock()
				if held == nil {
					held = acquired
				}
				if next, err := p.st.RenewLease(detached, *held, int64(p.now()), LeaseMS); err == nil && next != nil {
					p.mu.Lock()
					if p.tickLease != nil {
						p.tickLease = next
					}
					p.mu.Unlock()
				}
			}
		}
	}()
	// Beside a long tick, work that has to stop is judged as an announced pass would if it could take the lease.
	var judging sync.Mutex
	judgingNow := false
	setJudging := func(value bool) {
		judging.Lock()
		judgingNow = value
		judging.Unlock()
	}
	var stopWatch func()
	if kind != Judge {
		stopWatch = besideWork(p.judgeWait, func() {
			judging.Lock()
			busy := judgingNow
			judging.Unlock()
			if !busy {
				p.judge(detached, p.horizon())
			}
		}, p.unrecorded("stop_judgement"))
	}
	defer func() {
		if stopWatch != nil {
			stopWatch()
		}
		close(halt)
		<-renewed
		p.mu.Lock()
		held := p.tickLease
		if held == nil {
			held = acquired
		}
		p.tickLease = nil
		p.mu.Unlock()
		_ = p.st.ReleaseLease(detached, *held)
	}()
	s := p.s
	err := s.Ctx.Reading(ctx, func(ctx context.Context) error {
		session := p.current()
		// Running work is reconciled first, from the canonical store alone: work that has to stop is judged before
		// anything else, and no tick waits for a tracker (Symphony SPEC 8.5). What the tracker reads beside the ticks
		// landed while the pass held no lease for it is written next, and the stops it asked for judged.
		setJudging(true)
		p.judge(ctx, p.horizon())
		if session.Apply(ctx) {
			p.judge(ctx, p.horizon())
		}
		setJudging(false)
		// The tracker reads due now start beside the tick, which waits for none of them; a dispatching tick starts
		// them once its claim picked its work (see claim).
		if kind != Judge {
			p.takeReads(ctx)
		}
		if kind == Cleanup {
			if err := session.Start(ctx); err != nil {
				return err
			}
		}
		// Executions no run or validation follows are ended once a scheduled pass, whatever its ticks.
		if first && p.plan.projects {
			if err := Sweep(ctx, s); err != nil {
				return err
			}
		}
		// The gauges are queued once a pass, whatever its ticks, and sent as it ends.
		if first {
			s.Ctx.LogUnrecorded("telemetry_snapshot", safely(func() error { return p.telemetry.Snapshot(ctx) }), platform.LogKeys{})
		}
		// A scheduled pass also runs the factory canary's duty, which leaves what fails to the next pass, and then
		// records the installation's alarm gauges, so they show what the duty did and their absence that the pass
		// stopped.
		if first && p.plan.projects {
			s.Ctx.LogUnrecorded("canary", safely(func() error { return s.Canary.Due(ctx) }), platform.LogKeys{})
			s.Ctx.LogUnrecorded("alarm_snapshot", safely(func() error { return p.telemetry.AlarmSnapshot(ctx) }), platform.LogKeys{})
		}
		if kind == Judge {
			return nil
		}
		if kind == Claim {
			// A read landed what a tick should see: requests' work is queued, and claimed on what was read.
			if err := s.Loop.Pass(ctx, controlhandler.Due{}, besideOptions); err != nil {
				return err
			}
			return p.claim(ctx)
		}
		// A dispatching tick admits jobs and starts its work beside itself under the background lease; one doing the
		// duties alone keeps the lease the work an earlier tick started holds.
		var jobs *Jobs
		if kind == Full {
			var err error
			if jobs, err = p.takeBackground(ctx); err != nil {
				return err
			}
		}
		if jobs == nil {
			p.renewBackground(ctx)
		}
		// No resident controller restarts here: a step or request that stopped mid-publication is recovered once the
		// invocation that admitted it has surely ended.
		if err := p.runs.RecoverPublications(ctx, float64(s.Ctx.Now()-ports.StoppedAdmissionMS)); err != nil {
			return err
		}
		// Work whose end could not be confirmed is read again; once its end shows, its place goes to waiting work in
		// this same tick.
		if err := p.runs.ConfirmEnds(ctx); err != nil {
			return err
		}
		if kind == Full {
			// Then it dispatches: the work of requests is queued, and claimed for new conductors on what was read.
			if err := s.Loop.Pass(ctx, controlhandler.Due(due), besideOptions); err != nil {
				return err
			}
			if err := p.claim(ctx); err != nil {
				return err
			}
		}
		// Last, the unclear receipts of every project and, for a dispatching tick, the due projects' pull requests;
		// then the jobs, which run beside the ticks with the definition reads and ticket write-back.
		if err := s.Loop.Remote(ctx, controlhandler.Due(due), controlhandler.RemoteOptions{Cleanup: kind == Cleanup,
			Heads: first && p.plan.projects}); err != nil {
			return err
		}
		if jobs != nil {
			if err := jobs.Tick(ctx, TickOptions{DetachableOnly: p.detachableOnly}); err != nil {
				return err
			}
			// A scheduled pass reads definitions and writes tickets back until its handoff, a notified one within its
			// budget: what they leave, the next pass reads or writes.
			_, handoff, _ := p.timing()
			until := p.budgetEnd
			if p.plan.projects {
				until = handoff
			}
			s.Loop.Beside(ctx, until)
		}
		// A scheduled pass announces the queued jobs only a pass of their own runs, which have not started: at its
		// first tick whatever that tick is — so every scheduled pass announces them again, and an announcement lost on
		// its way delays them by one pass at most — and at any dispatching tick that finds one. The pass of their own
		// takes each once, by its claim's conditional write.
		if p.detachableOnly && (first || jobs != nil) {
			if waits, err := OwnPassWaits(ctx, s); err == nil && waits {
				p.mu.Lock()
				p.deferring = true
				p.mu.Unlock()
			}
		}
		return nil
	})
	if err != nil {
		return false, err
	}
	return true, nil
}

// besideOptions leave out of a tick's pass of the control loop what the pass does beside its ticks: the ticket
// re-reads, the polls, the pull requests (see Loop.Remote) and the work beside the loop.
var besideOptions = controlhandler.PassOptions{SkipTickets: true, SkipPolls: true, SkipRemote: true, SkipBeside: true}

// settle waits, within what is left of the pass's budget, for the work beside its ticks, judging stops beside the
// wait (see await); then it detaches what can continue in a later pass and waits for the rest to end, which the
// invocation must not outlive, judging stops beside that wait too, and lets the background lease go.
func (p *tickPass) settle(ctx context.Context) {
	held := p.backgroundWork()
	if held == nil {
		return
	}
	detached := context.WithoutCancel(ctx)
	defer p.releaseBackground(detached)
	if _, err := p.await(detached, held, p.budgetEnd); err != nil {
		return
	}
	stopWatch := besideWork(p.judgeWait, func() {
		_, err := p.tick(detached, map[string]bool{}, Judge, false)
		p.s.Ctx.LogUnrecorded("judge_tick", err, platform.LogKeys{})
	}, p.unrecorded("judge_tick"))
	defer stopWatch()
	held.jobs.Detach()
}

// await waits until the work beside the ticks has settled, or until until, and answers whether it settled. Work
// that has to stop meanwhile is judged every BusyJudgeMS of the pass's clock and at each stop or grace end the
// pass knows of, as the next scheduled pass would only later.
func (p *tickPass) await(ctx context.Context, held *background, until float64) (bool, error) {
	settled := p.settled(held.jobs)
	for until > p.now() {
		wake := math.Min(until, p.now()+BusyJudgeMS)
		if stops := p.stopsAt(); stops != nil && *stops < wake {
			wake = math.Max(*stops, p.now())
		}
		p.sleep(ctx, wake-p.now(), settled)
		if err := ctx.Err(); err != nil {
			return false, err
		}
		if p.quiet() {
			return true, nil
		}
		if _, err := p.tick(ctx, map[string]bool{}, Judge, false); err != nil {
			return false, err
		}
	}
	return p.quiet(), nil
}

// Earliest is the earliest of the instants that are known; nil without one.
func Earliest(instants ...*float64) *float64 {
	var earliest *float64
	for _, at := range instants {
		if at != nil && (earliest == nil || *at < *earliest) {
			earliest = at
		}
	}
	return earliest
}

// landingWait bounds how long, in real time, a pass lets a tracker read under way that answers at once land
// before it decides how long it waits.
const landingWait = 50 * time.Millisecond

func sortedKeys(set map[string]bool) []string {
	keys := make([]string, 0, len(set))
	for key := range set {
		keys = append(keys, key)
	}
	slices.Sort(keys)
	return keys
}

// run runs the pass's ticks (see DispatchPass) and answers whether it dispatched or stood by.
func (p *tickPass) run(ctx context.Context) (answer Answer, err error) {
	detached := context.WithoutCancel(ctx)
	p.st.SetLeaseGuard(p.guard)
	halt := make(chan struct{})
	renewed := make(chan struct{})
	go func() {
		defer close(renewed)
		ticker := time.NewTicker(p.plan.renew)
		defer ticker.Stop()
		for {
			select {
			case <-halt:
				return
			case <-ticker.C:
				p.renewReads(detached)
			}
		}
	}()
	p.mu.Lock()
	p.session = p.openReads()
	p.mu.Unlock()
	defer func() {
		close(halt)
		<-renewed
		p.releaseReads(detached)
		p.releaseBackground(detached)
		p.st.SetLeaseGuard(nil)
	}()
	first := true
passing:
	for {
		session := p.current()
		at := p.now()
		next, handoff, end := p.timing()
		var counted map[string]bool
		stops := p.stopsAt()
		switch {
		case first:
			// The pass's one tick of projects: the projects whose tick comes due before the next scheduled pass. With
			// none due it still judges work that has to stop and does the duties every tick has; a pass a
			// notification starts dispatches as well.
			due := map[string]bool{}
			if p.plan.projects {
				if due, err = DueProjects(ctx, p.s, next); err != nil {
					return Answer{}, err
				}
			}
			kind := Cleanup
			if len(due) > 0 || !p.plan.projects {
				kind = Full
			}
			ok, err := p.tick(ctx, due, kind, true)
			if err != nil {
				return Answer{}, err
			}
			if !ok {
				return Answer{Status: Standby}, nil
			}
			// Only a tick that ran counts: one that could not take the lease stays due.
			counted = due
		case session.Due():
			// A read beside the ticks landed what a tick should see — a change to work, events taken in, the read of a
			// ticket whose work waits for it — or what waits for a lease to be written under.
			ok, err := p.tick(ctx, map[string]bool{}, Claim, false)
			if err != nil {
				return Answer{}, err
			}
			if !ok {
				break passing
			}
		case stops != nil && *stops <= at:
			// Each stop or grace end it knows of is judged when it comes.
			ok, err := p.tick(ctx, map[string]bool{}, Judge, false)
			if err != nil {
				return Answer{}, err
			}
			if !ok {
				break passing
			}
		default:
			if err := session.Start(ctx); err != nil {
				return Answer{}, err
			}
		}
		first = false
		// A read that answers at once lands before the pass decides how long it waits.
		if session.Busy() {
			p.land(session.Signal, func() bool { return !session.Busy() })
		}
		settledNow := p.quiet()
		// The projects' next ticks are scheduled once what the tick started beside itself that settled at once has
		// landed — a definition read among it, as Symphony reloads its workflow before it dispatches — so a polling
		// interval that read applied times the next tick; one a slower read applies times the tick after that.
		if len(counted) > 0 {
			if err := Ticked(ctx, p.s, sortedKeys(counted), p.instant); err != nil {
				return Answer{}, err
			}
		}
		if settledNow {
			p.releaseBackground(detached)
		}
		// A tick that took no background lease announces the jobs it found waiting for a pass of their own at once.
		p.announceDeferred(detached)
		// What the pass still waits for: a stop or grace end it knows of that comes before the next scheduled pass
		// would judge it — the deadline of work that has to stop, which no announcement may judge in time when every
		// notice of the stop was lost, so the pass stays for it alone — or what its tracker reads beside the ticks
		// need: one under way ending, one that landed. It waits for no tick: the next scheduled pass runs the next
		// one. An idle pass, which knows of neither, ends at once.
		var stopping *float64
		if stops := p.stopsAt(); stops != nil && *stops < end {
			stopping = stops
		}
		var reading *float64
		if wakeAt, ok, err := session.WakeAt(ctx); err != nil {
			return Answer{}, err
		} else if ok {
			at := float64(wakeAt)
			reading = &at
		}
		if wake := Earliest(stopping, reading); wake != nil {
			if *wake > p.now() {
				p.sleep(ctx, *wake-p.now(), session.Signal())
			}
			// An invocation that ends takes the pass with it; what it leaves, the next pass does.
			if err := ctx.Err(); err != nil {
				return Answer{}, err
			}
			continue
		}
		// No read of the pass is left: what they read is written, and the reads lease let go.
		p.releaseReads(detached)
		held := p.backgroundWork()
		if !p.plan.projects || held == nil || p.now() >= p.limit {
			break
		}
		// Until the handoff the work beside the ticks goes on, and the pass ends as soon as it settled: a polling
		// interval that work applies times only the ticks scheduled after it, never one already scheduled. Work
		// that has to stop meanwhile is judged every BusyJudgeMS and at each stop or grace end the pass knows of, as
		// the next scheduled pass would only later.
		if settled, err := p.await(ctx, held, handoff); err != nil {
			return Answer{}, err
		} else if settled {
			break
		}
		// The handoff: a validation following its review is detached, and the next tick continues it.
		held.jobs.HandOver()
		if p.quiet() {
			break
		}
		// A pass that announces the other jobs runs none: what still runs beside its ticks is a definition read or a
		// ticket write it started before its handoff, which starts nothing more (see Loop.Beside). The pass ends at
		// its handoff all the same, letting the background lease go, so neither the next scheduled pass's ticks nor a
		// grace end it knows of wait for that read or write; it ends on its own, its result landing only by a write
		// conditional on what it read, and the next pass reads or writes again whatever it left. A pass without
		// Announce waits for the other jobs, which the invocation must not outlive, as it settles.
		if p.detachableOnly && held.jobs.Quiet() {
			p.releaseBackground(detached)
		}
		break
	}
	p.settle(ctx)
	return Answer{Status: Dispatched}, nil
}

// Sweep ends the executions whose run or validation no longer follows them (see runtimeplatform.Sweeper). The
// rounds whose outputs it collects go to their agent traces as interrupted rounds. A runner that cannot sweep, or
// a sweep that fails, ends nothing.
func Sweep(ctx context.Context, s *services.Services) error {
	c := s.Ctx
	if c.Runner == nil {
		return nil
	}
	followed := map[string]bool{}
	raws, err := c.Store.List(ctx, "runs", nil)
	if err != nil {
		return err
	}
	for _, raw := range raws {
		var run cstore.RunsClass
		if err := cstore.Decode("runs", raw, &run); err != nil {
			return err
		}
		if workID, ok := run.WorkID.Get(); ok && workID != "" && (run.Status == cstore.RunStatusRunning || run.Status == cstore.RunStatusUnknown) {
			followed[workID] = true
		}
	}
	jobs, err := listJobs(ctx, c, nil)
	if err != nil {
		return err
	}
	for _, job := range jobs {
		progress, ok := job.value.Progress.Get()
		if job.value.State == cstore.ControlJobStateRunning && ok && progress.WorkID != nil && *progress.WorkID != "" {
			followed[*progress.WorkID] = true
		}
	}
	sweeper, ok := c.Runner.(runtimeplatform.Sweeper)
	if !ok {
		return nil
	}
	var collected []runshandler.CollectedRound
	// A sweep that fails ends nothing more; the next scheduled pass sweeps again.
	c.LogUnrecorded("sweep", safely(func() error {
		return sweeper.Sweep(ctx, followed, OrphanAgeMS, runshandler.Collecting(&collected))
	}), platform.LogKeys{})
	s.Runs.TraceCollected(ctx, &collected)
	return nil
}
