package control

import (
	"context"
	"encoding/json"
	"errors"
	"slices"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/haandol/milo/server/internal/api/apitest"
	controlhandler "github.com/haandol/milo/server/internal/api/features/control/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	"github.com/haandol/milo/server/internal/api/platform/telemetry"
	"github.com/haandol/milo/server/internal/api/services"
	"github.com/haandol/milo/server/internal/connectors/events"
	"github.com/haandol/milo/server/internal/connectors/providerhttp"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	"github.com/haandol/milo/server/internal/connectors/trackers"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/reviewtier"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// This file is the shared test world of the control plane's tests: the composed Go services over a store of the
// test's own on the local DynamoDB (apitest), a test clock, and fakes of the external ports — the lease store a
// pass holds its leases in, the conductors, the trackers, the runner and the source provider — modelled on the
// TypeScript tests' fixtures.

// testClock is a clock the test moves; every read answers the same instant until it is moved.
type testClock struct{ at atomic.Int64 }

func newTestClock(at int64) *testClock {
	c := &testClock{}
	c.at.Store(at)
	return c
}

func (c *testClock) Now() int64         { return c.at.Load() }
func (c *testClock) Set(at int64)       { c.at.Store(at) }
func (c *testClock) Add(ms int64) int64 { return c.at.Add(ms) }

// MoveTo moves the clock to at unless it is already later.
func (c *testClock) MoveTo(at int64) {
	for {
		now := c.at.Load()
		if now >= at || c.at.CompareAndSwap(now, at) {
			return
		}
	}
}

// advancing is a pass's Sleep that only moves the clock by what it waits.
func (c *testClock) advancing() Sleep {
	return func(_ context.Context, ms float64, _ <-chan struct{}) { c.Add(int64(ms)) }
}

// fakeLeases is the lease store of a test's passes, as tests/support/leases.ts keeps it: the controller lease,
// whose acquisition takes latencyMS of the clock and counts refusals, and every other lease by name. Lease checks
// read the test's clock.
type fakeLeases struct {
	clock     *testClock
	latencyMS int64

	mu       sync.Mutex
	held     *store.Lease
	others   map[string]*store.Lease
	refused  int
	acquired int
	guard    store.Guard
	guarded  int
}

var _ Store = (*fakeLeases)(nil)

func newFakeLeases(clock *testClock, latencyMS int64) *fakeLeases {
	return &fakeLeases{clock: clock, latencyMS: latencyMS, others: map[string]*store.Lease{}}
}

func (l *fakeLeases) AcquireLease(_ context.Context, name, owner string, now, durationMs int64) (*store.Lease, error) {
	l.mu.Lock()
	defer l.mu.Unlock()
	if name != ControllerLease {
		held := l.others[name]
		if held != nil && held.ExpiresAt > now && held.Owner != owner {
			return nil, nil
		}
		generation := int64(1)
		if held != nil {
			generation = held.Generation + 1
		}
		lease := &store.Lease{Name: name, Owner: owner, Generation: generation, ExpiresAt: now + durationMs}
		l.others[name] = lease
		copied := *lease
		return &copied, nil
	}
	l.clock.Add(l.latencyMS)
	if l.held != nil && l.held.ExpiresAt > now && l.held.Owner != owner {
		l.refused++
		return nil, nil
	}
	l.acquired++
	generation := int64(1)
	if l.held != nil {
		generation = l.held.Generation + 1
	}
	l.held = &store.Lease{Name: name, Owner: owner, Generation: generation, ExpiresAt: now + durationMs}
	copied := *l.held
	return &copied, nil
}

func (l *fakeLeases) RenewLease(_ context.Context, lease store.Lease, now, durationMs int64) (*store.Lease, error) {
	l.mu.Lock()
	defer l.mu.Unlock()
	if lease.Name != ControllerLease {
		held := l.others[lease.Name]
		if held == nil || held.Generation != lease.Generation || held.ExpiresAt <= now {
			return nil, nil
		}
		renewed := lease
		renewed.ExpiresAt = now + durationMs
		l.others[lease.Name] = &renewed
		copied := renewed
		return &copied, nil
	}
	if l.held == nil || l.held.Generation != lease.Generation {
		return nil, nil
	}
	renewed := lease
	renewed.ExpiresAt = now + durationMs
	l.held = &renewed
	copied := renewed
	return &copied, nil
}

func (l *fakeLeases) ReleaseLease(_ context.Context, lease store.Lease) error {
	l.mu.Lock()
	defer l.mu.Unlock()
	if lease.Name != ControllerLease {
		if held := l.others[lease.Name]; held != nil && held.Generation == lease.Generation {
			released := *held
			released.ExpiresAt = 0
			l.others[lease.Name] = &released
		}
		return nil
	}
	if l.held != nil && l.held.Generation == lease.Generation {
		l.held = nil
	}
	return nil
}

func (l *fakeLeases) AssertLease(_ context.Context, lease store.Lease, _ int64) error {
	l.mu.Lock()
	defer l.mu.Unlock()
	now := l.clock.Now()
	held := l.held
	if lease.Name != ControllerLease {
		held = l.others[lease.Name]
	}
	if held == nil || held.Generation != lease.Generation || held.ExpiresAt <= now {
		return errors.New("the lease is lost")
	}
	return nil
}

func (l *fakeLeases) SetLeaseGuard(guard store.Guard) {
	l.mu.Lock()
	defer l.mu.Unlock()
	l.guard = guard
	if guard != nil {
		l.guarded++
	}
}

// controller is the controller lease while one is held.
func (l *fakeLeases) controller() *store.Lease {
	l.mu.Lock()
	defer l.mu.Unlock()
	if l.held == nil {
		return nil
	}
	copied := *l.held
	return &copied
}

// other is the lease of name while someone holds it.
func (l *fakeLeases) other(name string) *store.Lease {
	l.mu.Lock()
	defer l.mu.Unlock()
	held := l.others[name]
	if held == nil || held.ExpiresAt <= l.clock.Now() {
		return nil
	}
	copied := *held
	return &copied
}

// keep keeps the lease of name, while someone holds it, until until at least — as its holder's renewal timer does
// while a test's clock jumps ahead faster than that timer runs.
func (l *fakeLeases) keep(name string, until int64) {
	l.mu.Lock()
	defer l.mu.Unlock()
	if held := l.others[name]; held != nil && held.ExpiresAt > l.clock.Now() && held.ExpiresAt < until {
		kept := *held
		kept.ExpiresAt = until
		l.others[name] = &kept
	}
}

func (l *fakeLeases) hasGuard() bool {
	l.mu.Lock()
	defer l.mu.Unlock()
	return l.guard != nil
}

func (l *fakeLeases) counts() (acquired, refused int) {
	l.mu.Lock()
	defer l.mu.Unlock()
	return l.acquired, l.refused
}

// conductorStart is one conductor a fake started.
type conductorStart struct {
	RunID     string
	Conductor string
}

// fakeConductors are conductors as the state machine service keeps them: started by name, and running until they
// end (see tests/support/conductors.ts). A new conductor's first step comes two seconds after it was recorded.
type fakeConductors struct {
	mu       sync.Mutex
	starts   []conductorStart
	running  map[string]bool
	failing  bool
	unknown  bool
	liveHook func() (map[string]struct{}, bool, error)
}

func newFakeConductors() *fakeConductors { return &fakeConductors{running: map[string]bool{}} }

func (c *fakeConductors) FirstStepMS() int64 { return 2_000 }

func (c *fakeConductors) Start(_ context.Context, runID, conductor string) error {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.failing {
		return errors.New("the start answer was lost")
	}
	if !c.running[conductor] {
		c.starts = append(c.starts, conductorStart{RunID: runID, Conductor: conductor})
	}
	c.running[conductor] = true
	return nil
}

func (c *fakeConductors) Live(context.Context) (map[string]struct{}, bool, error) {
	c.mu.Lock()
	hook, unknown := c.liveHook, c.unknown
	live := map[string]struct{}{}
	for conductor := range c.running {
		live[conductor] = struct{}{}
	}
	c.mu.Unlock()
	if hook != nil {
		return hook()
	}
	if unknown {
		return nil, false, nil
	}
	return live, true, nil
}

// end ends a conductor's execution: it no longer runs.
func (c *fakeConductors) end(conductor string) {
	c.mu.Lock()
	defer c.mu.Unlock()
	delete(c.running, conductor)
}

func (c *fakeConductors) started() []conductorStart {
	c.mu.Lock()
	defer c.mu.Unlock()
	return slices.Clone(c.starts)
}

// fakeTracker declares what each shipped tracker declares and answers polls with pending, ticket reads with the
// tickets it has (or fetch, when set); writes and reviews are refused unless their hooks are set. Every read is
// kept with the ids it read and the clock's instant.
type fakeTracker struct {
	shipped *events.Connector
	clock   *testClock

	mu      sync.Mutex
	pending []events.IncomingEvent
	tickets map[string]*events.Ticket
	reads   []trackerRead
	polls   int
	fetch   func(objectIDs []string) ([]events.IncomingEvent, error)
	poll    func() (*events.PollResult, error)
	write   func(input events.TicketWrite) (events.TicketWriteOutcome, error)
}

// trackerRead is one read of tickets by id.
type trackerRead struct {
	At  int64
	IDs []string
}

var _ platform.EventPort = (*fakeTracker)(nil)

func newFakeTracker(t *testing.T, clock *testClock) *fakeTracker {
	t.Helper()
	shipped, err := trackers.NewConnector(providerhttp.New(nil, false))
	if err != nil {
		t.Fatal(err)
	}
	return &fakeTracker{shipped: shipped, clock: clock, tickets: map[string]*events.Ticket{}}
}

func (f *fakeTracker) Capabilities(provider string) events.Capabilities {
	return f.shipped.Capabilities(provider)
}

func (f *fakeTracker) Poll(context.Context, cstore.EventConnection, events.Credential, events.PollOptions) (*events.PollResult, error) {
	f.mu.Lock()
	f.polls++
	hook := f.poll
	pending := slices.Clone(f.pending)
	f.mu.Unlock()
	if hook != nil {
		return hook()
	}
	var cursor *string
	if len(pending) > 0 {
		revision := pending[len(pending)-1].Revision
		cursor = &revision
	}
	return &events.PollResult{Events: pending, Cursor: cursor}, nil
}

func (f *fakeTracker) FetchIssues(_ context.Context, _ cstore.EventConnection, _ events.Credential, objectIDs []string,
	_ map[string]string, _ *float64) ([]events.IncomingEvent, error) {
	f.mu.Lock()
	f.reads = append(f.reads, trackerRead{At: f.clock.Now(), IDs: slices.Clone(objectIDs)})
	hook := f.fetch
	f.mu.Unlock()
	if hook != nil {
		return hook(objectIDs)
	}
	f.mu.Lock()
	defer f.mu.Unlock()
	var out []events.IncomingEvent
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
		url := "https://github.com/team/repository/issues/" + objectID
		event.Title = "Fix guide"
		event.Body = "Fix the spelling."
		event.URL = &url
		event.Ticket = &copied
		out = append(out, event)
	}
	return out, nil
}

