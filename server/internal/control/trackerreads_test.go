package control

import (
	"context"
	"encoding/json"
	"fmt"
	"math"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	runshandler "github.com/haandol/milo/server/internal/api/features/runs/handler"
	ticketshandler "github.com/haandol/milo/server/internal/api/features/tickets/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/api/platform/ports"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	"github.com/haandol/milo/server/internal/connectors/events"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/budget"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// The cases of tests/tracker-reads-beside-ticks.test.ts: scheduled and announced dispatcher passes whose tracker
// reads take their time on a test clock beside the ticks — answering in a few seconds, never, or at once — run as
// the deployment's do, a minute apart. Each case starts from the records its TypeScript case's first pass started
// from and enacts the rest against the Go services; the records a fixture step of the TypeScript case made between
// its control-plane calls (a ticket request's analysis it ran to its end, say) are carried over from the recording.
//
// This file also holds the harness the cases of tests/claim-order-beside-reads.test.ts share (claimorder_test.go):
// the test clock whose waits end as it passes them (trTimeline, the TypeScript VirtualClock), the tracker whose
// answers take their time on it (trTracker, TimedTracker) and the lease store whose controller lease takes
// LATENCY_MS of it (trLeases, TimedLeases).

const (
	trMinute = 60_000
	// trFloorMS is the shortest polling interval. The TypeScript cases
	// poll some projects every 10 to 55 seconds; an interval stored under the earlier bounds is read as this floor,
	// and a scheduled pass runs no tick after its first, so such a project ticks once a pass (see trPolled).
	trFloorMS = 60_000
	// trLatencyMS is how long a lease round trip takes on the test clock.
	trLatencyMS = 200
	// trProviderTimeoutMS is how long a provider request may take before it ends on its own.
	trProviderTimeoutMS = 15_000
	// trAtOnce and trNever are what a tracker does with each request besides answering after a latency.
	trAtOnce int64 = 0
	trNever  int64 = -1
)

// trWait is one wait on the test clock: a tracker's answer, or a person's act at an instant.
type trWait struct {
	at    int64
	ended chan struct{}
	// reacted closes once what the wait ended reacted: the tracker call returned, the act ran.
	reacted chan struct{}
	act     func()
	tracker bool
}

// trTimeline is the test clock whose waits end as it passes them (tests/support/virtual-clock.ts VirtualClock):
// moving it with add or set ends every wait it passes, and advance moves it through them one at a time, letting
// what each ended settle before it moves on, and stops once wake closes — as a pass's sleep ends when a read lands.
// The world's services read the same clock.
type trTimeline struct {
	t     testing.TB
	clock *testClock
	// beside reports whether the control loop's work beside the ticks has ended (nil: the case has none). It waits
	// for the store alone, so the clock stands still for it.
	beside func() bool

	mu    sync.Mutex
	waits []*trWait
	ended []*trWait
}

func newTrTimeline(t testing.TB, clock *testClock) *trTimeline {
	return &trTimeline{t: t, clock: clock}
}

func (l *trTimeline) now() int64 { return l.clock.Now() }

func (l *trTimeline) register(wait *trWait) {
	l.mu.Lock()
	l.waits = append(l.waits, wait)
	slices.SortStableFunc(l.waits, func(a, b *trWait) int { return int(a.at - b.at) })
	l.mu.Unlock()
	l.endPassed()
}

// endPassed ends every wait the clock passed.
func (l *trTimeline) endPassed() {
	l.mu.Lock()
	now := l.clock.Now()
	var ending, kept []*trWait
	for _, wait := range l.waits {
		if wait.at <= now {
			ending = append(ending, wait)
		} else {
			kept = append(kept, wait)
		}
	}
	l.waits = kept
	l.ended = append(l.ended, ending...)
	l.mu.Unlock()
	for _, wait := range ending {
		close(wait.ended)
		if wait.act != nil {
			go func() {
				defer close(wait.reacted)
				wait.act()
			}()
		}
	}
}

// at runs act once the clock reached instant.
func (l *trTimeline) at(instant int64, act func()) {
	l.register(&trWait{at: instant, ended: make(chan struct{}), reacted: make(chan struct{}), act: act})
}

// add moves the clock ms on, ending the waits it passes.
func (l *trTimeline) add(ms int64) {
	l.clock.Add(ms)
	l.endPassed()
}

// trackerWait is a tracker answer's wait for instant.
func (l *trTimeline) trackerWait(instant int64) *trWait {
	wait := &trWait{at: instant, ended: make(chan struct{}), reacted: make(chan struct{}), tracker: true}
	l.register(wait)
	return wait
}

// returned notes that a tracker call returned, after its wait when it had one.
func (l *trTimeline) returned(wait *trWait) {
	if wait != nil {
		close(wait.reacted)
	}
}

func trClosed(wake <-chan struct{}) bool {
	if wake == nil {
		return false
	}
	select {
	case <-wake:
		return true
	default:
		return false
	}
}

// settle lets what the ended waits started react, as the TypeScript clock lets promise chains settle before it
// moves on: each act runs to its end, and every tracker read beside the ticks — each goroutine of a read session's
// flight — has landed or waits for the clock in the tracker again, and the control loop's work beside them ended.
func (l *trTimeline) settle() {
	l.mu.Lock()
	ended := l.ended
	l.ended = nil
	l.mu.Unlock()
	for _, wait := range ended {
		select {
		case <-wait.reacted:
		case <-time.After(30 * time.Second):
			l.t.Errorf("what the clock's wait at %d started did not react", wait.at)
		}
	}
	deadline := time.Now().Add(10 * time.Second)
	for !trReadsQuiet() || (l.beside != nil && !l.beside()) {
		if time.Now().After(deadline) {
			l.t.Errorf("the work beside the ticks did not settle at %d", l.now())
			return
		}
		time.Sleep(time.Millisecond)
	}
}

// trReadsQuiet reports whether every flight of the test's tracker read session (ticketshandler ReadSession.begin) waits
// for the test clock in the tracker, or for a tick to write what it read: none prepares its read, lands what it
// read or ends.
func trReadsQuiet() bool {
	for _, goroutine := range testStacks() {
		if !strings.Contains(goroutine, "handler.(*ReadSession).begin.func") {
			continue
		}
		header, _, _ := strings.Cut(goroutine, "\n")
		// Waiting for the clock in the tracker, or for the pass's next tick to write what it landed (a pass that
		// holds no reads lease), which the pass's wake tells it of.
		if strings.Contains(goroutine, "control.(*trTracker).taking") ||
			(strings.Contains(goroutine, "handler.(*ReadSession).land(") && strings.Contains(header, "[chan receive")) {
			continue
		}
		return false
	}
	return true
}

// advance moves the clock to until, ending each wait on the way at its instant and letting what it ended settle
// before moving on; it stops at that instant once wake closes.
func (l *trTimeline) advance(until int64, wake <-chan struct{}) {
	for {
		l.settle()
		if trClosed(wake) {
			return
		}
		l.mu.Lock()
		var next *trWait
		if len(l.waits) > 0 {
			next = l.waits[0]
		}
		l.mu.Unlock()
		if next == nil || next.at > until {
			break
		}
		l.clock.MoveTo(next.at)
		l.endPassed()
	}
	l.clock.MoveTo(until)
}

// sleep is a pass's Sleep on the clock.
func (l *trTimeline) sleep(_ context.Context, ms float64, wake <-chan struct{}) {
	l.advance(l.now()+int64(math.Ceil(ms)), wake)
}

// trRead is one read of tickets by id through a scope: when it was sent and ended, and whether it answered.
type trRead struct {
	Scope       string
	IDs         []string
	Sent, Ended int64
	OK          bool
}

// trTracker is a tracker on the test clock whose tickets the test moves (tests/support/virtual-clock.ts
// TimedTracker): the trackers of the scopes in hung never answer, so each of their requests, polls and re-reads
// alike, ends at its timeout; those in slow answer each request after that many milliseconds unless its timeout
// ends it first, a poll answering the issues filed there. Every other scope's request answers at once. Requests
// under way together each take their own time from their own start. Every read of tickets by id is kept.
type trTracker struct {
	*fakeTracker
	line *trTimeline

	mu      sync.Mutex
	tickets map[string]*events.Ticket
	hung    map[string]bool
	slow    map[string]int64
	filed   map[string][]events.IncomingEvent
	reads   []trRead
	// onFetch runs as each read of tickets by id begins.
	onFetch func()
}

var _ platform.EventPort = (*trTracker)(nil)

func newTrTracker(t *testing.T) *trTracker {
	return &trTracker{fakeTracker: newFakeTracker(t, nil), tickets: map[string]*events.Ticket{}, hung: map[string]bool{},
		slow: map[string]int64{}, filed: map[string][]events.IncomingEvent{}}
}

// trTicket is a ticket of the tests: labelled milo, created at 500.
func trTicket(state, identifier string, priority *float64) *events.Ticket {
	createdAt := 500.0
	return &events.Ticket{Identifier: &identifier, State: &state, Labels: []string{"milo"}, Priority: priority,
		CreatedAt: &createdAt}
}

func trPriority(value float64) *float64 { return &value }

func (f *trTracker) setTicket(objectID string, ticket *events.Ticket) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.tickets[objectID] = ticket
}

