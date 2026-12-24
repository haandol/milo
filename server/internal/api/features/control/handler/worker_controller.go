// Package controlhandler holds the control feature's services: the resident worker's controller, which owns the
// installation's durable controller lease and admits background work only while it holds it.
package controlhandler

import (
	"context"
	"fmt"
	"sync"
	"time"

	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/store"
)

// ControllerStore is the part of the canonical store a controller uses: the durable controller lease, the guard
// every guarded transaction checks, and the switch that stops admission.
type ControllerStore interface {
	AcquireLease(ctx context.Context, name, owner string, now, durationMs int64) (*store.Lease, error)
	RenewLease(ctx context.Context, lease store.Lease, now, durationMs int64) (*store.Lease, error)
	ReleaseLease(ctx context.Context, lease store.Lease) error
	AssertLease(ctx context.Context, lease store.Lease, now int64) error
	SetLeaseGuard(guard store.Guard)
	StopAdmission()
}

var _ ControllerStore = (*store.Store)(nil)

// ControllerWork is the background work a controller runs while it holds the lease: recovery once before any
// admission, a periodic tick, and the stop and close of shutdown.
type ControllerWork interface {
	Recover(ctx context.Context) error
	Tick(ctx context.Context) error
	Stop(ctx context.Context) error
	Close(ctx context.Context) error
}

// Status is what a controller is doing: running under its lease, standing by without one, or stopped for good.
type Status string

// The statuses.
const (
	Running Status = "running"
	Standby Status = "standby"
	Stopped Status = "stopped"
)

// The name of the lease and the defaults of Options, in milliseconds.
const (
	LeaseName         = "controller"
	DefaultLeaseMS    = 60_000
	DefaultTickMS     = 1_000
	DefaultRenewMS    = 10_000
	DefaultShutdownMS = 30_000
)

// Options tune a controller; zero values take the defaults.
type Options struct {
	// Now is the clock in milliseconds since the epoch; the system clock when nil.
	Now func() int64
	// Owner is the lease owner; a fresh UUID made on the first wake when empty.
	Owner string
	// LeaseMS is how long each acquisition or renewal holds the lease.
	LeaseMS int64
	// TickMS is how often the work ticks while the controller runs.
	TickMS int64
	// RenewMS is how often the lease is renewed while the controller holds it.
	RenewMS int64
	// ShutdownMS bounds the drain on close, and the lease release after it.
	ShutdownMS int64
}

// newOwner makes a lease owner; tests count its calls.
var newOwner = platform.RandomUUID

// flight is one in-flight operation that concurrent callers share: done closes once value is set.
type flight[T any] struct {
	done  chan struct{}
	value T
}

func newFlight[T any]() *flight[T] { return &flight[T]{done: make(chan struct{})} }

// WorkerController owns the durable controller lease for a resident worker. A wake is idempotent, and only a
// current durable lease permits admission or a canonical write: the guard it installs on the store at
// construction refuses every guarded transaction (not_ready) while it holds no lease, and checks the lease
// against the store otherwise. The guard stays installed through draining and the lease release, so late work
// never becomes unguarded. Any failure of acquisition, recovery, a tick or a renewal stops the controller for
// good; a stopped controller never runs again.
//
// The lease, recovery, ticks and shutdown run on a background context of the controller's own, never on a
// caller's: a wake, tick or heartbeat that callers share must not end because one of them went away. A drain
// that reaches its deadline leaves unfinished work running behind the guard, which refuses it once the lease is
// gone.
type WorkerController struct {
	store ControllerStore
	work  ControllerWork
	now   func() int64
	base  context.Context

	leaseMS, tickMS, renewMS, shutdownMS int64

	mu        sync.Mutex
	lease     *store.Lease
	owner     string
	starting  *flight[Status]
	ticking   *flight[struct{}]
	renewing  *flight[struct{}]
	closing   chan struct{}
	stopped   bool
	failed    bool
	tickStop  chan struct{}
	renewStop chan struct{}

	// joined is called when a caller joins an operation already in flight; tests observe it.
	joined func()
}

// NewWorkerController makes a standby controller over the store and installs its lease guard; nothing is
// acquired before the first wake.
func NewWorkerController(s ControllerStore, work ControllerWork, options Options) *WorkerController {
	c := &WorkerController{
		store: s, work: work, now: options.Now, base: context.Background(), owner: options.Owner,
		leaseMS: or(options.LeaseMS, DefaultLeaseMS), tickMS: or(options.TickMS, DefaultTickMS),
		renewMS: or(options.RenewMS, DefaultRenewMS), shutdownMS: or(options.ShutdownMS, DefaultShutdownMS),
	}
	if c.now == nil {
		c.now = func() int64 { return time.Now().UnixMilli() }
	}
	s.SetLeaseGuard(c.guard)
	return c
}