func (f *fakeTracker) TicketAccess(context.Context, cstore.EventConnection, events.Credential) (events.TicketAccess, error) {
	return events.TicketAccess{}, domain.NewError(domain.ProviderUnavailable)
}

func (f *fakeTracker) TicketWrite(_ context.Context, _ cstore.EventConnection, _ events.Credential, input events.TicketWrite,
	_ events.TicketTransitionSending) (events.TicketWriteOutcome, error) {
	f.mu.Lock()
	hook := f.write
	f.mu.Unlock()
	if hook != nil {
		return hook(input)
	}
	return events.TicketWriteOutcome{}, domain.NewError(domain.ProviderUnavailable)
}

func (f *fakeTracker) TicketReview(context.Context, cstore.EventConnection, events.Credential, events.TicketReviewWrite) (events.TicketReviewWriteResult, error) {
	return events.TicketReviewWriteResult{}, domain.NewError(domain.ProviderUnavailable)
}

// setTicket sets the ticket the tracker answers for objectID; nil removes it.
func (f *fakeTracker) setTicket(objectID string, ticket *events.Ticket) {
	f.mu.Lock()
	defer f.mu.Unlock()
	if ticket == nil {
		delete(f.tickets, objectID)
		return
	}
	f.tickets[objectID] = ticket
}

