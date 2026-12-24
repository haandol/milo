package control

import (
	"context"
	"math"
	"time"

	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/api/platform/ports"
)

// Status is how a pass ended: it dispatched, or stood by while another pass held the controller lease for longer
// than it waits for it.
type Status string

// The statuses of a pass.
const (
	Dispatched Status = "dispatched"
	Standby    Status = "standby"
)

// Answer is what a pass answers its invocation.
type Answer struct {
	Status Status `json:"status"`
}

// PassOptions tune a pass; each nil or zero field takes its default.
type PassOptions struct {
	// Now is the pass's clock in milliseconds since the epoch; the services' clock when nil.
	Now func() int64
	// BudgetMS is how long, in all, the pass lets the work beside its ticks go on once it has no tick left to run;
	// DispatchPassMS when nil.
	BudgetMS *int64
	// Sleep waits for what the pass stays for — a stop it knows of, a tracker read under way, the work beside its
	// ticks — or until a tracker read beside the ticks landed; a real-time wait when nil.
	Sleep Sleep
	// TelemetryWait is how long the pass waits for its telemetry to be sent once its work is done; TelemetryWait
	// when nil.
	TelemetryWait *time.Duration
	// JudgeEvery is how often, in real time, a long tick judges stops beside itself; BusyJudgeMS when nil.
	JudgeEvery *time.Duration
	// ScheduledAt is the instant the schedule started this pass for (see ScheduledFor): the schedule starts a pass
	// every ScheduleMS from it, and the pass runs the ticks of the last of those instants by its start. The pass's
	// start when nil.
	ScheduledAt *int64
	// HandoffBy is when the pass hands over at the latest, if sooner than HandoffMS before the next scheduled pass:
	// for a caller that starts the next pass itself. None when nil.
	HandoffBy *int64
	// Notified is a pass a notification starts: one tick without project ticks.
	Notified bool
	// LeaseWaitMS is how long a tick waits for the lease another tick holds; LeaseWaitMS when nil.
	LeaseWaitMS *int64
	// Announce announces a change, which starts a pass of its own through the conductor step (see Advance): a
	// scheduled pass given it admits only control jobs that can continue in a later pass, and announces once it
	// lets the background lease go while other jobs wait, so they run where they cannot hold its ticks back.
	// Without it a pass admits every job.
	Announce func(ctx context.Context) error
	// renew is how often, in real time, the pass renews the leases it holds; RenewMS when zero.
	renew time.Duration
}

// MS is a pointer to a number of milliseconds, for PassOptions.
func MS(value int64) *int64 { return &value }

// Wait is a pointer to a duration, for PassOptions.
func Wait(value time.Duration) *time.Duration { return &value }

// realSleep waits ms milliseconds of real time, or until wake closes or ctx ends.
func realSleep(ctx context.Context, ms float64, wake <-chan struct{}) {
	timer := time.NewTimer(time.Duration(math.Max(0, ms) * float64(time.Millisecond)))
	defer timer.Stop()
	select {
	case <-timer.C:
	case <-wake:
	case <-ctx.Done():
	}
}

