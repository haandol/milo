package controlhandler

import (
	"context"
	"errors"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/haandol/milo/server/internal/api/apitest"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/store"
)

// fakeStore keeps one lease as the TypeScript fixture does: an acquisition takes the next generation unless
// another owner holds it unexpired, and renewal and checks need the current generation unexpired.
type fakeStore struct {
	mu        sync.Mutex
	lease     *store.Lease
	guards    []store.Guard
	stops     int
	acquired  []string
	renewals  int
	releases  int
	acquire   func(name, owner string, now, duration int64) (*store.Lease, error)
	renewNext *store.Lease
	renewOnce bool
}

func (s *fakeStore) SetLeaseGuard(guard store.Guard) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.guards = append(s.guards, guard)
}

func (s *fakeStore) StopAdmission() {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.stops++
}

func (s *fakeStore) AcquireLease(_ context.Context, name, owner string, now, duration int64) (*store.Lease, error) {
	s.mu.Lock()
	s.acquired = append(s.acquired, owner)
	if replace := s.acquire; replace != nil {
		s.acquire = nil
		s.mu.Unlock()
		return replace(name, owner, now, duration)
	}
	defer s.mu.Unlock()
	if s.lease != nil && s.lease.ExpiresAt > now && s.lease.Owner != owner {
		return nil, nil
	}
	generation := int64(1)
	if s.lease != nil {
		generation = s.lease.Generation + 1
	}
	s.lease = &store.Lease{Name: name, Owner: owner, ExpiresAt: now + duration, Generation: generation}
	copied := *s.lease
	return &copied, nil
}

func (s *fakeStore) RenewLease(_ context.Context, lease store.Lease, now, duration int64) (*store.Lease, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.renewals++
	if s.renewOnce {
		s.renewOnce = false
		return s.renewNext, nil
	}
	if s.lease == nil || lease.Generation != s.lease.Generation || s.lease.ExpiresAt <= now {
		return nil, nil
	}
	lease.ExpiresAt = now + duration
	s.lease = &lease
	copied := lease
	return &copied, nil
}

func (s *fakeStore) ReleaseLease(_ context.Context, lease store.Lease) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.releases++
	if s.lease != nil && s.lease.Generation == lease.Generation {
		s.lease = nil
	}
	return nil
}

func (s *fakeStore) AssertLease(_ context.Context, lease store.Lease, now int64) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.lease == nil || lease.Generation != s.lease.Generation || s.lease.ExpiresAt <= now {
		return errors.New("fenced")
	}
	return nil
}

func (s *fakeStore) count(of *int) int {
	s.mu.Lock()
	defer s.mu.Unlock()
	return *of
}

// guard is the guard the controller installed last.
func (s *fakeStore) guard() store.Guard {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.guards[len(s.guards)-1]
}

// fakeWork counts its calls; each call waits for its gate when one is set.
type fakeWork struct {
	recovers, ticks, stops, closes  atomic.Int32
	recoverGate, tickGate, stopGate chan struct{}
	tickErr                         atomic.Pointer[error]
}

func wait(gate chan struct{}) {
	if gate != nil {
		<-gate
	}
}

func (w *fakeWork) Recover(context.Context) error {
	w.recovers.Add(1)
	wait(w.recoverGate)
	return nil
}

func (w *fakeWork) Tick(context.Context) error {
	w.ticks.Add(1)
	wait(w.tickGate)
	if err := w.tickErr.Load(); err != nil {
		return *err
	}
	return nil
}

func (w *fakeWork) Stop(context.Context) error {
	w.stops.Add(1)
	wait(w.stopGate)
	return nil
}

func (w *fakeWork) Close(context.Context) error {
	w.closes.Add(1)
	return nil
}

// quiet keeps the timers out of a test's counts.
var quiet = Options{TickMS: 3_600_000, RenewMS: 3_600_000}

// eventually waits up to five seconds for the condition.
func eventually(t *testing.T, condition func() bool) {
	t.Helper()
	for deadline := time.Now().Add(5 * time.Second); !condition(); {
		if time.Now().After(deadline) {
			t.Fatal("condition not reached")
		}
		time.Sleep(time.Millisecond)
	}
}