func (f *fakeTracker) readsSoFar() []trackerRead {
	f.mu.Lock()
	defer f.mu.Unlock()
	return slices.Clone(f.reads)
}

// sweepCall is one sweep the runner was asked for.
type sweepCall struct {
	Followed    []string
	OlderThanMS int64
}

// fakeRunner runs work as the TypeScript FixtureRunner's stepwise calls do: each call a step makes reports that it
// waits, is started as a new execution (or follows the one it attaches to), and then, unless it is a change run's
// plan or evaluation phase, waits for the gate, its step's end (ErrWorkDetached) or its cancellation before it
// answers with respond. A finished execution keeps running for a step that follows it until the gate opens.
type fakeRunner struct {
	mu         sync.Mutex
	gate       chan struct{}
	started    []string
	attached   []string
	executions map[string]any
	sweeps     []sweepCall
	glances    bool
	sweepHook  func(followed map[string]bool, olderThanMS int64, collected runtimeplatform.CollectedRounds) error
	canSweep   bool
	respond    func(ctx context.Context, input any, workID string) (*runtimeplatform.WorkResult, error)
	assess     func(ctx context.Context, input *jsjson.Object, lifecycle *runtimeplatform.Lifecycle) (*rt.RuntimeReviewResult, error)
	closed     int
}

var _ runtimeplatform.Runner = (*fakeRunner)(nil)

func newFakeRunner() *fakeRunner {
	return &fakeRunner{executions: map[string]any{}, canSweep: true}
}

