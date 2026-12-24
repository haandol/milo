package control

import (
	"context"
	"encoding/json"
	"math"
	"slices"
	"sort"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/connectors/events"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// tests/tick-poll-budget.test.ts: the polls and re-reads of a dispatcher pass run beside its ticks, each connection's
// within its own time, so a long or unresponsive tracker delays neither another connection's re-read nor the
// handoff. As in the TypeScript test, the passes run on a virtual clock (tests/support/virtual-clock.ts) whose waits
// end as it passes them — a tracker's answer, a person's move — so the work beside the ticks takes its time on the
// clock without holding the ticks back.

const (
	pbMinute = 60_000
	// pbIntervalMS is every project's polling interval here. The recorded test polled them every 10 and 30 seconds;
	// the polling interval is no shorter than 60 seconds now (docs/adr/projects/profile/0001-profile.md), and an
	// interval stored under the earlier bounds is read as that floor, so each scheduled pass reads each connection
	// once.
	pbIntervalMS = 60_000
	// pbLatencyMS is how long a lease round trip takes on the test clock.
	pbLatencyMS = 200
	// pbProviderTimeoutMS is how long a provider request may take before it ends on its own.
	pbProviderTimeoutMS = 15_000
)

// pbWait is one wait on the virtual clock: until its instant, then done closes or act runs; a tracker's answer is
// work, whose end the clock lets land before it moves on.
type pbWait struct {
	at   int64
	done chan struct{}
	act  func()
	work bool
}

// pbClock is the test clock of tests/support/virtual-clock.ts: setting it later ends every wait it passes, and
// advance moves through them one at a time, letting what each one ended land before it moves on, as a pass's sleep
// does. What the ended work does lands in real time on the store (see pbStore): the clock moves on once the store
// has been quiet for a moment and each tracker answer it ended has been taken up.
type pbClock struct {
	mu      sync.Mutex
	time    int64
	waits   []*pbWait
	store   *pbStore
	pending map[*pbWait]time.Time
}

func newPBClock(start int64) *pbClock { return &pbClock{time: start, pending: map[*pbWait]time.Time{}} }

func (c *pbClock) Now() int64 {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.time
}

// endLocked takes the waits up to at off the clock, to end once the lock is let go.
func (c *pbClock) endLocked(at int64) []*pbWait {
	var ended []*pbWait
	for len(c.waits) > 0 && c.waits[0].at <= at {
		ended = append(ended, c.waits[0])
		c.waits = c.waits[1:]
	}
	for _, wait := range ended {
		if wait.work {
			c.pending[wait] = time.Now()
		}
	}
	return ended
}

func pbEnd(ended []*pbWait) {
	for _, wait := range ended {
		if wait.act != nil {
			wait.act()
		} else {
			close(wait.done)
		}
	}
}

// Add moves the clock on by ms, ending every wait it passes.
func (c *pbClock) Add(ms int64) {
	c.mu.Lock()
	c.time += ms
	ended := c.endLocked(c.time)
	c.mu.Unlock()
	pbEnd(ended)
}

func (c *pbClock) addLocked(wait *pbWait) {
	c.waits = append(c.waits, wait)
	sort.SliceStable(c.waits, func(i, j int) bool { return c.waits[i].at < c.waits[j].at })
}

// until closes once the clock reached instant.
func (c *pbClock) until(instant int64, work bool) <-chan struct{} {
	c.mu.Lock()
	defer c.mu.Unlock()
	done := make(chan struct{})
	if instant <= c.time {
		close(done)
		return done
	}
	c.addLocked(&pbWait{at: instant, done: done, work: work})
	return done
}

// at runs act once the clock reached instant.
func (c *pbClock) at(instant int64, act func()) {
	c.mu.Lock()
	if instant <= c.time {
		c.mu.Unlock()
		act()
		return
	}
	c.addLocked(&pbWait{at: instant, act: act})
	c.mu.Unlock()
}

// asked notes that a tracker request began: an answer the clock ended before it has been taken up.
func (c *pbClock) asked() {
	c.mu.Lock()
	defer c.mu.Unlock()
	clear(c.pending)
}

// pbClosed reports whether wake has closed.
func pbClosed(wake <-chan struct{}) bool {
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

// settle waits until what the waits the clock ended started has landed: every tracker answer it ended was taken up
// (the store was written or another request began since) or a while went by, and the store has been quiet for a
// moment; it ends at once when wake closes.
func (c *pbClock) settle(wake <-chan struct{}) {
	const step = 500 * time.Microsecond
	quiet, last := 0, c.store.activity()
	for !pbClosed(wake) {
		time.Sleep(step)
		ops, inflight := c.store.counts()
		c.mu.Lock()
		if ops != last {
			clear(c.pending)
		}
		waiting := false
		for wait, since := range c.pending {
			if time.Since(since) > 200*time.Millisecond {
				delete(c.pending, wait)
				continue
			}
			waiting = true
		}
		c.mu.Unlock()
		if waiting || inflight > 0 || ops != last {
			quiet, last = 0, ops
			continue
		}
		if quiet++; quiet >= 6 {
			return
		}
	}
}

// advance moves the clock to until, ending each wait on the way at its instant and letting what it ended land
// before moving on; it stops at that instant once wake closes, as a pass's wait ends when a read lands.
func (c *pbClock) advance(until int64, wake <-chan struct{}) {
	for {
		c.settle(wake)
		if pbClosed(wake) {
			return
		}
		c.mu.Lock()
		if len(c.waits) == 0 || c.waits[0].at > until {
			c.mu.Unlock()
			break
		}
		c.time = max(c.time, c.waits[0].at)
		ended := c.endLocked(c.time)
		c.mu.Unlock()
		pbEnd(ended)
	}
	c.mu.Lock()
	c.time = max(c.time, until)
	ended := c.endLocked(c.time)
	c.mu.Unlock()
	pbEnd(ended)
}

// sleep is a pass's wait on the clock.
func (c *pbClock) sleep() Sleep {
	return func(_ context.Context, ms float64, wake <-chan struct{}) {
		c.advance(c.Now()+int64(math.Ceil(ms)), wake)
	}
}

// pbStore is the canonical store, counting the operations under way and begun, so the virtual clock lets what the
// work beside the ticks writes land before it moves on.
type pbStore struct {
	platform.StateStore
	mu       sync.Mutex
	ops      uint64
	inflight int
}

func (s *pbStore) begin() func() {
	s.mu.Lock()
	s.ops++
	s.inflight++
	s.mu.Unlock()
	return func() {
		s.mu.Lock()
		s.ops++
		s.inflight--
		s.mu.Unlock()
	}
}

func (s *pbStore) counts() (uint64, int) {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.ops, s.inflight
}

func (s *pbStore) activity() uint64 {
	ops, _ := s.counts()
	return ops
}

func (s *pbStore) Get(ctx context.Context, kind store.Kind, id string) (json.RawMessage, error) {
	defer s.begin()()
	return s.StateStore.Get(ctx, kind, id)
}

func (s *pbStore) Require(ctx context.Context, kind store.Kind, id string) (json.RawMessage, error) {
	defer s.begin()()
	return s.StateStore.Require(ctx, kind, id)
}

func (s *pbStore) Page(ctx context.Context, kind store.Kind, projectID *string, after string, limit int) ([]json.RawMessage, error) {
	defer s.begin()()
	return s.StateStore.Page(ctx, kind, projectID, after, limit)
}

func (s *pbStore) List(ctx context.Context, kind store.Kind, projectID *string) ([]json.RawMessage, error) {
	defer s.begin()()
	return s.StateStore.List(ctx, kind, projectID)
}

func (s *pbStore) Put(ctx context.Context, kind store.Kind, value json.RawMessage, expected int64) (json.RawMessage, error) {
	defer s.begin()()
	return s.StateStore.Put(ctx, kind, value, expected)
}

func (s *pbStore) Atomic(ctx context.Context, operation func(ctx context.Context) error) error {
	defer s.begin()()
	return s.StateStore.Atomic(ctx, operation)
}

func (s *pbStore) Audit(ctx context.Context, projectID, actorID, action, targetID string, at int64) error {
	defer s.begin()()
	return s.StateStore.Audit(ctx, projectID, actorID, action, targetID, at)
}

func (s *pbStore) Secret(ctx context.Context, projectID, id string) (store.Credential, error) {
	defer s.begin()()
	return s.StateStore.Secret(ctx, projectID, id)
}

func (s *pbStore) Redactor(ctx context.Context, projectID string) (func(string) string, error) {
	defer s.begin()()
	return s.StateStore.Redactor(ctx, projectID)
}

func (s *pbStore) Redact(ctx context.Context, projectID, text string) (string, error) {
	defer s.begin()()
	return s.StateStore.Redact(ctx, projectID, text)
}

// pbLeases is the installation's leases as the canonical store keeps them (tests/support/virtual-clock.ts
// TimedLeases): acquiring the controller lease takes pbLatencyMS of the clock, and counts how many times a tick
// found it held by another; every other lease is kept by name.
type pbLeases struct {
	clock   *pbClock
	mu      sync.Mutex
	held    *store.Lease
	others  map[string]*store.Lease
	refused int
}

var _ Store = (*pbLeases)(nil)

func (l *pbLeases) AcquireLease(_ context.Context, name, owner string, now, durationMs int64) (*store.Lease, error) {
	if name == ControllerLease {
		l.clock.Add(pbLatencyMS)
	}
	l.mu.Lock()
	defer l.mu.Unlock()
	held := l.held
	if name != ControllerLease {
		held = l.others[name]
		if held != nil && held.ExpiresAt > now && held.Owner != owner {
			return nil, nil
		}
	} else if held != nil && held.ExpiresAt > now && held.Owner != owner {
		l.refused++
		return nil, nil
	}
	generation := int64(1)
	if held != nil {
		generation = held.Generation + 1
	}
	lease := &store.Lease{Name: name, Owner: owner, Generation: generation, ExpiresAt: now + durationMs}
	if name == ControllerLease {
		l.held = lease
	} else {
		l.others[name] = lease
	}
	copied := *lease
	return &copied, nil
}

func (l *pbLeases) RenewLease(_ context.Context, lease store.Lease, now, durationMs int64) (*store.Lease, error) {
	l.mu.Lock()
	defer l.mu.Unlock()
	if lease.Name == ControllerLease {
		if l.held == nil || l.held.Generation != lease.Generation {
			return nil, nil
		}
	} else if held := l.others[lease.Name]; held == nil || held.Generation != lease.Generation || held.ExpiresAt <= now {
		return nil, nil
	}
	renewed := lease
	renewed.ExpiresAt = now + durationMs
	if lease.Name == ControllerLease {
		l.held = &renewed
	} else {
		l.others[lease.Name] = &renewed
	}
	copied := renewed
	return &copied, nil
}

func (l *pbLeases) ReleaseLease(_ context.Context, lease store.Lease) error {
	l.mu.Lock()
	defer l.mu.Unlock()
	if lease.Name == ControllerLease {
		if l.held != nil && l.held.Generation == lease.Generation {
			l.held = nil
		}
		return nil
	}
	if held := l.others[lease.Name]; held != nil && held.Generation == lease.Generation {
		released := *held
		released.ExpiresAt = 0
		l.others[lease.Name] = &released
	}
	return nil
}

func (l *pbLeases) AssertLease(_ context.Context, lease store.Lease, _ int64) error {
	now := l.clock.Now()
	l.mu.Lock()
	defer l.mu.Unlock()
	held := l.held
	if lease.Name != ControllerLease {
		held = l.others[lease.Name]
	}
	if held == nil || held.Generation != lease.Generation || held.ExpiresAt <= now {
		return domain.NewError(domain.NotReady)
	}
	return nil
}

func (l *pbLeases) SetLeaseGuard(store.Guard) {}

func (l *pbLeases) refusals() int {
	l.mu.Lock()
	defer l.mu.Unlock()
	return l.refused
}

// pbRead is one read of tickets by id through a scope: when it was sent and ended, and whether it answered.
type pbRead struct {
	scope     string
	ids       []string
	sent, end int64
	answered  bool
}

// pbTracker is the tracker of tests/support/virtual-clock.ts (TimedTracker) on the virtual clock, whose tickets the
// test moves. The trackers of the scopes in hung never answer, so each of their requests, polls and re-reads alike,
// ends at its timeout; those in slow answer each request after that many milliseconds unless its timeout ends it
// first, a poll answering the issues filed there; those in long have that many pages of changes left to read, each
// page taking a second. Every other scope's request answers at once. Requests under way together each take their
// own time from their own start. Its other operations are the world's tracker's.
type pbTracker struct {
	*fakeTracker
	clock *pbClock

	mu     sync.Mutex
	ticket map[string]events.Ticket
	hung   map[string]bool
	slow   map[string]int64
	filed  map[string][]events.IncomingEvent
	long   map[string]int
	pages  []string
	reads  []*pbRead
	// polls are the scopes each poll request went through, in order.
	polls []string
}

var _ platform.EventPort = (*pbTracker)(nil)

func pbTicket(state string) events.Ticket {
	identifier, priority, createdAt := "ABC-7", 2.0, 500.0
	return events.Ticket{Identifier: &identifier, State: &state, Labels: []string{"milo"}, Priority: &priority, CreatedAt: &createdAt}
}

func (p *pbTracker) setTicket(objectID string, ticket events.Ticket) {
	p.mu.Lock()
	defer p.mu.Unlock()
	p.ticket[objectID] = ticket
}

// taking takes ms of the clock from now, or until timeoutMS ends it; it answers whether it ran to its end.
func (p *pbTracker) taking(ms float64, timeoutMS *float64) bool {
	ends := math.Min(ms, pbProviderTimeoutMS)
	if timeoutMS != nil {
		ends = math.Min(ends, *timeoutMS)
	}
	<-p.clock.until(p.clock.Now()+int64(math.Ceil(ends)), true)
	return ends >= ms
}

func (p *pbTracker) Poll(_ context.Context, connection cstore.EventConnection, _ events.Credential, options events.PollOptions) (*events.PollResult, error) {
	p.clock.asked()
	scope := connection.Scope
	p.mu.Lock()
	p.polls = append(p.polls, scope)
	hung, left := p.hung[scope], p.long[scope]
	latency, slow := p.slow[scope]
	filed := slices.Clone(p.filed[scope])
	p.mu.Unlock()
	if hung {
		p.taking(math.Inf(1), options.TimeoutMS)
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	if slow {
		if !p.taking(float64(latency), options.TimeoutMS) {
			return nil, domain.NewError(domain.ProviderUnavailable)
		}
		cursor := connection.Cursor
		if len(filed) > 0 {
			cursor = &filed[len(filed)-1].Revision
		}
		return &events.PollResult{Events: filed, Cursor: cursor}, nil
	}
	if left == 0 {
		return &events.PollResult{Events: []events.IncomingEvent{}}, nil
	}
	if !p.taking(1_000, options.TimeoutMS) {
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	p.mu.Lock()
	p.pages = append(p.pages, scope)
	p.long[scope] = left - 1
	p.mu.Unlock()
	return &events.PollResult{Events: []events.IncomingEvent{}, Cursor: connection.Cursor, More: left > 1}, nil
}

func (p *pbTracker) FetchIssues(_ context.Context, connection cstore.EventConnection, _ events.Credential, objectIDs []string,
	_ map[string]string, timeoutMS *float64) ([]events.IncomingEvent, error) {
	p.clock.asked()
	scope := connection.Scope
	read := &pbRead{scope: scope, ids: slices.Clone(objectIDs), sent: p.clock.Now()}
	p.mu.Lock()
	p.reads = append(p.reads, read)
	hung, latency := p.hung[scope], p.slow[scope]
	_, slow := p.slow[scope]
	p.mu.Unlock()
	defer func() {
		p.mu.Lock()
		read.end = p.clock.Now()
		p.mu.Unlock()
	}()
	if hung {
		p.taking(math.Inf(1), timeoutMS)
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	if slow && !p.taking(float64(latency), timeoutMS) {
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	p.mu.Lock()
	defer p.mu.Unlock()
	answer := []events.IncomingEvent{}
	for _, objectID := range objectIDs {
		ticket, ok := p.ticket[objectID]
		if !ok {
			continue
		}
		ticket.Labels = slices.Clone(ticket.Labels)
		url := "https://github.com/" + scope + "/issues/" + objectID
		answer = append(answer, events.IncomingEvent{IncomingEvent: rt.IncomingEvent{ObjectID: objectID, Revision: "r", OccurredAt: 1,
			Kind: "updated", Title: "Fix guide", Body: "Fix the spelling.", URL: &url}, Ticket: &ticket})
	}
	read.answered = true
	return answer, nil
}

// readsOf are when each read through the scope since the n-th was sent.
func (p *pbTracker) readsOf(scope string, since int) []int64 {
	p.mu.Lock()
	defer p.mu.Unlock()
	var sent []int64
	for _, read := range p.reads[since:] {
		if read.scope == scope {
			sent = append(sent, read.sent)
		}
	}
	return sent
}

func (p *pbTracker) pagesOf(scope string) int {
	p.mu.Lock()
	defer p.mu.Unlock()
	n := 0
	for _, page := range p.pages {
		if page == scope || scope == "" {
			n++
		}
	}
	return n
}

func (p *pbTracker) readCount() int {
	p.mu.Lock()
	defer p.mu.Unlock()
	return len(p.reads)
}

// pbDelayedRuns is the runs service of the passes, whose confirmation of ends takes a lease round trip of the
// clock.
type pbDelayedRuns struct {
	passRuns
	clock *pbClock
}

func (r pbDelayedRuns) ConfirmEnds(ctx context.Context) error {
	r.clock.Add(pbLatencyMS)
	return r.passRuns.ConfirmEnds(ctx)
}

// pbOthers is what the other projects of pbLongPolls are like.
type pbOthers struct {
	// tracker is what their trackers do: each connection has a poll of 400 one-second pages under way ("long", the
	// default), never answers ("hung"), or answers each request after slow milliseconds, a poll answering an issue
	// filed after the first pass.
	tracker string
	slow    int64
	// work: each has a ticket with work, which its tick reads again.
	work bool
}

// pbRan is when a scheduled pass began and ended, and the scheduled instant it ran for.
type pbRan struct{ scheduled, begun, ended int64 }

// pbPolls is a ticket's running code work in a project polled at the recorded interval, and more projects as the
// recorded test made them, each with one connection. Scheduled dispatcher passes, a minute apart, run as the
// deployment's do, on a clock whose tracker answers take their time beside the ticks.
type pbPolls struct {
	t        *testing.T
	w        *world
	clock    *pbClock
	tracker  *pbTracker
	leases   *pbLeases
	app      Application
	queued   string
	start    int64
	measured int
	others   []string
	scopes   []string
}

// pass runs a scheduled pass for the instant.
func (p *pbPolls) pass(scheduledAt int64) {
	p.t.Helper()
	answer, err := DispatchPass(context.Background(), p.app, p.w.conductors, PassOptions{Now: p.clock.Now, TelemetryWait: Wait(0),
		ScheduledAt: MS(scheduledAt), Sleep: p.clock.sleep()})
	if err != nil || answer.Status != Dispatched {
		p.t.Fatalf("the pass at %d answered %v, %v", scheduledAt, answer, err)
	}
}

// passes runs count scheduled passes from a minute after the first, with what happens at its instant meanwhile.
func (p *pbPolls) passes(count int, happenings map[int64]func()) []pbRan {
	p.t.Helper()
	for at, act := range happenings {
		p.clock.at(at, act)
	}
	var ran []pbRan
	for n := 1; n <= count; n++ {
		at := p.start + int64(n)*pbMinute
		p.clock.advance(at, nil)
		begun := p.clock.Now()
		p.pass(at)
		ran = append(ran, pbRan{scheduled: at, begun: begun, ended: p.clock.Now()})
	}
	return ran
}

// reads are when each read of the running work's ticket since the first pass was sent.
func (p *pbPolls) reads() []int64 { return p.tracker.readsOf("team/repository", p.measured) }

// pbSeedNew writes the records of the recorded call's starting state that the store does not hold — what the
// TypeScript test made between its calls, such as the other projects and their connections — with the call's
// secrets and sensitive values.
func pbSeedNew(t *testing.T, w *world, call *recordedCall) {
	t.Helper()
	f := recordedFixture(t)
	held := recStoreRecords(t, w.store)
	err := w.store.Atomic(context.Background(), func(ctx context.Context) error {
		for kind, items := range f.States[call.Before] {
			for _, item := range items {
				raw := json.RawMessage(f.Records[item])
				id, _ := recRecord(t, raw)
				if _, ok := held[kind][id]; ok {
					continue
				}
				var entity struct {
					Revision int64 `json:"revision"`
				}
				if err := json.Unmarshal(raw, &entity); err != nil {
					return err
				}
				for expected := int64(0); expected < max(entity.Revision, 1); expected++ {
					if _, err := w.store.Put(ctx, store.Kind(kind), raw, expected); err != nil {
						return err
					}
				}
			}
		}
		for _, secret := range call.Secrets {
			if _, err := w.store.Secret(ctx, secret.ProjectID, secret.ID); err == nil {
				continue
			}
			if err := w.store.SaveSecret(ctx, secret.ProjectID, secret.ID, secret.Credential); err != nil {
				return err
			}
		}
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	for _, value := range call.Sensitive {
		w.store.RegisterSensitiveValue(value)
	}
}

// pbLongPolls enacts the recorded test's setup (tests/tick-poll-budget.test.ts longPolls): the ticket's running
// work claimed by the first scheduled pass and started by its conductor's first step, then the other projects with
// their connections as the recorded test made them, and their trackers as the case sets them.
func pbLongPolls(t *testing.T, name string, others int, options pbOthers) *pbPolls {
	t.Helper()
	c := recordedTest(t, name)
	first := c.call(t, "dispatchPass", 0)
	clock := newPBClock(first.Now)
	tracker := &pbTracker{fakeTracker: newFakeTracker(t, newTestClock(first.Now)), clock: clock, ticket: map[string]events.Ticket{},
		hung: map[string]bool{}, slow: map[string]int64{}, filed: map[string][]events.IncomingEvent{}, long: map[string]int{}}
	w := amWorld(t, first, worldOptions{Configure: func(d *platform.Dependencies) {
		clock.store = &pbStore{StateStore: d.Store}
		d.Store = clock.store
		d.Now = clock.Now
		d.Events = tracker
	}})
	amAnswerSource(t, w, c)
	amAnswerRunner(t, w, c)
	tracker.setTicket("701", pbTicket("In Progress"))
	w.runner.hold()
	queued := textAt(amOne(t, w, "runs", func(run *jsjson.Object) bool {
		return textAt(run, "status") == "queued" && textAt(run, "kind") == "change"
	}), "id")
	leases := &pbLeases{clock: clock, others: map[string]*store.Lease{}}
	p := &pbPolls{t: t, w: w, clock: clock, tracker: tracker, leases: leases, queued: queued,
		app: Application{Store: leases, Services: w.services, runs: pbDelayedRuns{passRuns: w.services.Runs, clock: clock}}}
	// The first scheduled pass claims the work, whose conductor's first step starts its round.
	p.start = clock.Now()
	p.pass(p.start)
	conductor, ok := w.run(queued).Conductor.Get()
	if !ok {
		t.Fatal("the first pass claimed no conductor for the work")
	}
	step, err := w.services.Runs.Advance(context.Background(), queued, conductor.ID, 50)
	if err != nil || step.Next != "continue" {
		t.Fatalf("the first step answered %+v, %v", step, err)
	}
	// The other projects, each polled at its interval with one connection, as the recorded test made them.
	pbSeedNew(t, w, c.call(t, "dispatchPass", 1))
	for _, connection := range w.list("eventConnections") {
		if scope := textAt(connection, "scope"); strings.HasPrefix(scope, "team/long-") {
			p.scopes = append(p.scopes, scope)
			p.others = append(p.others, textAt(connection, "projectId"))
		}
	}
	if len(p.scopes) != others {
		t.Fatalf("the recorded test made %d other connections, want %d", len(p.scopes), others)
	}
	for _, scope := range p.scopes {
		n, err := strconv.Atoi(strings.TrimPrefix(scope, "team/long-"))
		if err != nil {
			t.Fatal(err)
		}
		if options.work {
			tracker.setTicket(strconv.Itoa(800+n), pbTicket("In Progress"))
		}
		switch options.tracker {
		case "hung":
			tracker.hung[scope] = true
		case "slow":
			tracker.slow[scope] = options.slow
			filedAt := clock.Now()
			objectID := strconv.Itoa(900 + n)
			url := "https://github.com/" + scope + "/issues/" + objectID
			ticket := pbTicket("Todo")
			tracker.filed[scope] = []events.IncomingEvent{{IncomingEvent: rt.IncomingEvent{ObjectID: objectID,
				Revision: js.ISOString(float64(filedAt)), OccurredAt: float64(filedAt), Kind: "created", Title: "Filed with " + scope,
				Body: "Fix the spelling.", URL: &url}, Ticket: &ticket}}
		default:
			tracker.long[scope] = 400
		}
	}
	p.measured = tracker.readCount()
	return p
}

// pbGaps are the gaps between consecutive instants.
func pbGaps(instants []int64) []int64 {
	var gaps []int64
	for i := 1; i < len(instants); i++ {
		gaps = append(gaps, instants[i]-instants[i-1])
	}
	return gaps
}

// handedOver checks that every scheduled pass ended before the next scheduled instant, and that no tick found the
// lease held by another.
func (p *pbPolls) handedOver(ran []pbRan) {
	p.t.Helper()
	if refused := p.leases.refusals(); refused != 0 {
		p.t.Errorf("%d ticks found the controller lease held", refused)
	}
	for _, pass := range ran {
		if pass.ended >= pass.scheduled+pbMinute {
			p.t.Errorf("the pass for %s ended at %s, after the next scheduled instant", js.ISOString(float64(pass.scheduled)), js.ISOString(float64(pass.ended)))
		}
	}
}

// expectReads checks that the running work's ticket was read at least least times since the first pass, never more
// than interval (and a lease round trip) apart.
func (p *pbPolls) expectReads(least int, interval int64) {
	p.t.Helper()
	reads := p.reads()
	if len(reads) < least {
		p.t.Errorf("%d reads of the running ticket, want at least %d", len(reads), least)
	}
	if gaps := pbGaps(reads); len(gaps) > 0 && slices.Max(gaps) > interval+pbLatencyMS {
		p.t.Errorf("the reads of the running ticket were %v apart, more than %d", gaps, interval+pbLatencyMS)
	}
}

// expectStopped checks that the work was asked to stop within one polling interval of its ticket's move.
func (p *pbPolls) expectStopped(movedAt int64) {
	p.t.Helper()
	run := p.w.run(p.queued)
	at, ok := run.CancelRequestedAt.Get()
	if !run.CancelRequested || !ok {
		p.t.Fatalf("the work was not asked to stop: %s", asJSON(p.w.record("runs", p.queued)))
	}
	if at-float64(movedAt) > pbIntervalMS {
		p.t.Errorf("the work was asked to stop %v ms after its ticket moved", at-float64(movedAt))
	}
}

// moved moves the running work's ticket out of the work states at the instant.
func (p *pbPolls) moved(at int64) map[int64]func() {
	return map[int64]func(){at: func() { p.tracker.setTicket("701", pbTicket("Backlog")) }}
}

// expectFailedConnections checks that each other connection was asked and its failure shows.
func (p *pbPolls) expectFailedConnections() {
	p.t.Helper()
	for _, connection := range p.w.list("eventConnections") {
		if strings.HasPrefix(textAt(connection, "scope"), "team/long-") && textAt(connection, "lastError") != "provider_unavailable" {
			p.t.Errorf("connection %s shows %q", textAt(connection, "scope"), textAt(connection, "lastError"))
		}
	}
}

func pbEach(t *testing.T, name string, run func(t *testing.T, others int)) {
	for _, others := range []int{1, 2, 3} {
		t.Run(strings.ReplaceAll(name, "%i", strconv.Itoa(others)), func(t *testing.T) { run(t, others) })
	}
}

// tests/tick-poll-budget.test.ts > the polls of one tick beside the ticket of running work > keep its re-reads 30
// seconds apart, and stop its work within 30 seconds of a move, beside %i long polls of projects at the same
// interval — now one polling interval (60 seconds) apart and within one interval of a move: one read a pass.
func TestTheRereadsOfRunningWorkKeepTheirIntervalBesideLongPolls(t *testing.T) {
	name := "keep its re-reads 30 seconds apart, and stop its work within 30 seconds of a move, beside %i long polls of projects at the same interval"
	pbEach(t, name, func(t *testing.T, others int) {
		p := pbLongPolls(t, strings.ReplaceAll(name, "%i", strconv.Itoa(others)), others, pbOthers{})
		movedAt := p.start + 3*pbMinute + 1_500
		ran := p.passes(4, p.moved(movedAt))
		p.handedOver(ran)
		p.expectReads(len(ran), pbIntervalMS)
		p.expectStopped(movedAt)
		// Every long poll went on at each tick.
		for _, scope := range p.scopes {
			if pages := p.tracker.pagesOf(scope); pages < 8 {
				t.Errorf("%s read %d pages, want at least 8", scope, pages)
			}
		}
	})
}

// tests/tick-poll-budget.test.ts > the polls of one tick beside the ticket of running work > keep its re-reads 30
// seconds apart, and stop its work within 30 seconds of a move, beside %i connections of projects at the same
// interval whose trackers never answer — now one polling interval (60 seconds) apart and within one of a move.
func TestTheRereadsOfRunningWorkKeepTheirIntervalBesideTrackersThatNeverAnswer(t *testing.T) {
	name := "keep its re-reads 30 seconds apart, and stop its work within 30 seconds of a move, beside %i connections of projects at the same interval whose trackers never answer"
	pbEach(t, name, func(t *testing.T, others int) {
		p := pbLongPolls(t, strings.ReplaceAll(name, "%i", strconv.Itoa(others)), others, pbOthers{tracker: "hung"})
		movedAt := p.start + 3*pbMinute + 1_500
		ran := p.passes(4, p.moved(movedAt))
		p.handedOver(ran)
		p.expectReads(len(ran), pbIntervalMS)
		p.expectStopped(movedAt)
		// Each unresponsive connection was still asked, and its failure shows.
		p.expectFailedConnections()
	})
}

// tests/tick-poll-budget.test.ts > the polls of one tick beside the ticket of running work > share their reading
// among the long polls so that each reads as many pages
func TestTheLongPollsOfATickShareTheirReading(t *testing.T) {
	p := pbLongPolls(t, "share their reading among the long polls so that each reads as many pages", 3, pbOthers{})
	p.passes(2, nil)
	var counts []int
	for _, scope := range p.scopes {
		counts = append(counts, p.tracker.pagesOf(scope))
	}
	if slices.Max(counts)-slices.Min(counts) > 4 {
		t.Errorf("the long polls read %v pages", counts)
	}
}

// tests/tick-poll-budget.test.ts > the re-reads of one tick beside other projects whose trackers with work never
// answer > keep the re-reads of a running ticket 30 seconds apart, and stop its work within 30 seconds of a move,
// beside %i such connections of projects at the same interval — now one polling interval (60 seconds) apart and
// within one of a move.
func TestTheRereadsOfRunningWorkKeepTheirIntervalBesideUnansweredRereadsOfOtherWork(t *testing.T) {
	name := "keep the re-reads of a running ticket 30 seconds apart, and stop its work within 30 seconds of a move, beside %i such connections of projects at the same interval"
	pbEach(t, name, func(t *testing.T, others int) {
		p := pbLongPolls(t, strings.ReplaceAll(name, "%i", strconv.Itoa(others)), others, pbOthers{tracker: "hung", work: true})
		movedAt := p.start + 3*pbMinute + 1_500
		ran := p.passes(4, p.moved(movedAt))
		p.handedOver(ran)
		p.expectReads(len(ran), pbIntervalMS)
		p.expectStopped(movedAt)
		// A re-read the time ran out for changed nothing: the other tickets' work is neither held nor ended.
		for _, request := range p.w.list("requests") {
			if !slices.Contains(p.others, textAt(request, "projectId")) {
				continue
			}
			if state := textAt(request, "state"); state != "received" || member(request, "hold") != nil {
				t.Errorf("another ticket's request is %s, held %s", state, asJSON(member(request, "hold")))
			}
		}
	})
}

// pbFiled are the titles of the other projects' requests filed after the first pass.
func (p *pbPolls) filed() []string {
	var titles []string
	for _, request := range p.w.list("requests") {
		if title := textAt(request, "title"); slices.Contains(p.others, textAt(request, "projectId")) && strings.HasPrefix(title, "Filed with") {
			titles = append(titles, title)
		}
	}
	slices.Sort(titles)
	return titles
}

// tests/tick-poll-budget.test.ts > the polls of one tick shared by a project polled every 10 seconds and one every 30
// seconds > take in an issue of the 30-second project whose tracker answers each request in 6 seconds, keeping the
// re-reads of the 10-second project 10 seconds apart. Both projects are polled every 60 seconds now: the slow
// tracker's issue is taken in while the other project's re-reads stay one interval apart.
func TestASlowTrackersIssueIsTakenInWhileTheRereadsBesideItKeepTheirInterval(t *testing.T) {
	p := pbLongPolls(t, "take in an issue of the 30-second project whose tracker answers each request in 6 seconds", 1,
		pbOthers{tracker: "slow", slow: 6_000})
	ran := p.passes(2, nil)
	p.handedOver(ran)
	if filed := p.filed(); !slices.Equal(filed, []string{"Filed with team/long-0"}) {
		t.Errorf("the filed requests are %v", filed)
	}
	p.expectReads(len(ran), pbIntervalMS)
}

// tests/tick-poll-budget.test.ts > the polls of one tick shared by a project polled every 10 seconds and one every 30
// seconds > keep the re-reads of the 10-second project 10 seconds apart beside a 30-second project whose tracker
// never answers (with work: %s). Both projects are polled every 60 seconds now: the re-reads stay one interval
// apart beside the project whose tracker never answers.
func TestTheRereadsKeepTheirIntervalBesideAProjectWhoseTrackerNeverAnswers(t *testing.T) {
	for _, work := range []bool{false, true} {
		name := "keep the re-reads of the 10-second project 10 seconds apart beside a 30-second project whose tracker never answers (with work: " +
			strconv.FormatBool(work) + ")"
		t.Run(name, func(t *testing.T) {
			p := pbLongPolls(t, name, 1, pbOthers{tracker: "hung", work: work})
			ran := p.passes(2, nil)
			p.handedOver(ran)
			p.expectReads(len(ran), pbIntervalMS)
			p.expectFailedConnections()
		})
	}
}