// answers sets what the scope's tracker does with each request: answers at once, never, or after that many ms.
func (f *trTracker) answers(scope string, answers int64) {
	f.mu.Lock()
	defer f.mu.Unlock()
	delete(f.hung, scope)
	delete(f.slow, scope)
	switch {
	case answers == trNever:
		f.hung[scope] = true
	case answers != trAtOnce:
		f.slow[scope] = answers
	}
}

func (f *trTracker) answering(scope string) (hung bool, latency int64, slow bool) {
	f.mu.Lock()
	defer f.mu.Unlock()
	latency, slow = f.slow[scope]
	return f.hung[scope], latency, slow
}

// taking takes ms of the clock from now (forever when negative), or until timeoutMS ends it; it answers whether it
// ran to its end, and the wait it took, if any.
func (f *trTracker) taking(ms int64, timeoutMS *float64) (bool, *trWait) {
	want := math.Inf(1)
	if ms >= 0 {
		want = float64(ms)
	}
	ends := math.Min(want, trProviderTimeoutMS)
	if timeoutMS != nil {
		ends = math.Min(ends, *timeoutMS)
	}
	if ends <= 0 {
		return ends >= want, nil
	}
	wait := f.line.trackerWait(f.line.now() + int64(math.Ceil(ends)))
	select {
	case <-wait.ended:
	case <-time.After(60 * time.Second):
		f.line.t.Errorf("a tracker answer due at %d waited outside a sleep of the clock", wait.at)
	}
	return ends >= want, wait
}