// hold closes the gate: work started from now on keeps running until release.
func (r *fakeRunner) hold() {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.gate = make(chan struct{})
}

// release opens the gate.
func (r *fakeRunner) release() {
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.gate != nil {
		close(r.gate)
		r.gate = nil
	}
}

// glance makes the runner end a step that follows held work as soon as that work runs, as the real runner does once
// a status read answered so (runtimeplatform.Lifecycle.Glance), until the returned function is called. A step that
// is to leave its work running takes it, instead of following the work until its slice ends. Without it held work
// answers no status read, so the step follows it until the work or the step ends.
func (r *fakeRunner) glance() (restore func()) {
	set := func(glances bool) {
		r.mu.Lock()
		defer r.mu.Unlock()
		r.glances = glances
	}
	set(true)
	return func() { set(false) }
}

func (r *fakeRunner) Readiness(context.Context) (runtimeplatform.ToolReadiness, error) {
	return runtimeplatform.ToolReadiness{}, nil
}

func phaseOf(input any) string {
	object, ok := input.(*jsjson.Object)
	if !ok {
		return ""
	}
	phase, _ := object.String("phase")
	return phase
}

func (r *fakeRunner) Perform(ctx context.Context, input any, lifecycle *runtimeplatform.Lifecycle) (*runtimeplatform.WorkResult, error) {
	workID := ""
	if lifecycle != nil && lifecycle.Attach != "" {
		r.mu.Lock()
		_, known := r.executions[lifecycle.Attach]
		if known {
			r.attached = append(r.attached, lifecycle.Attach)
		}
		r.mu.Unlock()
		if !known {
			return nil, &runtimeplatform.InfrastructureFailure{Code: domain.NotReady}
		}
		workID = lifecycle.Attach
	} else {
		if ctx.Err() != nil {
			return nil, domain.NewError(domain.Cancelled)
		}
		if lifecycle != nil && lifecycle.Waiting != nil {
			if err := lifecycle.Waiting(ctx); err != nil {
				return nil, err
			}
		}
		if lifecycle != nil && lifecycle.Detach != nil && lifecycle.Detach.Err() != nil {
			return nil, runtimeplatform.ErrWorkDetached
		}
		id, err := platform.RandomUUID()
		if err != nil {
			return nil, err
		}
		workID = id
		if lifecycle != nil && lifecycle.Started != nil {
			if _, err := lifecycle.Started(ctx, workID); err != nil {
				return nil, err
			}
		}
		r.mu.Lock()
		r.executions[workID] = input
		r.started = append(r.started, workID)
		r.mu.Unlock()
	}
	if phase := phaseOf(input); phase != "plan" && phase != "evaluate" {
		r.mu.Lock()
		gate, glances := r.gate, r.glances
		r.mu.Unlock()
		if gate != nil {
			if glances && ctx.Err() == nil && lifecycle != nil && lifecycle.Glance && lifecycle.Detach != nil {
				return nil, runtimeplatform.ErrWorkDetached
			}
			var detach <-chan struct{}
			if lifecycle != nil && lifecycle.Detach != nil {
				detach = lifecycle.Detach.Done()
			}
			select {
			case <-gate:
			case <-detach:
				return nil, runtimeplatform.ErrWorkDetached
			case <-ctx.Done():
				r.mu.Lock()
				delete(r.executions, workID)
				r.mu.Unlock()
				return nil, domain.NewError(domain.Cancelled)
			}
		}
	}
	r.mu.Lock()
	respond := r.respond
	r.mu.Unlock()
	if respond == nil {
		return nil, &runtimeplatform.InfrastructureFailure{Code: domain.ToolUnavailable}
	}
	return respond(ctx, input, workID)
}

func (r *fakeRunner) Assess(ctx context.Context, input *jsjson.Object, lifecycle *runtimeplatform.Lifecycle) (*rt.RuntimeReviewResult, error) {
	r.mu.Lock()
	assess := r.assess
	r.mu.Unlock()
	if assess == nil {
		return nil, domain.NewError(domain.ToolUnavailable)
	}
	return assess(ctx, input, lifecycle)
}

func (r *fakeRunner) Check(context.Context, *jsjson.Object, *runtimeplatform.Lifecycle) (*rt.RuntimeCheckResult, error) {
	return nil, domain.NewError(domain.ToolUnavailable)
}

func (r *fakeRunner) Recover(_ context.Context, followed map[string]bool, _ runtimeplatform.CollectedRounds) (runtimeplatform.Recovery, error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	recovery := runtimeplatform.Recovery{Terminated: true}
	for id := range followed {
		if _, ok := r.executions[id]; ok {
			recovery.Followed = append(recovery.Followed, id)
		}
	}
	slices.Sort(recovery.Followed)
	return recovery, nil
}