func or(value, fallback int64) int64 {
	if value > 0 {
		return value
	}
	return fallback
}

// guard admits a guarded transaction only under the current lease.
func (c *WorkerController) guard(ctx context.Context) error {
	c.mu.Lock()
	lease := c.lease
	c.mu.Unlock()
	if lease == nil {
		return domain.NewError(domain.NotReady)
	}
	return c.store.AssertLease(ctx, *lease, c.now())
}

// Status is stopped once the controller stopped, running while it holds the lease, and standby otherwise.
func (c *WorkerController) Status() Status {
	c.mu.Lock()
	defer c.mu.Unlock()
	switch {
	case c.stopped:
		return Stopped
	case c.lease != nil:
		return Running
	}
	return Standby
}

// Healthy reports whether the controller neither failed nor stopped.
func (c *WorkerController) Healthy() bool {
	c.mu.Lock()
	defer c.mu.Unlock()
	return !c.failed && !c.stopped
}

func (c *WorkerController) join() {
	if c.joined != nil {
		c.joined()
	}
}

// Wake starts the controller: it acquires the lease, recovers the work and then ticks it, answering running,
// or standby while another owner holds the lease. Concurrent wakes share one start; a running controller
// answers running at once and a stopped one stopped. The answer never waits for the first tick.
func (c *WorkerController) Wake() Status {
	c.mu.Lock()
	if c.stopped {
		c.mu.Unlock()
		return Stopped
	}
	if f := c.starting; f != nil {
		c.mu.Unlock()
		c.join()
		<-f.done
		return f.value
	}
	if c.lease != nil {
		c.mu.Unlock()
		return Running
	}
	f := newFlight[Status]()
	c.starting = f
	c.mu.Unlock()
	go func() {
		value := c.start()
		c.mu.Lock()
		c.starting = nil
		f.value = value
		c.mu.Unlock()
		close(f.done)
	}()
	<-f.done
	return f.value
}

// safely runs operation, answering a panic as an error.
func safely(operation func() error) (err error) {
	defer func() {
		if recovered := recover(); recovered != nil {
			err = fmt.Errorf("controller work panicked: %v", recovered)
		}
	}()
	return operation()
}

func (c *WorkerController) start() Status {
	var status Status
	err := safely(func() error {
		var err error
		status, err = c.acquire()
		return err
	})
	if err != nil {
		c.fail()
		return Stopped
	}
	return status
}

func (c *WorkerController) acquire() (Status, error) {
	c.mu.Lock()
	// Ownership starts only on a real wake, never at construction.
	if c.owner == "" {
		owner, err := newOwner()
		if err != nil {
			c.mu.Unlock()
			return "", err
		}
		c.owner = owner
	}
	owner := c.owner
	c.mu.Unlock()
	acquired, err := c.store.AcquireLease(c.base, LeaseName, owner, c.now(), c.leaseMS)
	if err != nil {
		return "", err
	}
	c.mu.Lock()
	if acquired == nil {
		defer c.mu.Unlock()
		if c.stopped {
			return Stopped, nil
		}
		return Standby, nil
	}
	if c.stopped {
		c.mu.Unlock()
		return Stopped, c.store.ReleaseLease(c.base, *acquired)
	}
	c.lease = acquired
	c.renewStop = c.every(c.renewMS, func() { c.Heartbeat() })
	c.mu.Unlock()
	if err := c.work.Recover(c.base); err != nil {
		return "", err
	}
	c.mu.Lock()
	if c.stopped {
		c.mu.Unlock()
		return Stopped, nil
	}
	c.tickStop = c.every(c.tickMS, func() { c.Tick() })
	c.mu.Unlock()
	// Recovery precedes all new admission, but a wake never waits on the work's first tick.
	go c.Tick()
	return Running, nil
}

// every calls run each periodMS until the returned channel closes; a call still running delays the next.
func (c *WorkerController) every(periodMS int64, run func()) chan struct{} {
	stop := make(chan struct{})
	ticker := time.NewTicker(time.Duration(periodMS) * time.Millisecond)
	go func() {
		defer ticker.Stop()
		for {
			select {
			case <-stop:
				return
			case <-ticker.C:
				run()
			}
		}
	}()
	return stop
}