func (f *trTracker) Poll(_ context.Context, connection cstore.EventConnection, _ events.Credential, options events.PollOptions) (result *events.PollResult, err error) {
	var wait *trWait
	defer func() { f.line.returned(wait) }()
	hung, latency, slow := f.answering(connection.Scope)
	if hung {
		_, wait = f.taking(-1, options.TimeoutMS)
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	if slow {
		var whole bool
		if whole, wait = f.taking(latency, options.TimeoutMS); !whole {
			return nil, domain.NewError(domain.ProviderUnavailable)
		}
		f.mu.Lock()
		filed := slices.Clone(f.filed[connection.Scope])
		f.mu.Unlock()
		cursor := connection.Cursor
		if len(filed) > 0 {
			revision := filed[len(filed)-1].Revision
			cursor = &revision
		}
		return &events.PollResult{Events: filed, Cursor: cursor}, nil
	}
	return &events.PollResult{}, nil
}

func (f *trTracker) FetchIssues(_ context.Context, connection cstore.EventConnection, _ events.Credential, objectIDs []string,
	_ map[string]string, timeoutMS *float64) (answer []events.IncomingEvent, err error) {
	f.mu.Lock()
	hook := f.onFetch
	f.mu.Unlock()
	if hook != nil {
		hook()
	}
	f.mu.Lock()
	index := len(f.reads)
	f.reads = append(f.reads, trRead{Scope: connection.Scope, IDs: slices.Clone(objectIDs), Sent: f.line.now()})
	f.mu.Unlock()
	var wait *trWait
	defer func() {
		f.mu.Lock()
		f.reads[index].Ended = f.line.now()
		f.reads[index].OK = err == nil
		f.mu.Unlock()
		f.line.returned(wait)
	}()
	hung, latency, slow := f.answering(connection.Scope)
	if hung {
		_, wait = f.taking(-1, timeoutMS)
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	if slow {
		var whole bool
		if whole, wait = f.taking(latency, timeoutMS); !whole {
			return nil, domain.NewError(domain.ProviderUnavailable)
		}
	}
	f.mu.Lock()
	defer f.mu.Unlock()
	for _, objectID := range objectIDs {
		ticket := f.tickets[objectID]
		if ticket == nil {
			continue
		}
		copied := *ticket
		copied.Labels = slices.Clone(ticket.Labels)
		var event events.IncomingEvent
		event.ObjectID = objectID
		event.Revision = "r"
		event.OccurredAt = 1
		event.Kind = "updated"
		event.Title = "Fix guide"
		event.Body = "Fix the spelling."
		url := "https://github.com/" + connection.Scope + "/issues/" + objectID
		event.URL = &url
		event.Ticket = &copied
		answer = append(answer, event)
	}
	return answer, nil
}

// readsSoFar are the reads of tickets by id so far.
func (f *trTracker) readsSoFar() []trRead {
	f.mu.Lock()
	defer f.mu.Unlock()
	out := make([]trRead, len(f.reads))
	for i, read := range f.reads {
		out[i] = read
		out[i].IDs = slices.Clone(read.IDs)
	}
	return out
}

func (r trRead) reads(objectID string) bool { return slices.Contains(r.IDs, objectID) }

// trLeases is the installation lease as the canonical store keeps it, acquiring the controller lease taking
// latency of the test clock (TimedLeases); like TimedLeases it keeps no guard.
type trLeases struct {
	*fakeLeases
	line    *trTimeline
	latency int64
}

func (l *trLeases) AcquireLease(ctx context.Context, name, owner string, now, durationMs int64) (*store.Lease, error) {
	if name == ControllerLease {
		l.line.add(l.latency)
	}
	return l.fakeLeases.AcquireLease(ctx, name, owner, now, durationMs)
}

func (l *trLeases) SetLeaseGuard(store.Guard) {}

func (l *trLeases) refused() int {
	_, refused := l.counts()
	return refused
}

// trConductors are the fixture conductors, with a hook as each start begins.
type trConductors struct {
	*fakeConductors
	onStart func(runID string)
}

func (c *trConductors) Start(ctx context.Context, runID, conductor string) error {
	if c.onStart != nil {
		c.onStart(runID)
	}
	return c.fakeConductors.Start(ctx, runID, conductor)
}

func (c *trConductors) startedRuns() []string {
	var runs []string
	for _, start := range c.started() {
		runs = append(runs, start.RunID)
	}
	return runs
}

// trRuns is the runs service a pass asks, with hooks as its judgement and its confirmation of ends begin.
type trRuns struct {
	*runshandler.Runs
	onJudge   func()
	onConfirm func()
}

func (r *trRuns) JudgeStops(ctx context.Context, conductors ports.ConductorPort, horizon *float64) (*float64, error) {
	if r.onJudge != nil {
		r.onJudge()
	}
	return r.Runs.JudgeStops(ctx, conductors, horizon)
}

func (r *trRuns) ConfirmEnds(ctx context.Context) error {
	if r.onConfirm != nil {
		r.onConfirm()
	}
	return r.Runs.ConfirmEnds(ctx)
}

// trBase is the world a case of these files runs in: the composed Go services over the records the recorded
// call began with, on the timeline from the call's instant, with the timed tracker and lease store, the fixture
// conductors, and the source provider and runner answering as they answered the TypeScript case.
type trBase struct {
	*world
	rec        *recordedTestCase
	line       *trTimeline
	events     *trTracker
	timed      *trLeases
	conductors *trConductors
	// runsHooks is the runs service the case's passes ask when set.
	runsHooks *trRuns
	actor     *cstore.User
}

func newTrBase(t *testing.T, name string, concurrency int, first func(rec *recordedTestCase) *recordedCall) *trBase {
	t.Helper()
	rec := recordedTest(t, name)
	call := first(rec)
	tracker := newTrTracker(t)
	w := newWorld(t, worldOptions{Now: call.Now, Concurrency: concurrency,
		Configure: func(d *platform.Dependencies) { d.Events = tracker }})
	line := newTrTimeline(t, w.clock)
	line.beside = func() bool { return w.services.Loop.Quiet() }
	tracker.line = line
	tracker.clock = w.clock
	seedState(t, w.store, recordedFixture(t), call)
	b := &trBase{world: w, rec: rec, line: line, events: tracker, timed: &trLeases{fakeLeases: w.leases, line: line, latency: trLatencyMS},
		conductors: &trConductors{fakeConductors: w.conductors}}
	b.actor = w.user("admin")
	trAnswerSource(t, w, rec)
	trAnswerRunner(t, w, rec)
	return b
}

// trAnswerSource answers the source provider's probes, snapshots and pull reads by repository and pull as it
// answered the TypeScript case.
func trAnswerSource(t *testing.T, w *world, rec *recordedTestCase) {
	t.Helper()
	answers := map[string]json.RawMessage{}
	for _, call := range rec.Calls {
		for _, port := range call.Ports {
			if port.Port != "source" || port.Failure != nil || port.Pending {
				continue
			}
			var args []json.RawMessage
			if json.Unmarshal(port.Args, &args) != nil || len(args) == 0 {
				continue
			}
			var target struct{ Repository string }
			_ = json.Unmarshal(args[0], &target)
			key := port.Operation + "\x00" + target.Repository
			if port.Operation == "pull" {
				var remoteID string
				_ = json.Unmarshal(args[len(args)-1], &remoteID)
				key += "\x00" + remoteID
			}
			answers[key] = port.Answer
		}
	}
	repository := func(arg any) string {
		switch target := arg.(type) {
		case sourceport.Target:
			return target.Repository
		case cstore.SourceConnection:
			return target.Repository
		}
		return ""
	}
	recorded := func(key string) (json.RawMessage, error) {
		if answer := answers[key]; answer != nil {
			return answer, nil
		}
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	w.source.on("probe", func(args ...any) (any, error) {
		raw, err := recorded("probe\x00" + repository(args[0]))
		if err != nil {
			return nil, err
		}
		var probe sourceport.ProbeResult
		if err := json.Unmarshal(raw, &probe); err != nil {
			return nil, err
		}
		return &probe, nil
	})
	w.source.on("snapshot", func(args ...any) (any, error) {
		raw, err := recorded("snapshot\x00" + repository(args[0]))
		if err != nil {
			return nil, err
		}
		var snapshot rt.RuntimeSnapshot
		if err := json.Unmarshal(raw, &snapshot); err != nil {
			return nil, err
		}
		return &snapshot, nil
	})
	w.source.on("pull", func(args ...any) (any, error) {
		remoteID, _ := args[1].(string)
		raw, err := recorded("pull\x00" + repository(args[0]) + "\x00" + remoteID)
		if err != nil {
			return nil, err
		}
		var pull cstore.RemotePull
		if err := json.Unmarshal(raw, &pull); err != nil {
			return nil, err
		}
		return &pull, nil
	})
}

// trAnswerRunner answers each step's work as the runner answered the TypeScript case's step of the same run and
// phase.
func trAnswerRunner(t *testing.T, w *world, rec *recordedTestCase) {
	t.Helper()
	answers := map[string]json.RawMessage{}
	for _, call := range rec.Calls {
		for _, port := range call.Ports {
			if port.Port != "runner" || port.Operation != "perform" || port.Failure != nil || port.Pending ||
				len(port.Answer) == 0 || string(port.Answer) == "null" {
				continue
			}
			var args []json.RawMessage
			if json.Unmarshal(port.Args, &args) != nil || len(args) == 0 {
				continue
			}
			var work struct {
				Run   struct{ ID string }
				Phase string
			}
			if json.Unmarshal(args[0], &work) != nil {
				continue
			}
			answers[work.Run.ID+"\x00"+work.Phase] = port.Answer
		}
	}
	w.runner.mu.Lock()
	defer w.runner.mu.Unlock()
	w.runner.respond = func(_ context.Context, input any, workID string) (*runtimeplatform.WorkResult, error) {
		object, _ := input.(*jsjson.Object)
		run, _ := object.Object("run")
		id, _ := run.String("id")
		raw := answers[id+"\x00"+phaseOf(input)]
		if raw == nil {
			return nil, &runtimeplatform.InfrastructureFailure{Code: domain.ToolUnavailable}
		}
		value, err := jsjson.ParseBytes(raw)
		if err != nil {
			return nil, err
		}
		answer := value.(*jsjson.Object)
		answer.Delete("workId")
		var result rt.RuntimeWorkResult
		if err := rt.Decode("runtimeWorkResult", jsjson.MustStringify(answer), &result); err != nil {
			return nil, err
		}
		return &runtimeplatform.WorkResult{RuntimeWorkResult: result, WorkID: workID}, nil
	}
}

// carry writes into the store the records the recorded state to holds that the state from does not: what a
// fixture step of the TypeScript case made between two control-plane calls. A record of a kind changed answers
// true for that both hold and the step changed is written over the store's own, and a membership the step removed
// is removed when changed answers true for memberships; nil changes none.
func (b *trBase) carry(from, to int, changed func(kind string) bool, call *recordedCall) {
	t := b.t
	t.Helper()
	fx := recordedFixture(t)
	before := stateRecords(t, fx, from)
	after := stateRecords(t, fx, to)
	err := b.store.Atomic(context.Background(), func(ctx context.Context) error {
		for kind, records := range after {
			for id, text := range records {
				was, existed := before[kind][id]
				if existed && (was == text || changed == nil || !changed(kind)) {
					continue
				}
				raw := json.RawMessage(text)
				if current, err := b.store.Get(ctx, store.Kind(kind), id); err != nil {
					return err
				} else if current != nil {
					var held struct{ Revision int64 }
					if err := json.Unmarshal(current, &held); err != nil {
						return err
					}
					if _, err := b.store.Put(ctx, store.Kind(kind), raw, held.Revision); err != nil {
						return err
					}
					continue
				}
				var entity struct{ Revision int64 }
				if err := json.Unmarshal(raw, &entity); err != nil {
					return err
				}
				for expected := int64(0); expected < max(entity.Revision, 1); expected++ {
					if _, err := b.store.Put(ctx, store.Kind(kind), raw, expected); err != nil {
						return err
					}
				}
			}
		}
		if changed != nil && changed("memberships") {
			for id := range before["memberships"] {
				if _, kept := after["memberships"][id]; !kept {
					if err := b.store.RemoveMembership(ctx, id); err != nil {
						return err
					}
				}
			}
		}
		if call != nil {
			for _, secret := range call.Secrets {
				if _, err := b.store.Secret(ctx, secret.ProjectID, secret.ID); err == nil {
					continue
				}
				if err := b.store.SaveSecret(ctx, secret.ProjectID, secret.ID, secret.Credential); err != nil {
					return err
				}
			}
		}
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	if call != nil {
		for _, value := range call.Sensitive {
			b.store.RegisterSensitiveValue(value)
		}
	}
}

// app is the application the case's passes run on: the timed lease store and the services.
func (b *trBase) app() Application {
	// What answers at once lands before the pass goes on, by the reads' own state and not within a time of its own.
	app := Application{Store: b.timed, Services: b.services,
		landing: func(func() <-chan struct{}, func() bool) { b.line.settle() }}
	if b.runsHooks != nil {
		app.runs = b.runsHooks
	}
	return app
}

// scheduled runs the scheduled pass of at, which announces nothing, and expects it dispatched.
func (b *trBase) scheduled(at int64) {
	b.t.Helper()
	answer, err := DispatchPass(context.Background(), b.app(), b.conductors, PassOptions{Now: b.clock.Now,
		TelemetryWait: Wait(0), ScheduledAt: MS(at), Announce: func(context.Context) error { return nil }, Sleep: b.line.sleep})
	if err != nil || answer.Status != Dispatched {
		b.t.Fatalf("the scheduled pass of %d answered %v, %v", at, answer, err)
	}
}

// announced runs a pass an announcement starts now, without project ticks, and expects it dispatched.
func (b *trBase) announced() {
	b.t.Helper()
	answer, err := DispatchPass(context.Background(), b.app(), b.conductors, PassOptions{Now: b.clock.Now,
		TelemetryWait: Wait(0), Notified: true, Sleep: b.line.sleep})
	if err != nil || answer.Status != Dispatched {
		b.t.Fatalf("the announced pass answered %v, %v", answer, err)
	}
}

// advance runs a conductor step of the run.
func (b *trBase) advance(runID, conductor string, sliceMS int64) ports.Next {
	b.t.Helper()
	outcome, err := b.services.Runs.Advance(context.Background(), runID, conductor, sliceMS)
	if err != nil {
		b.t.Fatalf("the step of %s failed: %v", runID, err)
	}
	return outcome.Next
}

// trFirstSliceMS bounds, in real time, the first step of work the runner's gate holds, which ends once that work
// runs (fakeRunner.glance).
const trFirstSliceMS = 10_000

// firstStep runs the first conductor step of the run, which starts its round: the runner's gate holds its work,
// running under the execution it started, when the step ends.
func (b *trBase) firstStep(runID string) {
	b.t.Helper()
	defer b.runner.glance()()
	if next := b.advance(runID, b.conductorOf(runID), trFirstSliceMS); next != ports.Continue {
		b.t.Fatalf("the first step of %s answered %s, want continue", runID, next)
	}
	if run := b.record("runs", runID); textAt(run, "status") != "running" || textAt(run, "workId") == "" {
		b.t.Fatalf("the first step left %s %s at %s without its round's execution", runID, textAt(run, "status"), textAt(run, "stage"))
	}
}

// conductorOf is the conductor the run names.
func (b *trBase) conductorOf(runID string) string {
	b.t.Helper()
	conductor := textAt(b.record("runs", runID), "conductor", "id")
	if conductor == "" {
		b.t.Fatalf("run %s names no conductor", runID)
	}
	return conductor
}

// projectNamed is the id of the project of the name.
func (b *trBase) projectNamed(name string) string {
	b.t.Helper()
	for _, project := range b.list("projects") {
		if textAt(project, "name") == name {
			return textAt(project, "id")
		}
	}
	b.t.Fatalf("no project named %q", name)
	return ""
}

// connectionOf is the id of the event connection through scope.
func (b *trBase) connectionOf(scope string) string {
	b.t.Helper()
	for _, connection := range b.list("eventConnections") {
		if textAt(connection, "scope") == scope {
			return textAt(connection, "id")
		}
	}
	b.t.Fatalf("no event connection through %q", scope)
	return ""
}

// requestOf is the id of the request of the ticket objectID, or of the title for a request without a ticket.
func (b *trBase) requestOf(objectID, title string) string {
	b.t.Helper()
	for _, request := range b.list("requests") {
		if (objectID != "" && textAt(request, "source", "objectId") == objectID) || (objectID == "" && textAt(request, "title") == title) {
			return textAt(request, "id")
		}
	}
	b.t.Fatalf("no request of ticket %q or title %q", objectID, title)
	return ""
}

// runOf is the id of the run of the kind for the request.
func (b *trBase) runOf(kind, requestID string) string {
	b.t.Helper()
	for _, run := range b.list("runs") {
		if textAt(run, "kind") == kind && textAt(run, "requestId") == requestID {
			return textAt(run, "id")
		}
	}
	b.t.Fatalf("no %s run of request %s", kind, requestID)
	return ""
}

// listOf are the stored records of the kind of the project.
func (b *trBase) listOf(kind store.Kind, projectID string) []*jsjson.Object {
	var out []*jsjson.Object
	for _, record := range b.list(kind) {
		if textAt(record, "projectId") == projectID {
			out = append(out, record)
		}
	}
	return out
}

// polling sets the polling interval of the project's applied factory definition.
func (b *trBase) polling(projectID string, interval int64) {
	b.t.Helper()
	for _, definition := range b.list("factoryDefinitions") {
		if textAt(definition, "projectId") == projectID && textAt(definition, "goal") == "product" {
			operations, _ := definition.Object("operations")
			operations.Set("pollIntervalMs", float64(interval))
			b.put("factoryDefinitions", definition)
			return
		}
	}
	b.t.Fatalf("project %s has no product factory definition", projectID)
}

// numberAt is the number at the path; NaN when there is none.
func numberAt(value any, path ...string) float64 {
	number, ok := member(value, path...).(float64)
	if !ok {
		return math.NaN()
	}
	return number
}

// nullAt reports whether the path holds no value or null.
func nullAt(value any, path ...string) bool { return member(value, path...) == nil }

func trGaps(instants []int64) []int64 {
	var gaps []int64
	for i := 1; i < len(instants); i++ {
		gaps = append(gaps, instants[i]-instants[i-1])
	}
	return gaps
}

func trMax(values []int64) int64 {
	if len(values) == 0 {
		return math.MinInt64
	}
	return slices.Max(values)
}

// trOther is another project beside the one with running work.
type trOther struct {
	interval int64
	tracker  int64
	// work is a ticket of its own with work its re-reads cover ("received"), or that ticket's analysis queued,
	// which a claim reads the ticket for first ("queued"); no ticket otherwise.
	work string
	// unconnected: without a connection at all.
	unconnected bool
	// firstInterval is its interval for the first pass only, which sets its ticks apart from those of the running
	// work's project.
	firstInterval int64
}

type trOtherProject struct {
	trOther
	project, scope string
}

// trRan is one scheduled pass: when it was scheduled, began and ended.
type trRan struct{ scheduled, begun, ended int64 }

// trWorld is the TypeScript world: a ticket's running code work in project A polled every interval, whose tracker
// answers as tracker says, and others more projects; with queued, A also has a second ticket whose code work is
// queued once the first pass ran. Scheduled dispatcher passes, a minute apart, run as the deployment's do on a
// clock whose tracker answers take their time beside the ticks.
type trWorld struct {
	*trBase
	project, connection string
	running, queued     string
	queuedRevision      float64
	others              []trOtherProject
	start               int64
	measured            int
	ran                 []trRan
}

type trWorldOptions struct {
	interval int64
	tracker  int64
	queued   bool
	others   []trOther
}

func newTrWorld(t *testing.T, name string, options trWorldOptions) *trWorld {
	t.Helper()
	b := newTrBase(t, name, 4, func(rec *recordedTestCase) *recordedCall { return rec.call(t, "dispatchPass", 0) })
	f := &trWorld{trBase: b}
	f.project = b.projectNamed("Test project")
	f.connection = b.connectionOf("team/repository")
	f.running = b.runOf("change", b.requestOf("701", ""))
	f.events.setTicket("701", trTicket("In Progress", "ABC-701", trPriority(2)))
	for n, other := range options.others {
		item := trOtherProject{trOther: other, project: b.projectNamed(fmt.Sprintf("Other %d", n)), scope: fmt.Sprintf("team/hung-%d", n)}
		f.others = append(f.others, item)
		if other.unconnected {
			continue
		}
		if other.work != "" {
			objectID := fmt.Sprint(800 + n)
			f.events.setTicket(objectID, trTicket("In Progress", "ABC-"+objectID, trPriority(2)))
		}
		f.events.answers(item.scope, other.tracker)
	}
	// The runner's gate holds the running work's build; the runs service's confirmation of ends takes a lease
	// round trip of the clock.
	b.runner.hold()
	b.runsHooks = &trRuns{Runs: b.services.Runs, onConfirm: func() { b.line.add(trLatencyMS) }}
	// The first scheduled pass claims the running work, whose conductor's first step starts its round.
	f.start = b.clock.Now()
	b.scheduled(f.start)
	b.firstStep(f.running)
	for _, other := range f.others {
		if other.firstInterval != 0 {
			b.polling(other.project, other.interval)
		}
	}
	// From now on A's tracker answers as the case says.
	f.events.answers("team/repository", options.tracker)
	if options.queued {
		// The second ticket's request is analysed now, and its code work queued: the records the TypeScript
		// fixture made for them.
		f.events.setTicket("702", trTicket("In Progress", "ABC-702", trPriority(2)))
		stepped := b.rec.call(t, "runs.advance", 0)
		next := b.rec.call(t, "dispatchPass", 1)
		b.carry(*stepped.After, next.Before, nil, next)
		f.queued = b.runOf("change", b.requestOf("702", ""))
		f.queuedRevision = numberAt(b.record("runs", f.queued), "revision")
	}
	f.measured = len(f.events.readsSoFar())
	return f
}

// reads are the reads of tickets by id through scope since the first pass.
func (f *trWorld) reads(scope string) []trRead {
	var out []trRead
	for _, read := range f.events.readsSoFar()[f.measured:] {
		if read.Scope == scope {
			out = append(out, read)
		}
	}
	return out
}

// passes runs count scheduled passes from the minute after the last one.
func (f *trWorld) passes(count int) []trRan {
	f.t.Helper()
	for range count {
		at := f.start + int64(len(f.ran)+1)*trMinute
		f.line.advance(at, nil)
		begun := f.clock.Now()
		f.scheduled(at)
		f.ran = append(f.ran, trRan{scheduled: at, begun: begun, ended: f.clock.Now()})
	}
	return slices.Clone(f.ran)
}

// answered is when each successful read of the running work's ticket was sent.
func (f *trWorld) answered() []int64 {
	var sent []int64
	for _, read := range f.reads("team/repository") {
		if read.OK && read.reads("701") {
			sent = append(sent, read.Sent)
		}
	}
	return sent
}

// handedOver checks that every scheduled pass ended before the next scheduled instant, and that no tick found the
// lease held by another.
func (b *trBase) handedOver(ran []trRan) {
	b.t.Helper()
	if refused := b.timed.refused(); refused != 0 {
		b.t.Errorf("%d ticks found the controller lease held by another", refused)
	}
	for _, pass := range ran {
		if pass.ended >= pass.scheduled+trMinute {
			b.t.Errorf("the pass scheduled at %d ended %d ms after it", pass.scheduled, pass.ended-pass.scheduled)
		}
	}
}

// moveAt has a person move ticket objectID to state at instant.
func (b *trBase) moveAt(instant int64, objectID string, state, identifier string) {
	b.line.at(instant, func() { b.events.setTicket(objectID, trTicket(state, identifier, trPriority(2))) })
}

func trCase(prefix, format string, args ...any) string { return prefix + fmt.Sprintf(format, args...) }

// trPolled is the interval a project the TypeScript case polled every interval is polled at now: no shorter than
// the floor.
func trPolled(interval int64) int64 { return max(interval, trFloorMS) }

// tests/tracker-reads-beside-ticks.test.ts > the ticket of running work whose tracker answers each request in a
// few seconds > is read again at most an interval plus that answer apart, and its work stops within as much of a
// move (polled every %i ms beside a project polled every %i ms, answers in %i ms)
func TestTrackerReadsRereadSlowTicketsAnIntervalPlusTheirAnswerApart(t *testing.T) {
	t.Parallel()
	for _, c := range [][3]int64{{30_000, 10_000, 3_000}, {30_000, 10_000, 6_000}, {10_000, 30_000, 3_000}, {10_000, 30_000, 6_000}} {
		interval, other, latency := c[0], c[1], c[2]
		polled := trPolled(interval)
		t.Run(fmt.Sprint(c), func(t *testing.T) {
			t.Parallel()
			f := newTrWorld(t, trCase("the ticket of running work whose tracker answers each request in a few seconds > ",
				"is read again at most an interval plus that answer apart, and its work stops within as much of a move (polled every %d ms beside a project polled every %d ms, answers in %d ms)",
				interval, other, latency), trWorldOptions{interval: interval, tracker: latency,
				others: []trOther{{interval: other, tracker: trAtOnce, unconnected: true}}})
			movedAt := f.start + 3*trMinute + 1_500
			f.moveAt(movedAt, "701", "Backlog", "ABC-7")
			ran := f.passes(4)
			f.handedOver(ran)
			reads := f.answered()
			if want := int(math.Floor(4 * trMinute / float64(polled+latency))); len(reads) < want {
				t.Errorf("%d answered reads, want at least %d", len(reads), want)
			}
			if gap := trMax(trGaps(reads)); gap > polled+latency+trLatencyMS {
				t.Errorf("reads %v %d ms apart at most, want at most %d", reads, gap, polled+latency+trLatencyMS)
			}
			run := f.record("runs", f.running)
			if member(run, "cancelRequested") != true {
				t.Fatalf("the run's stop was not asked for: %s", asJSON(run))
			}
			if late := numberAt(run, "cancelRequestedAt") - float64(movedAt); !(late <= float64(polled+latency+trLatencyMS)) {
				t.Errorf("its stop was asked for %v ms after the move", late)
			}
			if reason := textAt(f.record("requests", textAt(run, "requestId")), "hold", "reason"); reason != "inactive" {
				t.Errorf("its request is held for %q, want inactive", reason)
			}
			// The conductor's next step ends the work as held, keeping its usage.
			if next := f.advance(f.running, textAt(run, "conductor", "id"), 5_000); next != ports.End {
				t.Fatalf("the next step answered %s, want end", next)
			}
			ended := f.record("runs", f.running)
			if textAt(ended, "stage") == "termination_unknown" {
				dtGraceDeviation(t)
			}
			if textAt(ended, "status") != "cancelled" || textAt(ended, "stage") != "held" {
				t.Errorf("the run ended %s at %s, want cancelled at held", textAt(ended, "status"), textAt(ended, "stage"))
			}
		})
	}
}

// startedRun checks that the run is running under a conductor the state machine confirmed.
func (b *trBase) startedRun(runID string) {
	b.t.Helper()
	run := b.record("runs", runID)
	if textAt(run, "status") != "running" || member(run, "conductor", "confirmed") != true {
		b.t.Fatalf("run %s is %s under conductor %s, want running under a confirmed one", runID, textAt(run, "status"),
			asJSON(member(run, "conductor")))
	}
}

// tests/tracker-reads-beside-ticks.test.ts > a ticket's queued work whose tracker answers each request in a few
// seconds > starts within two scheduled passes without an announcement (polled every %i ms beside a project polled
// every %i ms, answers in %i ms)
func TestTrackerReadsStartQueuedWorkOfASlowTrackerWithinTwoPasses(t *testing.T) {
	t.Parallel()
	for _, c := range [][3]int64{{30_000, 10_000, 3_000}, {30_000, 10_000, 6_000}, {10_000, 30_000, 3_000}, {10_000, 30_000, 6_000}} {
		interval, other, latency := c[0], c[1], c[2]
		t.Run(fmt.Sprint(c), func(t *testing.T) {
			t.Parallel()
			f := newTrWorld(t, trCase("a ticket's queued work whose tracker answers each request in a few seconds > ",
				"starts within two scheduled passes without an announcement (polled every %d ms beside a project polled every %d ms, answers in %d ms)",
				interval, other, latency), trWorldOptions{interval: interval, tracker: latency, queued: true,
				others: []trOther{{interval: other, tracker: trAtOnce, unconnected: true}}})
			if status := textAt(f.record("runs", f.queued), "status"); status != "queued" {
				t.Fatalf("the second ticket's work is %s, want queued", status)
			}
			ran := f.passes(2)
			f.handedOver(ran)
			f.startedRun(f.queued)
			// It was claimed on a read of its ticket that answered.
			if !slices.ContainsFunc(f.reads("team/repository"), func(read trRead) bool { return read.OK && read.reads("702") }) {
				t.Error("no read of its ticket answered")
			}
		})
	}
}

// tests/tracker-reads-beside-ticks.test.ts > a ticket's queued work whose tracker answers each request in a few
// seconds > starts in a pass an announcement starts once its ticket was read again, its tracker answering in %i ms
func TestTrackerReadsStartQueuedWorkInAnAnnouncedPassOnceItsTicketWasRead(t *testing.T) {
	t.Parallel()
	for _, latency := range []int64{3_000, 6_000} {
		t.Run(fmt.Sprint(latency), func(t *testing.T) {
			t.Parallel()
			f := newTrWorld(t, trCase("a ticket's queued work whose tracker answers each request in a few seconds > ",
				"starts in a pass an announcement starts once its ticket was read again, its tracker answering in %d ms", latency),
				trWorldOptions{interval: 30_000, tracker: latency, queued: true,
					others: []trOther{{interval: 10_000, tracker: trAtOnce, unconnected: true}}})
			// No scheduled pass ran for minutes: what was last read of its ticket is too old to claim on.
			f.line.advance(f.start+3*trMinute, nil)
			before := len(f.reads("team/repository"))
			announcedAt := f.clock.Now()
			f.announced()
			f.startedRun(f.queued)
			run := f.record("runs", f.queued)
			// Its ticket was read first, and the claim came once that read answered.
			var read *trRead
			for _, item := range f.reads("team/repository")[before:] {
				if item.reads("702") {
					read = &item
					break
				}
			}
			if read == nil || !read.OK {
				t.Fatalf("no answered read of its ticket: %+v", read)
			}
			if read.Ended-read.Sent != latency {
				t.Errorf("the read took %d ms, want %d", read.Ended-read.Sent, latency)
			}
			if activeSince := numberAt(run, "activeSince"); !(activeSince >= float64(read.Ended)) ||
				!(activeSince-float64(announcedAt) <= float64(latency+3*trLatencyMS)) {
				t.Errorf("it became active at %v; the read ended at %d, the announcement came at %d", activeSince, read.Ended, announcedAt)
			}
		})
	}
}

// tests/tracker-reads-beside-ticks.test.ts > a ticket's queued work whose tracker answers each request in a few
// seconds > claims nothing in a pass an announcement starts while its ticket moved to Backlog, holding its request
func TestTrackerReadsClaimNothingInAnAnnouncedPassWhileTheTicketMovedToBacklog(t *testing.T) {
	t.Parallel()
	f := newTrWorld(t, "a ticket's queued work whose tracker answers each request in a few seconds > claims nothing in a pass an announcement starts while its ticket moved to Backlog, holding its request",
		trWorldOptions{interval: 30_000, tracker: 6_000, queued: true})
	f.line.advance(f.start+3*trMinute, nil)
	f.events.setTicket("702", trTicket("Backlog", "ABC-702", trPriority(2)))
	f.announced()
	run := f.record("runs", f.queued)
	if textAt(run, "status") != "queued" || !nullAt(run, "conductor") {
		t.Fatalf("the work is %s under %s, want queued without a conductor", textAt(run, "status"), asJSON(member(run, "conductor")))
	}
	if reason := textAt(f.record("requests", textAt(run, "requestId")), "hold", "reason"); reason != "inactive" {
		t.Errorf("its request is held for %q, want inactive", reason)
	}
}

// tests/tracker-reads-beside-ticks.test.ts > a ticket's queued work whose tracker answers each request in a few
// seconds > claims nothing while the read of its ticket fails, changing nothing, and starts once a later read
// answers
func TestTrackerReadsClaimNothingWhileTheReadFailsAndStartOnceALaterReadAnswers(t *testing.T) {
	t.Parallel()
	f := newTrWorld(t, "a ticket's queued work whose tracker answers each request in a few seconds > claims nothing while the read of its ticket fails, changing nothing, and starts once a later read answers",
		trWorldOptions{interval: 30_000, tracker: trNever, queued: true})
	requestID := textAt(f.record("runs", f.queued), "requestId")
	before := f.record("requests", requestID)
	ran := f.passes(2)
	f.handedOver(ran)
	run := f.record("runs", f.queued)
	if textAt(run, "status") != "queued" || numberAt(run, "revision") != f.queuedRevision || !nullAt(run, "conductor") {
		t.Fatalf("the work changed: %s", asJSON(run))
	}
	request := f.record("requests", requestID)
	if textAt(request, "state") != textAt(before, "state") || numberAt(request, "revision") != numberAt(before, "revision") ||
		!nullAt(request, "hold") {
		t.Fatalf("its request changed: %s", asJSON(request))
	}
	// Every read of its tickets ended within its own time, failing.
	for _, read := range f.reads("team/repository") {
		if read.OK || read.Ended-read.Sent > ticketshandler.TicketReadMS {
			t.Errorf("a read %+v answered or took longer than %d ms", read, ticketshandler.TicketReadMS)
		}
	}
	f.events.answers("team/repository", trAtOnce)
	f.passes(1)
	if status := textAt(f.record("runs", f.queued), "status"); status != "running" {
		t.Fatalf("the work is %s once a read answered, want running", status)
	}
}

// tests/tracker-reads-beside-ticks.test.ts > a project polled every 10 seconds whose tracker answers each request
// in 6 seconds > takes in an issue filed with it within a few ticks and keeps its running ticket read at most 16
// seconds apart — now polled at the 60-second floor, so at most an interval and that answer apart.
func TestTrackerReadsTakeInAFiledIssueAndKeepTheRunningTicketReadOfAFastSlowProject(t *testing.T) {
	t.Parallel()
	f := newTrWorld(t, "a project polled every 10 seconds whose tracker answers each request in 6 seconds > takes in an issue filed with it within a few ticks and keeps its running ticket read at most 16 seconds apart",
		trWorldOptions{interval: 10_000, tracker: 6_000, others: []trOther{{interval: 30_000, tracker: trAtOnce, unconnected: true}}})
	filedAt := f.clock.Now()
	f.events.mu.Lock()
	f.events.filed["team/repository"] = []events.IncomingEvent{trFiled("950", filedAt, "Filed with team/repository",
		"team/repository", trTicket("Todo", "ABC-950", trPriority(2)))}
	f.events.mu.Unlock()
	ran := f.passes(2)
	f.handedOver(ran)
	if !slices.ContainsFunc(f.listOf("requests", f.project), func(request *jsjson.Object) bool {
		return textAt(request, "title") == "Filed with team/repository"
	}) {
		t.Error("the filed issue was not taken in")
	}
	if gap := trMax(trGaps(f.answered())); gap > trPolled(10_000)+6_000+trLatencyMS {
		t.Errorf("the running ticket was read %d ms apart at most, want at most %d", gap, trPolled(10_000)+6_000+trLatencyMS)
	}
}

// trFiled is an issue filed with scope at the instant.
func trFiled(objectID string, at int64, title, scope string, ticket *events.Ticket) events.IncomingEvent {
	var event events.IncomingEvent
	event.ObjectID = objectID
	event.Revision = time.UnixMilli(at).UTC().Format("2006-01-02T15:04:05.000Z")
	event.OccurredAt = float64(at)
	event.Kind = "created"
	event.Title = title
	event.Body = "Fix the spelling."
	url := "https://github.com/" + scope + "/issues/" + objectID
	event.URL = &url
	event.Ticket = ticket
	return event
}

// trHung are the cases of trackers that never answer beside the 30-second (or 10-second) project with running
// work.
var trHung = []struct {
	name     string
	interval int64
	others   []trOther
}{
	{"one at the same interval with work", 30_000, []trOther{{interval: 30_000, tracker: trNever, work: "received"}}},
	{"two at the same interval with work", 30_000, []trOther{{interval: 30_000, tracker: trNever, work: "received"},
		{interval: 30_000, tracker: trNever, work: "received"}}},
	{"three at the same interval with work", 30_000, []trOther{{interval: 30_000, tracker: trNever, work: "received"},
		{interval: 30_000, tracker: trNever, work: "received"}, {interval: 30_000, tracker: trNever, work: "received"}}},
	{"one with work ticking 20 seconds apart from it", 30_000, []trOther{{interval: 30_000, tracker: trNever, work: "received",
		firstInterval: 80_000}}},
	{"one of a project polled every 50 seconds", 30_000, []trOther{{interval: 50_000, tracker: trNever, work: "received"}}},
	{"one with work and one whose queued work a claim reads first", 30_000, []trOther{
		{interval: 30_000, tracker: trNever, work: "received"}, {interval: 60_000, tracker: trNever, work: "queued"}}},
	{"one with work and one whose queued work a claim reads first, beside a 10-second project", 10_000, []trOther{
		{interval: 30_000, tracker: trNever, work: "received"}, {interval: 60_000, tracker: trNever, work: "queued"}}},
	{"one with work of a project polled every 55 seconds, as it is", 55_000, []trOther{{interval: 55_000, tracker: trNever, work: "received"}}},
	{"eight with work and eight whose queued work a claim reads first, beside a 60-second project", 60_000, func() []trOther {
		var others []trOther
		for range 8 {
			others = append(others, trOther{interval: 60_000, tracker: trNever, work: "received"})
		}
		for range 8 {
			others = append(others, trOther{interval: 120_000, tracker: trNever, work: "queued"})
		}
		return others
	}()},
}

// tests/tracker-reads-beside-ticks.test.ts > running work beside trackers that never answer > keeps its ticket
// read an interval apart, stops its work within the interval of a move, and hands every pass over in time (%s)
func TestTrackerReadsKeepRunningWorkReadBesideTrackersThatNeverAnswer(t *testing.T) {
	t.Parallel()
	for _, c := range trHung {
		t.Run(c.name, func(t *testing.T) {
			t.Parallel()
			f := newTrWorld(t, "running work beside trackers that never answer > keeps its ticket read an interval apart, stops its work within the interval of a move, and hands every pass over in time ("+c.name+")",
				trWorldOptions{interval: c.interval, others: c.others})
			// A person moves the running ticket just after one of its reads.
			movedAt := f.start + 3*trMinute + 31_000
			f.moveAt(movedAt, "701", "Backlog", "ABC-7")
			ran := f.passes(4)
			f.handedOver(ran)
			reads := f.answered()
			polled := trPolled(c.interval)
			if want := int(4*trMinute/polled) - 1; len(reads) < want {
				t.Errorf("%d answered reads, want at least %d", len(reads), want)
			}
			if gap := trMax(trGaps(reads)); gap > polled+trLatencyMS {
				t.Errorf("reads %v %d ms apart at most, want at most %d", reads, gap, polled+trLatencyMS)
			}
			run := f.record("runs", f.running)
			if member(run, "cancelRequested") != true {
				t.Fatalf("the run's stop was not asked for: %s", asJSON(run))
			}
			if late := numberAt(run, "cancelRequestedAt") - float64(movedAt); !(late <= float64(polled+trLatencyMS)) {
				t.Errorf("its stop was asked for %v ms after the move", late)
			}
			// Each unresponsive connection was asked, each read ending within its own time; nothing of its work
			// changed.
			for _, other := range f.others {
				asked := f.reads(other.scope)
				if other.work != "" && len(asked) == 0 {
					t.Errorf("%s was never asked", other.scope)
				}
				for _, read := range asked {
					if read.Ended-read.Sent > ticketshandler.TicketReadMS {
						t.Errorf("a read of %s took %d ms", other.scope, read.Ended-read.Sent)
					}
				}
				connections := f.listOf("eventConnections", other.project)
				if len(connections) == 0 || textAt(connections[0], "lastError") != "provider_unavailable" {
					t.Errorf("the connection of %s keeps %v", other.scope, connections)
				}
				for _, request := range f.listOf("requests", other.project) {
					if textAt(request, "state") != "received" || !nullAt(request, "hold") {
						t.Errorf("a request of %s changed: %s", other.scope, asJSON(request))
					}
				}
				// Its queued work, whose ticket no read answered, was never claimed.
				for _, queued := range f.listOf("runs", other.project) {
					if textAt(queued, "requestId") != "" && (textAt(queued, "status") != "queued" || !nullAt(queued, "conductor")) {
						t.Errorf("work of %s was claimed: %s", other.scope, asJSON(queued))
					}
				}
			}
		})
	}
}

// tests/tracker-reads-beside-ticks.test.ts > running work beside trackers that never answer > marks work no
// conductor can follow unconfirmed within 30 seconds of the stop a move of its ticket asks for, beside %i such
// trackers
func TestTrackerReadsMarkUnfollowedWorkUnconfirmedBesideTrackersThatNeverAnswer(t *testing.T) {
	t.Parallel()
	for _, count := range []int{1, 2, 3} {
		t.Run(fmt.Sprint(count), func(t *testing.T) {
			t.Parallel()
			var others []trOther
			for range count {
				others = append(others, trOther{interval: 30_000, tracker: trNever, work: "received"})
			}
			f := newTrWorld(t, fmt.Sprintf("running work beside trackers that never answer > marks work no conductor can follow unconfirmed within 30 seconds of the stop a move of its ticket asks for, beside %d such trackers", count),
				trWorldOptions{interval: 30_000, others: others})
			// Its conductor's execution ended without a notice, and the state machine refuses new starts.
			f.conductors.end(f.conductorOf(f.running))
			f.conductors.mu.Lock()
			f.conductors.failing = true
			f.conductors.mu.Unlock()
			movedAt := f.start + trMinute + 31_000
			f.moveAt(movedAt, "701", "Backlog", "ABC-7")
			ran := f.passes(2)
			f.handedOver(ran)
			run := f.record("runs", f.running)
			if textAt(run, "status") != "unknown" || textAt(run, "stage") != "termination_unknown" {
				t.Fatalf("the run is %s at %s, want unknown at termination_unknown", textAt(run, "status"), textAt(run, "stage"))
			}
			if late := numberAt(run, "cancelRequestedAt") - float64(movedAt); !(late <= 30_000+trLatencyMS) {
				t.Errorf("its stop was asked for %v ms after the move", late)
			}
			if late := numberAt(run, "updatedAt") - numberAt(run, "cancelRequestedAt"); !(late <= 30_000+trLatencyMS) {
				t.Errorf("it was marked %v ms after its stop was asked for", late)
			}
		})
	}
}

// trLateGrace is the TypeScript lateGrace: project A's code work whose active-time allowance ends offset into the
// minute after the first pass, its grace ending just after a scheduled instant; its conductor's execution ended
// without a notice and the state machine refuses new starts, or with unreadable the running executions cannot be
// read. Project B, ticking with A, has a ticket with work whose tracker never answers with hung, or answers at
// once. Each judgement and each tracker read is logged in order.
type trLateGrace struct {
	*trWorld
	allowanceEnd int64
	mu           sync.Mutex
	log          []trLogged
}

type trLogged struct {
	what string
	at   int64
}

func newTrLateGrace(t *testing.T, name string, hung, unreadable bool, offset int64) *trLateGrace {
	t.Helper()
	tracker := trAtOnce
	if hung {
		tracker = trNever
	}
	f := &trLateGrace{trWorld: newTrWorld(t, name, trWorldOptions{interval: 30_000,
		others: []trOther{{interval: 30_000, tracker: tracker, work: "received"}}})}
	f.allowanceEnd = f.start + trMinute + offset
	run := f.run(f.running)
	var runs []*cstore.RunsClass
	for _, record := range f.listOf("runs", f.project) {
		runs = append(runs, decodedAs[cstore.RunsClass](t, "runs", record))
	}
	used, _, err := budget.Usage(runs, run, float64(f.clock.Now()))
	if err != nil {
		t.Fatal(err)
	}
	encoded, err := json.Marshal(budget.RunBudget(run))
	if err != nil {
		t.Fatal(err)
	}
	value, err := jsjson.ParseBytes(encoded)
	if err != nil {
		t.Fatal(err)
	}
	allowance := value.(*jsjson.Object)
	limits, _ := allowance.Object("limits")
	limits.Set("activeMs", float64(f.allowanceEnd-f.clock.Now())+used)
	f.edit("runs", f.running, func(record *jsjson.Object) { record.Set("budget", allowance) })
	f.conductors.end(f.conductorOf(f.running))
	f.conductors.mu.Lock()
	f.conductors.failing = true
	if unreadable {
		f.conductors.liveHook = func() (map[string]struct{}, bool, error) {
			return nil, false, fmt.Errorf("The running executions cannot be read.")
		}
	}
	f.conductors.mu.Unlock()
	logged := func(what string) func() {
		return func() {
			f.mu.Lock()
			defer f.mu.Unlock()
			f.log = append(f.log, trLogged{what: what, at: f.clock.Now()})
		}
	}
	f.runsHooks.onJudge = logged("judge")
	f.events.mu.Lock()
	f.events.onFetch = logged("read")
	f.events.mu.Unlock()
	return f
}

// tests/tracker-reads-beside-ticks.test.ts > the first judgement of a scheduled pass > comes before any tracker
// read of the pass, so work no conductor can follow is marked unconfirmed within 30 s of its allowance end
// (another tracker never answers: %s)
func TestTrackerReadsJudgeFirstInAScheduledPass(t *testing.T) {
	t.Parallel()
	for _, hung := range []bool{false, true} {
		t.Run(fmt.Sprint(hung), func(t *testing.T) {
			t.Parallel()
			f := newTrLateGrace(t, fmt.Sprintf("the first judgement of a scheduled pass > comes before any tracker read of the pass, so work no conductor can follow is marked unconfirmed within 30 s of its allowance end (another tracker never answers: %t)", hung),
				hung, false, 36_000)
			ran := f.passes(2)
			f.handedOver(ran)
			run := f.record("runs", f.running)
			if textAt(run, "status") != "unknown" || textAt(run, "stage") != "termination_unknown" {
				t.Fatalf("the run is %s at %s, want unknown at termination_unknown", textAt(run, "status"), textAt(run, "stage"))
			}
			if late := numberAt(run, "updatedAt") - float64(f.allowanceEnd); !(late <= 30_000+trLatencyMS) {
				t.Errorf("it was marked %v ms after its allowance end", late)
			}
			f.mu.Lock()
			log := slices.Clone(f.log)
			f.mu.Unlock()
			for _, pass := range ran {
				index := slices.IndexFunc(log, func(entry trLogged) bool { return entry.at >= pass.begun })
				if index < 0 || log[index].what != "judge" {
					t.Errorf("the pass that began at %d did not judge first: %v", pass.begun, log)
				}
			}
		})
	}
}

// tests/tracker-reads-beside-ticks.test.ts > the first judgement of a scheduled pass > marks work whose conductor
// may still run unconfirmed at the end of its grace while the running executions cannot be read (another tracker
// never answers: %s)
func TestTrackerReadsMarkWorkUnconfirmedAtItsGraceEndWhileExecutionsCannotBeRead(t *testing.T) {
	t.Parallel()
	for _, hung := range []bool{false, true} {
		t.Run(fmt.Sprint(hung), func(t *testing.T) {
			t.Parallel()
			f := newTrLateGrace(t, fmt.Sprintf("the first judgement of a scheduled pass > marks work whose conductor may still run unconfirmed at the end of its grace while the running executions cannot be read (another tracker never answers: %t)", hung),
				hung, true, 32_000)
			ran := f.passes(2)
			f.handedOver(ran)
			run := f.record("runs", f.running)
			if textAt(run, "status") != "unknown" || textAt(run, "stage") != "termination_unknown" {
				t.Fatalf("the run is %s at %s, want unknown at termination_unknown", textAt(run, "status"), textAt(run, "stage"))
			}
			if late := numberAt(run, "updatedAt") - float64(f.allowanceEnd); !(late >= 30_000) || !(late <= 30_000+trLatencyMS) {
				t.Errorf("it was marked %v ms after its allowance end, want within %d ms of its grace end", late, trLatencyMS)
			}
		})
	}
}

// trSlowBesideFast is the TypeScript slowBesideFast: project "fast" polled every fastInterval (its tracker answers
// at once) and project "Slow" polled every 30 s, whose tracker answers each request, polls and re-reads alike, in
// latency ms; both have a baseline and a connection, and scheduled passes run a minute apart.
type trSlowBesideFast struct {
	*trBase
	slow, connection string
	start            int64
}

func newTrSlowBesideFast(t *testing.T, name string, latency int64) *trSlowBesideFast {
	t.Helper()
	b := newTrBase(t, name, 0, func(rec *recordedTestCase) *recordedCall { return rec.call(t, "dispatchPass", 0) })
	f := &trSlowBesideFast{trBase: b, slow: b.projectNamed("Slow"), connection: b.connectionOf("team/slow")}
	f.events.answers("team/slow", latency)
	// The first recorded pass is the one of the minute after the case's start.
	f.start = trScheduledAt(t, b.rec.call(t, "dispatchPass", 0)) - trMinute
	return f
}

// passes runs scheduled passes at each minute after the start, the first from the clock's instant.
func (f *trSlowBesideFast) passes(count int) {
	f.t.Helper()
	for n := 1; n <= count; n++ {
		at := f.start + int64(n)*trMinute
		f.line.advance(at, nil)
		f.scheduled(at)
	}
}

// trScheduledAt is the instant the recorded pass was scheduled for.
func trScheduledAt(t *testing.T, call *recordedCall) int64 {
	t.Helper()
	var args struct {
		Options struct{ ScheduledAt *int64 }
	}
	if err := json.Unmarshal(call.Args, &args); err != nil || args.Options.ScheduledAt == nil {
		t.Fatalf("the recorded pass was scheduled for no instant: %s", call.Args)
	}
	return *args.Options.ScheduledAt
}

func trClaimed(runs []*jsjson.Object) bool {
	return slices.ContainsFunc(runs, func(run *jsjson.Object) bool {
		return textAt(run, "status") != "queued" || !nullAt(run, "conductor")
	})
}

// tests/tracker-reads-beside-ticks.test.ts > the work of a ticket request whose tracker answers each request in a
// few seconds > starts the analysis of an issue filed with it (answers in %i ms, beside a project polled every %i
// ms)
func TestTrackerReadsStartTheAnalysisOfAnIssueFiledWithASlowTracker(t *testing.T) {
	t.Parallel()
	for _, c := range [][2]int64{{3_000, 10_000}, {6_000, 10_000}, {6_000, 30_000}} {
		latency, fast := c[0], c[1]
		t.Run(fmt.Sprint(c), func(t *testing.T) {
			t.Parallel()
			f := newTrSlowBesideFast(t, fmt.Sprintf("the work of a ticket request whose tracker answers each request in a few seconds > starts the analysis of an issue filed with it (answers in %d ms, beside a project polled every %d ms)", latency, fast), latency)
			filedAt := f.start
			f.events.setTicket("900", trTicket("Todo", "ABC-900", trPriority(2)))
			f.events.mu.Lock()
			f.events.filed["team/slow"] = []events.IncomingEvent{trFiled("900", filedAt, "Filed with team/slow", "team/slow",
				trTicket("Todo", "ABC-900", trPriority(2)))}
			f.events.mu.Unlock()
			f.passes(3)
			var titles []string
			for _, request := range f.listOf("requests", f.slow) {
				titles = append(titles, textAt(request, "title"))
			}
			if !slices.Equal(titles, []string{"Filed with team/slow"}) {
				t.Fatalf("the slow project's requests are %v", titles)
			}
			var analyses []*jsjson.Object
			for _, run := range f.listOf("runs", f.slow) {
				if textAt(run, "kind") == "analysis" {
					analyses = append(analyses, run)
				}
			}
			if !trClaimed(analyses) {
				t.Errorf("no analysis was claimed: %v", analyses)
			}
		})
	}
}

// tests/tracker-reads-beside-ticks.test.ts > the work of a ticket request whose tracker answers each request in a
// few seconds > starts the analyses of the subtasks split from a ticket request's analysis (answers in %i ms,
// beside a project polled every %i ms)
func TestTrackerReadsStartTheAnalysesOfSubtasksOfASlowTicket(t *testing.T) {
	t.Parallel()
	for _, c := range [][2]int64{{3_000, 10_000}, {6_000, 10_000}, {6_000, 30_000}} {
		latency, fast := c[0], c[1]
		t.Run(fmt.Sprint(c), func(t *testing.T) {
			t.Parallel()
			f := newTrSlowBesideFast(t, fmt.Sprintf("the work of a ticket request whose tracker answers each request in a few seconds > starts the analyses of the subtasks split from a ticket request's analysis (answers in %d ms, beside a project polled every %d ms)", latency, fast), latency)
			// The parent ticket's request was analysed and split before the first pass, as the recording shows.
			f.events.setTicket("903", trTicket("In Progress", "ABC-903", trPriority(2)))
			parent := f.requestOf("903", "")
			if state := textAt(f.record("requests", parent), "state"); state != "split" {
				t.Fatalf("the parent request is %s, want split", state)
			}
			f.passes(3)
			var subtasks []string
			for _, request := range f.listOf("requests", f.slow) {
				if textAt(request, "parentId") == parent {
					subtasks = append(subtasks, textAt(request, "id"))
				}
			}
			if len(subtasks) != 2 {
				t.Fatalf("%d subtasks, want 2", len(subtasks))
			}
			var analyses []*jsjson.Object
			for _, run := range f.listOf("runs", f.slow) {
				if textAt(run, "kind") == "analysis" && slices.Contains(subtasks, textAt(run, "requestId")) {
					analyses = append(analyses, run)
				}
			}
			if !trClaimed(analyses) {
				t.Errorf("no subtask's analysis was claimed: %v", analyses)
			}
			// The subtasks have no ticket of their own: their claims read the parent's.
			if !slices.ContainsFunc(f.events.readsSoFar(), func(read trRead) bool {
				return read.Scope == "team/slow" && read.OK && read.reads("903")
			}) {
				t.Error("no read of the parent's ticket answered")
			}
		})
	}
}

// trQueuedAfterMove is the TypeScript queuedAfterMove: project A, polled every interval with at most one run at a
// time, has running ticket 701 and ticket 702, whose analysis waits for A's one place; with beside, an unconnected
// project the TypeScript case polled every 10 seconds ticks beside it, now at the 60-second floor. The scheduled
// pass at one minute reads A's tickets with work again at about 60 s, both In Progress, and ends. With state, a
// person moves 702 there at 62 s; at 65 s a person cancels 701's run, which its conductor's next step ends, freeing
// A's place. No pass ticks between the scheduled minutes, so the pass at two minutes is the next tick.
type trQueuedAfterMove struct {
	*trWorld
	waiting          string
	movedAt, freedAt int64
	mu               sync.Mutex
	claimedAt        map[string]int64
}

func newTrQueuedAfterMove(t *testing.T, name string, interval int64, state string, beside bool) *trQueuedAfterMove {
	t.Helper()
	var others []trOther
	if beside {
		others = []trOther{{interval: 10_000, tracker: trAtOnce, unconnected: true}}
	}
	w := newTrWorld(t, name, trWorldOptions{interval: interval, others: others})
	f := &trQueuedAfterMove{trWorld: w, claimedAt: map[string]int64{}}
	for _, definition := range f.list("factoryDefinitions") {
		if textAt(definition, "projectId") == f.project && textAt(definition, "goal") == "product" {
			operations, _ := definition.Object("operations")
			operations.Set("maxConcurrent", 1.0)
			f.put("factoryDefinitions", definition)
		}
	}
	// 702's ticket request and its analysis, queued while A's one place is taken: the records the TypeScript
	// fixture made for them.
	f.events.setTicket("702", trTicket("In Progress", "ABC-702", trPriority(2)))
	stepped := f.rec.call(t, "runs.advance", 0)
	next := f.rec.call(t, "dispatchPass", 1)
	f.carry(*stepped.After, next.Before, nil, next)
	f.waiting = f.requestOf("702", "")
	f.movedAt = f.start + 62_000
	f.freedAt = f.start + 65_000
	if state != "" {
		f.moveAt(f.movedAt, "702", state, "ABC-702")
	}
	f.line.at(f.freedAt, func() {
		run := f.record("runs", f.running)
		if _, err := f.services.Runs.Cancel(context.Background(), f.actor, f.project, f.running, numberAt(run, "revision")); err != nil {
			t.Errorf("the cancellation failed: %v", err)
			return
		}
		current := f.record("runs", f.running)
		if _, err := f.services.Runs.Advance(context.Background(), f.running, textAt(current, "conductor", "id"), 5_000); err != nil {
			t.Errorf("the cancelled run's step failed: %v", err)
		}
	})
	f.conductors.onStart = func(runID string) {
		f.mu.Lock()
		defer f.mu.Unlock()
		f.claimedAt[runID] = f.clock.Now()
	}
	return f
}

// analysis is 702's queued analysis as it stands now.
func (f *trQueuedAfterMove) analysis() *jsjson.Object {
	return f.record("runs", f.runOf("analysis", f.waiting))
}

func (f *trQueuedAfterMove) claimed(runID string) (int64, bool) {
	f.mu.Lock()
	defer f.mu.Unlock()
	at, ok := f.claimedAt[runID]
	return at, ok
}

// tests/tracker-reads-beside-ticks.test.ts > queued work whose ticket a person moved out of the work states after
// its last re-read > starts nothing once a place frees, a read sent after the claim picked it showing the move
// (polled every %i ms beside a 10-second project, moved to %s)
func TestTrackerReadsStartNothingOnceAPlaceFreesForATicketMovedAfterItsReread(t *testing.T) {
	t.Parallel()
	for _, c := range []struct {
		interval int64
		state    string
	}{{30_000, "Backlog"}, {600_000, "Backlog"}, {30_000, "Done"}} {
		t.Run(fmt.Sprint(c.interval, c.state), func(t *testing.T) {
			t.Parallel()
			f := newTrQueuedAfterMove(t, fmt.Sprintf("queued work whose ticket a person moved out of the work states after its last re-read > starts nothing once a place frees, a read sent after the claim picked it showing the move (polled every %d ms beside a 10-second project, moved to %s)", c.interval, c.state),
				c.interval, c.state, true)
			// The pass at two minutes is the next tick after the place frees.
			count := 2
			if c.interval != 30_000 {
				count = 11
			}
			ran := f.passes(count)
			f.handedOver(ran)
			run := f.analysis()
			if _, claimed := f.claimed(textAt(run, "id")); claimed || !nullAt(run, "conductor") || !nullAt(run, "activeSince") {
				t.Fatalf("the analysis was claimed: %s", asJSON(run))
			}
			request := f.record("requests", f.waiting)
			if c.state == "Done" {
				if textAt(request, "state") != "cancelled" || textAt(run, "status") != "cancelled" {
					t.Errorf("the request is %s and its analysis %s, want both cancelled", textAt(request, "state"), textAt(run, "status"))
				}
			} else if textAt(request, "hold", "reason") != "inactive" || textAt(run, "status") != "queued" {
				t.Errorf("the request is held %s and its analysis %s, want held inactive and queued",
					asJSON(member(request, "hold")), textAt(run, "status"))
			}
			// The move showed in a read sent once the place freed, by the next scheduled pass's tick.
			index := slices.IndexFunc(f.reads("team/repository"), func(read trRead) bool {
				return read.OK && read.reads("702") && read.Sent > f.movedAt
			})
			if index < 0 {
				t.Fatal("no read after the move answered")
			}
			read := f.reads("team/repository")[index]
			if read.Sent < f.freedAt || read.Sent-f.freedAt > trFloorMS+3*trLatencyMS {
				t.Errorf("the read after the move was sent at %d; the place freed at %d", read.Sent, f.freedAt)
			}
		})
	}
}

// tests/tracker-reads-beside-ticks.test.ts > queued work whose ticket a person moved out of the work states after
// its last re-read > starts it on the next tick once a place frees, on a read of its ticket sent after the claim
// picked it
func TestTrackerReadsStartQueuedWorkOnTheNextTickOnceAPlaceFrees(t *testing.T) {
	t.Parallel()
	f := newTrQueuedAfterMove(t, "queued work whose ticket a person moved out of the work states after its last re-read > starts it on the next tick once a place frees, on a read of its ticket sent after the claim picked it",
		30_000, "", true)
	// The pass at two minutes is the next tick after the place frees.
	ran := f.passes(2)
	f.handedOver(ran)
	run := f.analysis()
	f.startedRun(textAt(run, "id"))
	index := slices.IndexFunc(f.reads("team/repository"), func(read trRead) bool {
		return read.OK && read.reads("702") && read.Sent >= f.freedAt
	})
	if index < 0 {
		t.Fatal("no read of its ticket after the place freed answered")
	}
	// The next tick is also A's re-read, which reads the picked work's ticket with the others: one read of the
	// connection that tick, never one more for the claim.
	read := f.reads("team/repository")[index]
	claimedAt, _ := f.claimed(textAt(run, "id"))
	if sent := slices.DeleteFunc(f.reads("team/repository"), func(other trRead) bool {
		return other.Sent < f.freedAt || other.Sent > claimedAt
	}); len(sent) != 1 {
		t.Errorf("%d reads of the connection between the place freeing and the claim, want one", len(sent))
	}
	if claimedAt < read.Ended || claimedAt-f.freedAt > trFloorMS+3*trLatencyMS {
		t.Errorf("it was claimed at %d; the read ended at %d, the place freed at %d", claimedAt, read.Ended, f.freedAt)
	}
}

// tests/tracker-reads-beside-ticks.test.ts > queued work whose ticket a person moved out of the work states after
// its last re-read > starts nothing for it without another project ticking between the re-reads
func TestTrackerReadsStartNothingWithoutAnotherProjectTickingBetweenRereads(t *testing.T) {
	t.Parallel()
	f := newTrQueuedAfterMove(t, "queued work whose ticket a person moved out of the work states after its last re-read > starts nothing for it without another project ticking between the re-reads",
		30_000, "Backlog", false)
	ran := f.passes(2)
	f.handedOver(ran)
	run := f.analysis()
	if _, claimed := f.claimed(textAt(run, "id")); claimed || textAt(run, "status") != "queued" {
		t.Fatalf("the analysis was claimed: %s", asJSON(run))
	}
	if reason := textAt(f.record("requests", f.waiting), "hold", "reason"); reason != "inactive" {
		t.Errorf("the request is held for %q, want inactive", reason)
	}
}