func (r *fakeRunner) Sweep(_ context.Context, followed map[string]bool, olderThanMS int64, collected runtimeplatform.CollectedRounds) error {
	r.mu.Lock()
	if !r.canSweep {
		r.mu.Unlock()
		return errors.ErrUnsupported
	}
	ids := make([]string, 0, len(followed))
	for id := range followed {
		ids = append(ids, id)
	}
	slices.Sort(ids)
	r.sweeps = append(r.sweeps, sweepCall{Followed: ids, OlderThanMS: olderThanMS})
	hook := r.sweepHook
	r.mu.Unlock()
	if hook != nil {
		return hook(followed, olderThanMS, collected)
	}
	return nil
}

func (r *fakeRunner) Close() error {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.closed++
	return nil
}

func (r *fakeRunner) startedSoFar() []string {
	r.mu.Lock()
	defer r.mu.Unlock()
	return slices.Clone(r.started)
}

func (r *fakeRunner) sweepsSoFar() []sweepCall {
	r.mu.Lock()
	defer r.mu.Unlock()
	return slices.Clone(r.sweeps)
}

// sourceCall is one call a fake source provider was asked for.
type sourceCall struct {
	Operation string
	Args      []any
}

// fakeSource answers each source call with its hook for the operation (see sourceport.Port method names in
// lowerCamelCase: probe, snapshot, pull, findPull, …); an operation without one fails provider_unavailable. A
// write's authorization runs first, as a provider's does. Every call is kept.
type fakeSource struct {
	mu    sync.Mutex
	calls []sourceCall
	hooks map[string]func(args ...any) (any, error)
}

var _ sourceport.Port = (*fakeSource)(nil)

func newFakeSource() *fakeSource {
	return &fakeSource{hooks: map[string]func(args ...any) (any, error){}}
}

// on sets the answer of an operation.
func (s *fakeSource) on(operation string, answer func(args ...any) (any, error)) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.hooks[operation] = answer
}

func (s *fakeSource) operations() []string {
	s.mu.Lock()
	defer s.mu.Unlock()
	out := make([]string, len(s.calls))
	for i, call := range s.calls {
		out[i] = call.Operation
	}
	return out
}