func notReady(err error) bool {
	var public *domain.Error
	return errors.As(err, &public) && public.Code == domain.NotReady
}

// joins makes the controller report each caller that joins an operation in flight.
func joins(c *WorkerController) *atomic.Int32 {
	var count atomic.Int32
	c.joined = func() { count.Add(1) }
	return &count
}

func TestOwnersAreMadeOnWakeAndOneControllerRuns(t *testing.T) {
	var made atomic.Int32
	original := newOwner
	newOwner = func() (string, error) {
		made.Add(1)
		return original()
	}
	t.Cleanup(func() { newOwner = original })
	s, work := &fakeStore{}, &fakeWork{}
	first := NewWorkerController(s, work, quiet)
	second := NewWorkerController(s, work, quiet)
	if made.Load() != 0 {
		t.Fatal("an owner was made before a wake")
	}
	defer func() {
		first.Close()
		second.Close()
	}()
	if got := first.Wake(); got != Running {
		t.Fatalf("first: %s", got)
	}
	if got := second.Wake(); got != Standby {
		t.Fatalf("second: %s", got)
	}
	if made.Load() != 2 {
		t.Fatalf("owners made: %d", made.Load())
	}
	owners := map[string]bool{}
	for _, owner := range s.acquired {
		owners[owner] = true
	}
	if len(owners) != 2 {
		t.Fatalf("owners: %v", s.acquired)
	}
	if work.recovers.Load() != 1 {
		t.Fatalf("recoveries: %d", work.recovers.Load())
	}
}

func TestConcurrentWakesRecoverOnceBeforeAdmittingWork(t *testing.T) {
	s, work := &fakeStore{}, &fakeWork{recoverGate: make(chan struct{})}
	c := NewWorkerController(s, work, quiet)
	joined := joins(c)
	answers := make(chan Status, 2)
	go func() { answers <- c.Wake() }()
	eventually(t, func() bool { return work.recovers.Load() == 1 })
	go func() { answers <- c.Wake() }()
	eventually(t, func() bool { return joined.Load() == 1 })
	if work.ticks.Load() != 0 {
		t.Fatal("work ticked before recovery")
	}
	close(work.recoverGate)
	for range 2 {
		if got := <-answers; got != Running {
			t.Fatalf("wake: %s", got)
		}
	}
	c.Tick()
	if len(s.acquired) != 1 || work.recovers.Load() != 1 {
		t.Fatalf("acquisitions %d, recoveries %d", len(s.acquired), work.recovers.Load())
	}
	c.Close()
	if got := s.count(&s.releases); got != 1 {
		t.Fatalf("releases: %d", got)
	}
}

func TestLostRenewalDrainsOnceAndStaysStopped(t *testing.T) {
	s, work := &fakeStore{}, &fakeWork{}
	c := NewWorkerController(s, work, quiet)
	c.Wake()
	s.mu.Lock()
	s.renewOnce = true
	s.mu.Unlock()
	c.Heartbeat()
	c.Close()
	if s.count(&s.stops) != 1 || work.stops.Load() != 1 || work.closes.Load() != 1 {
		t.Fatalf("admission stops %d, work stops %d, closes %d", s.stops, work.stops.Load(), work.closes.Load())
	}
	if c.Healthy() {
		t.Fatal("healthy after a lost renewal")
	}
	if got := c.Wake(); got != Stopped {
		t.Fatalf("wake: %s", got)
	}
	for _, guard := range s.guards {
		if guard == nil {
			t.Fatal("the guard was removed")
		}
	}
	if err := s.guard()(t.Context()); !notReady(err) {
		t.Fatalf("guard: %v", err)
	}
}