// DispatchPass is a dispatcher pass: a run of ticks, as Symphony's poll loop ticks at its polling interval (SPEC
// 8.1). EventBridge Scheduler starts a pass every minute (see ScheduledFor); a change announcement or the end of a
// conductor execution starts one of a single tick without project ticks (Notified) from the conductor step, which
// the dispatcher's one pass at a time never holds back.
//
// A tick holds the installation's controller lease only while its own steps run, and works on one read of the
// canonical work list (see platform.Context.Reading). A scheduled pass runs one tick of projects: those whose tick
// comes due before the next scheduled pass, which would run it late — a project's tick comes due once its polling
// interval (60 s–10 min, 60 s by default, never shorter than the schedule's minute) passed since the scheduled
// instant of its last one, by the interval in effect as that tick ended; a MILO.md change applied later moves no
// tick already scheduled (see Ticked). So a project's ticks are never more than its interval apart, and an interval
// that is no whole number of minutes ticks at the scheduled minute before each tick comes due. A tick does the
// store's work for all projects and the pull requests of the projects due. It reconciles running work first (SPEC 8.5), from the canonical store alone:
// work that has to stop is judged (see runshandler.Runs.JudgeStops) — a cancellation, an allowance's end, a ticket
// moved out of the work states — the running conductors listed for it, before any tracker is read. A stall is
// judged by the conductor step that follows the work; the tick gives work whose conductor was lost a new one, whose
// first step judges it.
//
// No tick waits for a tracker (see ticketshandler.ReadSession): a scheduled pass reads each connection's tickets
// with work again and polls it beside its ticks, each once its project's interval would pass before the next
// scheduled pass, at most one read of each kind per connection, each within its own time and ending before the
// handoff; what a read returns is written as it lands,
// under the reads lease (see ReadsLease), and a read still under way at the handoff is let go and begun again by
// the next pass. A read that landed something a tick should see — a change to work, events a poll took in, the
// read of a ticket whose work waits for it — runs a tick of its own that claims (Claim). A claim picks the queued
// work that would take the free places now, in order, and claims ticket work only on a read of its ticket sent
// after the pick, which goes on beside the tick while that work keeps its place from work later in the order (see
// ticketshandler.Claims), as Symphony reconciles, reads its candidates and dispatches them in order (SPEC 8.1,
// 16.2); a failed read claims nothing and keeps no place (SPEC 11.4).
//
// After its first judgement come the duties every tick has, for every project, active or not: publications whose
// invocation stopped are recovered, work whose end could not be confirmed is read again, and unclear write receipts
// are read back and a provider merge queue Milo started for a project that is not active any more is withdrawn
// (see controlhandler.Loop.Remote). Then it dispatches: requests' work is queued, and queued work is claimed for
// new conductors within the concurrency limits and lost conductors are replaced. Last come the due projects' pull
// requests (CI reads, merges, landing) and the jobs. The first tick of a pass runs whether or not a project is due:
// with none due it judges and does those duties only, starting nothing new. It also queues the factory gauges, and
// in a scheduled pass reads each open pull request of a CodeCommit project in apply mode for a new head, so its
// two-approval hold comes within a minute whatever the polling interval.
//
// The work a tick starts beside itself — the control jobs it admits, factory-definition reads, ticket write-back —
// goes on without the controller lease under the background lease (see BackgroundLease), its results landing
// through conditional writes, and no tick waits for it: a tick whose process cannot take that lease starts none. A
// scheduled pass given Announce starts only the control jobs that can continue in a later pass (a validation); any
// other job runs to its end, so it announces such a job instead once it holds no background lease, and the job
// runs in a pass of its own in the conductor step, where it holds back no tick. Every scheduled pass announces a
// queued job of that kind again at its first tick, whatever that tick does, so a lost announcement delays the job
// by one pass at most.
//
// A scheduled pass runs no later tick of projects: no polling interval is shorter than the schedule's minute, so
// the next scheduled pass runs each project's next tick, and the pass never stays awake waiting for one. After its
// tick it holds no lease but the reads lease and stays only for what it knows is due before the next scheduled
// pass: the reads beside its ticks under way, and the claims they land, and a stop or grace end it knows of, which
// it judges when it comes. A pass that knows of neither — an idle pass, or one whose running work has no stop
// coming — ends at once. A pass a notification starts judges such stops for as long as a grace lasts, and for a stop
// or grace end it knows of until the scheduled pass after it has surely judged it too, and waits for the reads of
// the tickets of the work it is about to start. The conductor step that follows the work stops it
// itself, at its first look at the run after the stop; the pass's judgement is for the work no live conductor may
// follow, whose deadline the pass that first judged its stop stays for. So, when every notice of a stop is lost,
// the next tick judges it and the run stops, or shows that its end could not be confirmed, within 30 seconds of
// that judgement, never marked before its grace is over. With no tick or read of its own left, a scheduled pass
// lets the work beside its ticks go on until its handoff, HandoffMS before the next scheduled pass, ending as soon
// as that work settled. Its definition
// reads and ticket write-back start no project's read or ticket's write after the handoff (a notified pass's, after
// its budget), leaving the rest to the next pass. At the handoff it detaches what can continue in a later pass — a
// validation following its review, which the next tick continues — and a pass given Announce, which runs no other
// job, then ends whatever read or write it started still runs, so the next scheduled pass's ticks and the grace
// ends it knows of never wait for one; that read or write ends on its own, its result landing only by a write
// conditional on what it read, so it never replaces what another process's pass recorded meanwhile. A pass
// without Announce, a pass a notification starts, and one at its limit wait for what still runs beside their ticks
// within what is left of their budget, judging stops beside the wait, then detach it or wait for its end, which
// the invocation must not outlive.
//
// The pass's telemetry is sent before it returns, with the leases released and for TelemetryWait at most.
func DispatchPass(ctx context.Context, app Application, conductors ports.ConductorPort, options PassOptions) (Answer, error) {
	s := app.Services
	now := options.Now
	if now == nil {
		now = s.Ctx.Now
	}
	sleep := options.Sleep
	if sleep == nil {
		sleep = realSleep
	}
	wait := TelemetryWait
	if options.TelemetryWait != nil {
		wait = *options.TelemetryWait
	}
	// The pass's telemetry is sent before it returns, with the lease released and for a short time only.
	defer app.passTelemetry().Send(wait)
	clock := func() float64 { return float64(now()) }
	plan := passPlan{
		budgetMS:    DispatchPassMS,
		every:       BusyJudgeMS * time.Millisecond,
		phase:       clock(),
		handoffBy:   math.Inf(1),
		projects:    !options.Notified,
		leaseWaitMS: LeaseWaitMS,
		announce:    options.Announce,
		renew:       options.renew,
	}
	if options.BudgetMS != nil {
		plan.budgetMS = float64(*options.BudgetMS)
	}
	if options.JudgeEvery != nil {
		plan.every = *options.JudgeEvery
	}
	if options.ScheduledAt != nil {
		plan.phase = float64(*options.ScheduledAt)
	}
	if options.HandoffBy != nil {
		plan.handoffBy = float64(*options.HandoffBy)
	}
	if options.LeaseWaitMS != nil {
		plan.leaseWaitMS = float64(*options.LeaseWaitMS)
	}
	if plan.renew <= 0 {
		plan.renew = RenewMS * time.Millisecond
	}
	owner, err := platform.RandomUUID()
	if err != nil {
		return Answer{}, err
	}
	p := &tickPass{app: app, s: s, runs: app.passRuns(), telemetry: app.passTelemetry(), st: app.Store, conductors: conductors, now: clock, sleep: sleep, land: app.passLanding(), plan: plan, owner: owner}
	p.started = clock()
	// A scheduled pass that can hand them to a pass of their own runs only the control jobs that can continue in a
	// later pass: any other job runs to its end, which a pass that must keep its ticks and hand over in time never
	// waits for.
	p.detachableOnly = plan.projects && plan.announce != nil
	p.budgetEnd = p.started + plan.budgetMS
	p.limit = plan.handoffBy
	p.minute(p.scheduledAfter(p.started))
	return p.run(ctx)
}