// Tick checks the lease and then ticks the work, while the controller runs. Ticks never overlap: a call while
// one is in flight waits for that one. A failure stops the controller.
func (c *WorkerController) Tick() {
	c.mu.Lock()
	if c.stopped || c.lease == nil {
		c.mu.Unlock()
		return
	}
	if f := c.ticking; f != nil {
		c.mu.Unlock()
		c.join()
		<-f.done
		return
	}
	f := newFlight[struct{}]()
	c.ticking = f
	lease := *c.lease
	c.mu.Unlock()
	go func() {
		err := safely(func() error {
			if err := c.store.AssertLease(c.base, lease, c.now()); err != nil {
				return err
			}
			c.mu.Lock()
			stopped := c.stopped
			c.mu.Unlock()
			if stopped {
				return nil
			}
			return c.work.Tick(c.base)
		})
		if err != nil {
			c.fail()
		}
		c.mu.Lock()
		c.ticking = nil
		c.mu.Unlock()
		close(f.done)
	}()
	<-f.done
}

// Heartbeat renews the lease while the controller runs; concurrent calls share one renewal. A lost lease or a
// failed renewal stops the controller.
func (c *WorkerController) Heartbeat() {
	c.mu.Lock()
	if c.stopped || c.lease == nil {
		c.mu.Unlock()
		return
	}
	if f := c.renewing; f != nil {
		c.mu.Unlock()
		c.join()
		<-f.done
		return
	}
	f := newFlight[struct{}]()
	c.renewing = f
	lease := *c.lease
	c.mu.Unlock()
	go func() {
		err := safely(func() error {
			next, err := c.store.RenewLease(c.base, lease, c.now(), c.leaseMS)
			if err != nil {
				return err
			}
			if next == nil {
				return domain.NewError(domain.NotReady)
			}
			c.mu.Lock()
			c.lease = next
			c.mu.Unlock()
			return nil
		})
		if err != nil {
			c.fail()
		}
		c.mu.Lock()
		c.renewing = nil
		c.mu.Unlock()
		close(f.done)
	}()
	<-f.done
}

// fail marks the controller failed and starts closing it without waiting for the drain.
func (c *WorkerController) fail() {
	c.mu.Lock()
	c.failed = true
	c.mu.Unlock()
	c.beginClose()
}

// Close stops the controller for good and waits for its drain; every call shares the one drain. Admission
// stops at once and the timers end; then the work's stop and close run together, followed by the tick,
// renewal and start still in flight, all within the shutdown bound; the lease is then forgotten, so the guard
// refuses from here on, and released within what is left of the same bound, ignoring a failed release.
func (c *WorkerController) Close() {
	<-c.beginClose()
}

func (c *WorkerController) beginClose() chan struct{} {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.closing != nil {
		return c.closing
	}
	c.stopped = true
	c.store.StopAdmission()
	for _, stop := range []chan struct{}{c.tickStop, c.renewStop} {
		if stop != nil {
			close(stop)
		}
	}
	c.tickStop, c.renewStop = nil, nil
	c.closing = make(chan struct{})
	go c.drain(c.closing)
	return c.closing
}

func (c *WorkerController) drain(done chan struct{}) {
	defer close(done)
	expired := make(chan struct{})
	deadline := time.AfterFunc(time.Duration(c.shutdownMS)*time.Millisecond, func() { close(expired) })
	defer deadline.Stop()
	settled := make(chan struct{})
	go func() {
		defer close(settled)
		var group sync.WaitGroup
		for _, operation := range []func(context.Context) error{c.work.Stop, c.work.Close} {
			group.Go(func() { _ = safely(func() error { return operation(c.base) }) })
		}
		group.Wait()
		c.mu.Lock()
		var pending []chan struct{}
		if c.ticking != nil {
			pending = append(pending, c.ticking.done)
		}
		if c.renewing != nil {
			pending = append(pending, c.renewing.done)
		}
		if c.starting != nil {
			pending = append(pending, c.starting.done)
		}
		c.mu.Unlock()
		for _, wait := range pending {
			<-wait
		}
	}()
	select {
	case <-settled:
	case <-expired:
	}
	c.mu.Lock()
	lease := c.lease
	c.lease = nil
	c.mu.Unlock()
	if lease == nil {
		return
	}
	// The release is its own maintenance transaction; work still running keeps the guard, which now refuses.
	released := make(chan struct{})
	go func() {
		defer close(released)
		_ = safely(func() error { return c.store.ReleaseLease(c.base, *lease) })
	}()
	select {
	case <-released:
	case <-expired:
	}
}