func TestTicksNeverOverlapAndFailuresStopTheController(t *testing.T) {
	s, work := &fakeStore{}, &fakeWork{tickGate: make(chan struct{})}
	c := NewWorkerController(s, work, quiet)
	joined := joins(c)
	c.Wake()
	// The wake's own tick is in flight; both calls join it.
	eventually(t, func() bool { return work.ticks.Load() == 1 })
	var group sync.WaitGroup
	group.Go(c.Tick)
	group.Go(c.Tick)
	eventually(t, func() bool { return joined.Load() == 2 })
	if work.ticks.Load() != 1 {
		t.Fatalf("ticks: %d", work.ticks.Load())
	}
	close(work.tickGate)
	group.Wait()
	if work.ticks.Load() != 1 {
		t.Fatalf("ticks: %d", work.ticks.Load())
	}
	failure := errors.New("database unavailable")
	work.tickErr.Store(&failure)
	c.Tick()
	c.Close()
	if c.Healthy() {
		t.Fatal("healthy after a failed tick")
	}
}

func TestAcquisitionAfterStopIsReleasedWithoutWork(t *testing.T) {
	s, work := &fakeStore{}, &fakeWork{}
	acquisition := make(chan *store.Lease)
	s.acquire = func(string, string, int64, int64) (*store.Lease, error) { return <-acquisition, nil }
	c := NewWorkerController(s, work, quiet)
	waking := make(chan Status, 1)
	go func() { waking <- c.Wake() }()
	eventually(t, func() bool { return len(acquired(s)) == 1 })
	closing := make(chan struct{})
	go func() {
		c.Close()
		close(closing)
	}()
	eventually(t, func() bool { return c.Status() == Stopped })
	acquisition <- &store.Lease{Name: LeaseName, Owner: "late", Generation: 1, ExpiresAt: time.Now().UnixMilli() + 60_000}
	if got := <-waking; got != Stopped {
		t.Fatalf("wake: %s", got)
	}
	<-closing
	if got := s.count(&s.releases); got != 1 {
		t.Fatalf("releases: %d", got)
	}
	if work.recovers.Load() != 0 || work.ticks.Load() != 0 {
		t.Fatalf("recoveries %d, ticks %d", work.recovers.Load(), work.ticks.Load())
	}
}

func acquired(s *fakeStore) []string {
	s.mu.Lock()
	defer s.mu.Unlock()
	return append([]string(nil), s.acquired...)
}

func TestShutdownIsBoundedAndFencesUnfinishedWork(t *testing.T) {
	if DefaultShutdownMS != 30_000 {
		t.Fatalf("default shutdown bound: %d", DefaultShutdownMS)
	}
	const bound = 100
	s, work := &fakeStore{}, &fakeWork{stopGate: make(chan struct{})}
	defer close(work.stopGate)
	options := quiet
	options.ShutdownMS = bound
	c := NewWorkerController(s, work, options)
	c.Wake()
	began := time.Now()
	c.Close()
	elapsed := time.Since(began)
	if elapsed < bound*time.Millisecond || elapsed > 5*time.Second {
		t.Fatalf("shutdown took %s", elapsed)
	}
	if c.Status() != Stopped {
		t.Fatalf("status: %s", c.Status())
	}
	if err := s.guard()(t.Context()); !notReady(err) {
		t.Fatalf("guard: %v", err)
	}
}

func TestControllersShareTheDurableLease(t *testing.T) {
	database := apitest.NewDatabase(t)
	first, second := database.Store(), database.Store()
	a := NewWorkerController(first, &fakeWork{}, quiet)
	b := NewWorkerController(second, &fakeWork{}, quiet)
	defer b.Close()
	if got := a.Wake(); got != Running {
		t.Fatalf("first: %s", got)
	}
	if got := b.Wake(); got != Standby {
		t.Fatalf("second: %s", got)
	}
	if err := first.AssertControl(t.Context()); err != nil {
		t.Fatalf("running controller refused: %v", err)
	}
	if err := second.AssertControl(t.Context()); !notReady(err) {
		t.Fatalf("standby controller admitted: %v", err)
	}
	a.Close()
	if err := first.AssertControl(t.Context()); !notReady(err) {
		t.Fatalf("closed controller admitted: %v", err)
	}
	if a.Status() != Stopped {
		t.Fatalf("status after close: %s", a.Status())
	}
	// The released lease lets the standby controller take over.
	if got := b.Wake(); got != Running {
		t.Fatalf("second after release: %s", got)
	}
	if err := second.AssertControl(t.Context()); err != nil {
		t.Fatalf("taken-over controller refused: %v", err)
	}
}