func (s *fakeSource) call(operation string, args ...any) (any, error) {
	s.mu.Lock()
	s.calls = append(s.calls, sourceCall{Operation: operation, Args: args})
	hook := s.hooks[operation]
	s.mu.Unlock()
	if hook == nil {
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	return hook(args...)
}

func answerAs[T any](value any, err error) (T, error) {
	var zero T
	if err != nil {
		return zero, err
	}
	if value == nil {
		return zero, nil
	}
	typed, ok := value.(T)
	if !ok {
		return zero, errors.New("a fake source answer of the wrong type")
	}
	return typed, nil
}

func (s *fakeSource) Probe(_ context.Context, connection sourceport.Target, _ sourceport.Credential) (*sourceport.ProbeResult, error) {
	return answerAs[*sourceport.ProbeResult](s.call("probe", connection))
}

func (s *fakeSource) Snapshot(_ context.Context, connection cstore.SourceConnection, _ sourceport.Credential, sha string) (*rt.RuntimeSnapshot, error) {
	return answerAs[*rt.RuntimeSnapshot](s.call("snapshot", connection, sha))
}

func (s *fakeSource) Pull(_ context.Context, connection sourceport.Target, _ sourceport.Credential, remoteID string) (*cstore.RemotePull, error) {
	return answerAs[*cstore.RemotePull](s.call("pull", connection, remoteID))
}

func (s *fakeSource) FindPull(_ context.Context, connection sourceport.Target, _ sourceport.Credential, branch string) (*cstore.RemotePull, error) {
	return answerAs[*cstore.RemotePull](s.call("findPull", connection, branch))
}

func (s *fakeSource) BranchPulls(_ context.Context, connection cstore.SourceConnection, _ sourceport.Credential, branch string) ([]sourceport.BranchPull, error) {
	return answerAs[[]sourceport.BranchPull](s.call("branchPulls", connection, branch))
}

func (s *fakeSource) ReadBranch(_ context.Context, connection cstore.SourceConnection, _ sourceport.Credential, branch string) (*string, error) {
	return answerAs[*string](s.call("readBranch", connection, branch))
}

func (s *fakeSource) ContainsCommit(_ context.Context, connection cstore.SourceConnection, _ sourceport.Credential, version, commit string) (*bool, error) {
	return answerAs[*bool](s.call("containsCommit", connection, version, commit))
}

func (s *fakeSource) VerifyReviewer(_ context.Context, connection cstore.SourceConnection, _ sourceport.Credential, identity string) (*sourceport.ReviewerCheck, error) {
	return answerAs[*sourceport.ReviewerCheck](s.call("verifyReviewer", connection, identity))
}

func (s *fakeSource) Publish(ctx context.Context, connection cstore.SourceConnection, _ sourceport.Credential, input sourceport.PublishInput,
	authorize sourceport.Authorize) (*cstore.RemotePull, error) {
	if err := authorize(ctx); err != nil {
		return nil, err
	}
	return answerAs[*cstore.RemotePull](s.call("publish", connection, input))
}

func (s *fakeSource) RerunChecks(ctx context.Context, connection cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull, names []string,
	authorize sourceport.Authorize) ([]string, error) {
	if err := authorize(ctx); err != nil {
		return nil, err
	}
	return answerAs[[]string](s.call("rerunChecks", connection, pull, names))
}

func (s *fakeSource) CIFailures(_ context.Context, connection cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull, names []string) ([]sourceport.CIFailure, error) {
	return answerAs[[]sourceport.CIFailure](s.call("ciFailures", connection, pull, names))
}

func (s *fakeSource) SetTierLabel(ctx context.Context, connection cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull, tier *reviewtier.Tier,
	authorize sourceport.Authorize) error {
	if err := authorize(ctx); err != nil {
		return err
	}
	_, err := s.call("setTierLabel", connection, pull, tier)
	return err
}

func (s *fakeSource) UpsertTierComment(ctx context.Context, connection cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull, commentID *string, body string,
	authorize sourceport.Authorize) (string, error) {
	if err := authorize(ctx); err != nil {
		return "", err
	}
	return answerAs[string](s.call("upsertTierComment", connection, pull, commentID, body))
}

func (s *fakeSource) ReviewState(_ context.Context, connection cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull, miloHeads []string) (*sourceport.PullReviewState, error) {
	return answerAs[*sourceport.PullReviewState](s.call("reviewState", connection, pull, miloHeads))
}

func (s *fakeSource) RequestReview(ctx context.Context, connection cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull, request sourceport.ReviewRequest,
	authorize sourceport.Authorize) error {
	if err := authorize(ctx); err != nil {
		return err
	}
	_, err := s.call("requestReview", connection, pull, request)
	return err
}

func (s *fakeSource) WithdrawReview(ctx context.Context, connection cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull, identities []string,
	authorize sourceport.Authorize) error {
	if err := authorize(ctx); err != nil {
		return err
	}
	_, err := s.call("withdrawReview", connection, pull, identities)
	return err
}

func (s *fakeSource) TierComment(_ context.Context, connection cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull) (*sourceport.TierComment, error) {
	return answerAs[*sourceport.TierComment](s.call("tierComment", connection, pull))
}

func (s *fakeSource) Merge(ctx context.Context, connection cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull, requiredCI []string,
	authorize sourceport.Authorize) error {
	if err := authorize(ctx); err != nil {
		return err
	}
	_, err := s.call("merge", connection, pull, requiredCI)
	return err
}

func (s *fakeSource) CancelMerge(ctx context.Context, connection cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull,
	authorize sourceport.Authorize) error {
	if err := authorize(ctx); err != nil {
		return err
	}
	_, err := s.call("cancelMerge", connection, pull)
	return err
}

// recordingTelemetry is an exporting telemetry port that keeps what it was given and counts its flushes.
type recordingTelemetry struct {
	mu      sync.Mutex
	batches []telemetry.Batch
	flushes int
	flush   func()
}

var _ telemetry.Port = (*recordingTelemetry)(nil)

func (r *recordingTelemetry) Enabled() bool  { return true }
func (r *recordingTelemetry) Region() string { return "ap-northeast-1" }
func (r *recordingTelemetry) Flush() {
	r.mu.Lock()
	r.flushes++
	hook := r.flush
	r.mu.Unlock()
	if hook != nil {
		hook()
	}
}
func (r *recordingTelemetry) Query(context.Context, string) telemetry.Value {
	return telemetry.Value{Reason: "recording"}
}

func (r *recordingTelemetry) Emit(batch telemetry.Batch) {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.batches = append(r.batches, batch)
}

// points are the emitted points of the name, in order.
func (r *recordingTelemetry) points(name string) []telemetry.Point {
	r.mu.Lock()
	defer r.mu.Unlock()
	var points []telemetry.Point
	for _, batch := range r.batches {
		for _, point := range batch.Points {
			if point.Name == name {
				points = append(points, point)
			}
		}
	}
	return points
}

// worldOptions tune a world; zero values take the defaults.
type worldOptions struct {
	// Now is the clock's first instant; the system clock's when zero.
	Now int64
	// Concurrency is the installation's concurrency; 2 when zero, as the TypeScript fixture's.
	Concurrency int
	// LatencyMS is how long acquiring the controller lease takes of the clock.
	LatencyMS int64
	// Telemetry exports to a recording port when set; nothing is exported otherwise.
	Telemetry bool
	// Guard is the context's control guard, the leased controller's admission check; none when nil.
	Guard func(ctx context.Context) error
	// Configure changes the dependencies before the context is made.
	Configure func(d *platform.Dependencies)
}

// world is the composed services over a store of the test's own, with the test clock and fake ports.
type world struct {
	t          *testing.T
	database   *apitest.Database
	store      *store.Store
	clock      *testClock
	leases     *fakeLeases
	conductors *fakeConductors
	tracker    *fakeTracker
	runner     *fakeRunner
	source     *fakeSource
	telemetry  *recordingTelemetry
	services   *services.Services
	// runs and passTelemetry stand in for the runs service and the factory telemetry in the world's passes when
	// set: a test wraps the services' to observe or delay their calls.
	runs          passRuns
	passTelemetry passTelemetry
	// landing stands in for the passes' real-time wait for what lands at once when set (see landedAll).
	landing landing
	// dependencies are the ports the services were composed with, for another process over the same world.
	dependencies platform.Dependencies
}

// newWorld composes the services over an empty store of the test's own; seed it with a recorded state (see
// recorded_test.go) or with put. Without a reachable local DynamoDB the test is skipped.
func newWorld(t *testing.T, options worldOptions) *world {
	t.Helper()
	ownGoroutines(t)
	database := apitest.NewDatabase(t)
	s := database.Store()
	now := options.Now
	if now == 0 {
		now = time.Now().UnixMilli()
	}
	concurrency := options.Concurrency
	if concurrency == 0 {
		concurrency = 2
	}
	clock := newTestClock(now)
	w := &world{t: t, database: database, store: s, clock: clock, leases: newFakeLeases(clock, options.LatencyMS),
		conductors: newFakeConductors(), tracker: newFakeTracker(t, clock), runner: newFakeRunner(), source: newFakeSource()}
	dependencies := platform.Dependencies{Store: s, Source: w.source, Events: w.tracker, Runner: w.runner,
		Origins: []string{"https://api.github.com", "https://codecommit.ap-northeast-1.amazonaws.com"}, Concurrency: concurrency,
		Now: clock.Now, ControlGuard: options.Guard}
	if options.Telemetry {
		w.telemetry = &recordingTelemetry{}
		dependencies.Telemetry = w.telemetry
	}
	if options.Configure != nil {
		options.Configure(&dependencies)
	}
	w.dependencies = dependencies
	w.services = w.compose()
	t.Cleanup(func() { w.runner.release() })
	return w
}

// compose is the services of one process over the world's store and ports; each holds its own process state.
func (w *world) compose() *services.Services {
	w.t.Helper()
	c, err := services.NewContext(w.dependencies)
	if err != nil {
		w.t.Fatal(err)
	}
	composed, err := services.New(c)
	if err != nil {
		w.t.Fatal(err)
	}
	w.t.Cleanup(func() {
		_ = composed.Close(context.Background())
		forget(composed)
	})
	return composed
}

// app is the application a pass runs on: the world's lease store and services.
func (w *world) app() Application {
	return Application{Store: w.leases, Services: w.services, runs: w.runs, telemetry: w.passTelemetry, landing: w.landing}
}

// landedAll is a landing that waits until everything a pass started beside its ticks that answers at once has
// landed — the fake ports answer at once, but the store writes what they answered in real time, which no window
// bounds — so the pass decides on what landed, as the TypeScript pass does once its event loop's turn has run.
// Work that never lands fails the test.
func landedAll(t *testing.T) landing {
	return func(signal func() <-chan struct{}, landed func() bool) {
		deadline := time.NewTimer(10 * time.Second)
		defer deadline.Stop()
		for {
			// The signal is taken before landed is asked, so a landing between the two still ends the wait.
			ch := signal()
			if landed() {
				return
			}
			select {
			case <-ch:
			case <-deadline.C:
				t.Error("what the pass started beside its ticks did not land")
				return
			}
		}
	}
}

// rewireLoop replaces the services' control loop with one over the loop services as change leaves them: a test
// wraps a service the loop drives to observe or hold its calls.
func (w *world) rewireLoop(change func(services *controlhandler.LoopServices)) {
	loop := w.services.LoopServices
	change(&loop)
	w.services.LoopServices = loop
	w.services.Loop = controlhandler.NewLoop(w.services.Ctx, loop)
}

// pass runs a pass on the world's clock, which its sleeps move, without waiting for telemetry; options it is
// given are kept.
func (w *world) pass(options PassOptions) (Answer, error) {
	w.t.Helper()
	if options.Now == nil {
		options.Now = w.clock.Now
	}
	if options.Sleep == nil {
		options.Sleep = w.clock.advancing()
	}
	if options.TelemetryWait == nil {
		options.TelemetryWait = Wait(0)
	}
	return DispatchPass(context.Background(), w.app(), w.conductors, options)
}

// put writes a record of the kind at its next revision (0 for a new one).
func (w *world) put(kind store.Kind, record *jsjson.Object) *jsjson.Object {
	w.t.Helper()
	revision, _ := record.Number("revision")
	var stored json.RawMessage
	if err := w.store.Atomic(context.Background(), func(ctx context.Context) error {
		var err error
		stored, err = w.store.Put(ctx, kind, jsjson.MustStringify(record), int64(revision))
		return err
	}); err != nil {
		w.t.Fatal(err)
	}
	return parsedObject(w.t, stored)
}

// record is the stored record of the kind and id as a JSON object; nil when there is none.
func (w *world) record(kind store.Kind, id string) *jsjson.Object {
	w.t.Helper()
	raw, err := w.store.Get(context.Background(), kind, id)
	if err != nil {
		w.t.Fatal(err)
	}
	if raw == nil {
		return nil
	}
	return parsedObject(w.t, raw)
}

// edit changes the stored record of the kind and id.
func (w *world) edit(kind store.Kind, id string, change func(record *jsjson.Object)) *jsjson.Object {
	w.t.Helper()
	record := w.record(kind, id)
	if record == nil {
		w.t.Fatalf("no %s %s to edit", kind, id)
	}
	change(record)
	return w.put(kind, record)
}

// list is every stored record of the kind.
func (w *world) list(kind store.Kind) []*jsjson.Object {
	w.t.Helper()
	raws, err := w.store.List(context.Background(), kind, nil)
	if err != nil {
		w.t.Fatal(err)
	}
	out := make([]*jsjson.Object, len(raws))
	for i, raw := range raws {
		out[i] = parsedObject(w.t, raw)
	}
	return out
}

// run is the stored run of the id.
func (w *world) run(id string) *cstore.RunsClass {
	w.t.Helper()
	return decodedAs[cstore.RunsClass](w.t, "runs", w.record("runs", id))
}

// user is the stored user of the id.
func (w *world) user(id string) *cstore.User {
	w.t.Helper()
	return decodedAs[cstore.User](w.t, "users", w.record("users", id))
}

func parsedObject(t *testing.T, raw []byte) *jsjson.Object {
	t.Helper()
	value, err := jsjson.ParseBytes(raw)
	if err != nil {
		t.Fatal(err)
	}
	object, ok := value.(*jsjson.Object)
	if !ok {
		t.Fatalf("%s is not a JSON object", raw)
	}
	return object
}

func decodedAs[T any](t *testing.T, kind string, value *jsjson.Object) *T {
	t.Helper()
	if value == nil {
		t.Fatalf("no %s record", kind)
	}
	var out T
	if err := cstore.Decode(kind, jsjson.MustStringify(value), &out); err != nil {
		t.Fatal(err)
	}
	return &out
}

// member is the value at the path of keys in a JSON value; nil when there is none.
func member(value any, path ...string) any {
	for _, key := range path {
		object, ok := value.(*jsjson.Object)
		if !ok {
			return nil
		}
		value, _ = object.Get(key)
	}
	return value
}

// textAt is the string at the path; "" when there is none.
func textAt(value any, path ...string) string {
	text, _ := member(value, path...).(string)
	return text
}

func asJSON(value any) string { return string(jsjson.MustStringify(value)) }

// errorCode is the public failure's code of err; "" for none or another failure.
func errorCode(err error) domain.Code {
	var public *domain.Error
	if errors.As(err, &public) {
		return public.Code
	}
	return ""
}

// eventually waits up to a few seconds of real time for condition, failing the test otherwise.
func eventually(t *testing.T, what string, condition func() bool) {
	t.Helper()
	deadline := time.Now().Add(5 * time.Second)
	for !condition() {
		if time.Now().After(deadline) {
			t.Fatalf("timed out waiting for %s", what)
		}
		time.Sleep(5 * time.Millisecond)
	}
}

// forget drops the ticks scheduled on the services, as a process that ends drops them; the next pass on them
// ticks every project at once.
func forget(s *services.Services) {
	projectTicks.mu.Lock()
	defer projectTicks.mu.Unlock()
	delete(projectTicks.ticks, s)
}
