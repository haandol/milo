package control

import (
	"context"
	"errors"
	"sync"
	"time"

	"github.com/haandol/milo/server/internal/api/config"
	controlhandler "github.com/haandol/milo/server/internal/api/features/control/handler"
	"github.com/haandol/milo/server/internal/api/persistence"
	"github.com/haandol/milo/server/internal/api/platform/telemetry"
	"github.com/haandol/milo/server/internal/api/services"
	"github.com/haandol/milo/server/internal/domain"
)

// Closer is what the worker's work stops as the controller stops: the runtime runner.
type Closer interface {
	Close() error
}

// WorkerWork is the local controller's background work (see controlhandler.ControllerWork): recovery of runs and
// jobs once, and at each tick the runs' admission, the jobs' and a pass of the control loop, which runs beside the
// ticks — remote classification may take minutes and must not block admission or cancellation checks — one at a
// time. A failed pass fails the next tick.
type WorkerWork struct {
	runs      workerRuns
	reconcile func(ctx context.Context) error
	jobs      workerJobs
	runner    Closer

	mu          sync.Mutex
	reconciling chan struct{}
	failure     error
	closing     bool
}

var _ controlhandler.ControllerWork = (*WorkerWork)(nil)

// workerRuns is what the worker asks of the runs service.
type workerRuns interface {
	Recover(ctx context.Context) error
	Tick(ctx context.Context) error
	Close(ctx context.Context) error
}

// workerJobs is what the worker asks of its control jobs.
type workerJobs interface {
	Recover(ctx context.Context) error
	Tick(ctx context.Context, options TickOptions) error
	Close(ctx context.Context, timeout ...time.Duration) error
}

// NewWorkerWork is the worker's work over the services, its jobs and its runner.
func NewWorkerWork(s *services.Services, jobs *Jobs, runner Closer) *WorkerWork {
	return &WorkerWork{runs: s.Runs, reconcile: s.Reconcile, jobs: jobs, runner: runner}
}

// Recover recovers the runs and then the jobs an ended process left.
func (w *WorkerWork) Recover(ctx context.Context) error {
	if err := w.runs.Recover(ctx); err != nil {
		return err
	}
	return w.jobs.Recover(ctx)
}

// Tick admits runs and jobs and starts a pass of the control loop unless one runs; it answers the failure of an
// earlier pass, and nothing once the work closes.
func (w *WorkerWork) Tick(ctx context.Context) error {
	w.mu.Lock()
	failure, closing := w.failure, w.closing
	w.mu.Unlock()
	if failure != nil {
		return failure
	}
	if closing {
		return nil
	}
	if err := w.runs.Tick(ctx); err != nil {
		return err
	}
	if err := w.jobs.Tick(ctx, TickOptions{}); err != nil {
		return err
	}
	w.mu.Lock()
	defer w.mu.Unlock()
	if w.reconciling == nil {
		done := make(chan struct{})
		w.reconciling = done
		detached := context.WithoutCancel(ctx)
		go func() {
			err := safely(func() error { return w.reconcile(detached) })
			w.mu.Lock()
			if err != nil {
				w.failure = err
			}
			w.reconciling = nil
			w.mu.Unlock()
			close(done)
		}()
	}
	return nil
}

// Stop stops the runtime runner.
func (w *WorkerWork) Stop(context.Context) error { return w.runner.Close() }

// Close stops admission and waits for the runs' executions, the jobs' close and the pass under way, whichever of
// them fail.
func (w *WorkerWork) Close(ctx context.Context) error {
	w.mu.Lock()
	w.closing = true
	reconciling := w.reconciling
	w.mu.Unlock()
	var group sync.WaitGroup
	group.Go(func() { _ = safely(func() error { return w.runs.Close(ctx) }) })
	group.Go(func() { _ = safely(func() error { return w.jobs.Close(ctx) }) })
	if reconciling != nil {
		group.Go(func() { <-reconciling })
	}
	group.Wait()
	return nil
}

// ErrWorkerStart is a worker that could not start: its platform could not be assembled, or its controller did
// not run. Its cause stays out of it.
var ErrWorkerStart = errors.New("worker initialization failed")

// ShutdownLimit bounds a worker's close once it is told to stop; a close that takes longer ends the process.
const ShutdownLimit = 30 * time.Second

// Worker is a running local worker: its controller and its close.
type Worker struct {
	Controller *controlhandler.WorkerController
	close      func()
	once       sync.Once
	closed     chan struct{}
}

// Close stops the controller and then closes the store; every call shares one close.
func (w *Worker) Close() {
	w.once.Do(func() {
		defer close(w.closed)
		w.close()
	})
	<-w.closed
}

// RunWorker starts the local development controller: one leased process that executes admitted work and the
// periodic pass of the control loop. On AWS nothing resident runs — the dispatcher pass and each run's conductor
// steps run as Lambda instead — so production is not_ready. The controller stops for good on a lost lease or a
// failed step; Stopped (see controlhandler.WorkerController.Status) shows it to the caller.
func RunWorker(ctx context.Context, lookup persistence.Lookup) (*Worker, error) {
	if lookup.Get("MILO_ENVIRONMENT", "") == "production" {
		return nil, domain.NewError(domain.NotReady)
	}
	// The local controller does the dispatcher's work; a local installation exports nothing.
	p, err := config.Load(ctx, lookup, config.Options{Component: telemetry.Dispatcher, Worker: true})
	if err != nil {
		return nil, ErrWorkerStart
	}
	s := p.Services
	controller := controlhandler.NewWorkerController(p.Store, NewWorkerWork(s, NewJobs(s), p.Runner), controlhandler.Options{})
	worker := &Worker{Controller: controller, closed: make(chan struct{})}
	worker.close = func() {
		defer p.Store.Close()
		controller.Close()
	}
	if controller.Wake() != controlhandler.Running {
		worker.Close()
		return nil, ErrWorkerStart
	}
	return worker, nil
}
