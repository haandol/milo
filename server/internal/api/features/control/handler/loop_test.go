package controlhandler

import (
	"context"
	"encoding/json"
	"errors"
	"slices"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/haandol/milo/server/internal/api/apitest"
	profilehandler "github.com/haandol/milo/server/internal/api/features/profile/handler"
	runshandler "github.com/haandol/milo/server/internal/api/features/runs/handler"
	ticketshandler "github.com/haandol/milo/server/internal/api/features/tickets/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/store"
)

// fakeServices record every call the loop makes on them, in order, and fail or hold the calls a test names.
type fakeServices struct {
	mu     sync.Mutex
	log    []string
	logged []string
	fail   map[string]error
	holds  map[string]chan struct{}
	// started is told each call as it starts.
	started chan string
}

func newFakeServices() *fakeServices {
	return &fakeServices{fail: map[string]error{}, holds: map[string]chan struct{}{}}
}

func (f *fakeServices) call(ctx context.Context, name string) error {
	f.mu.Lock()
	f.log = append(f.log, name)
	hold, err, started := f.holds[name], f.fail[name], f.started
	f.mu.Unlock()
	if started != nil {
		started <- name
	}
	if hold != nil {
		select {
		case <-hold:
		case <-ctx.Done():
			return ctx.Err()
		}
	}
	return err
}

// hold makes the named call wait until the returned release is called.
func (f *fakeServices) hold(name string) (release func()) {
	gate := make(chan struct{})
	f.mu.Lock()
	f.holds[name] = gate
	f.mu.Unlock()
	var once sync.Once
	return func() { once.Do(func() { close(gate) }) }
}

// operationsLog records each operational log entry as its event and code.
func (f *fakeServices) operationsLog(entry platform.OperationsLogEntry) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.logged = append(f.logged, entry.Event+" "+entry.Code)
}

// logs are the operational log entries written so far, sorted, since the work beside the loop runs side by side.
func (f *fakeServices) logs() []string {
	f.mu.Lock()
	defer f.mu.Unlock()
	logged := slices.Clone(f.logged)
	slices.Sort(logged)
	return logged
}

func (f *fakeServices) calls() []string {
	f.mu.Lock()
	defer f.mu.Unlock()
	return slices.Clone(f.log)
}

func (f *fakeServices) Enqueue(ctx context.Context, _ *cstore.User, _ string, _ cstore.TaskKind, _ *string, _ runshandler.EnqueueOptions) (json.RawMessage, error) {
	return nil, f.call(ctx, "runs.enqueue")
}

func (f *fakeServices) PollScheduled(ctx context.Context, id string, _ int64, _ ticketshandler.PollLanding) (int, error) {
	return 0, f.call(ctx, "intake.pollScheduled "+id)
}

func (f *fakeServices) Advance(ctx context.Context, _ *string) error {
	return f.call(ctx, "benchmarks.advance")
}

func (f *fakeServices) Snapshot(ctx context.Context) error { return f.call(ctx, "telemetry.snapshot") }

func (f *fakeServices) ObserveAll(ctx context.Context, _ float64) error {
	return f.call(ctx, "factoryDefinitions.observeAll")
}

func (f *fakeServices) Due(ctx context.Context) error { return f.call(ctx, "patternPeriods.due") }

func (f *fakeServices) AdoptOntology(ctx context.Context, _ *cstore.User, _, _ string, _ int64, _ profilehandler.OntologyAdoptionMode) (json.RawMessage, error) {
	return nil, f.call(ctx, "baselines.adoptOntology")
}

func (f *fakeServices) RenewAfterMerge(ctx context.Context, _ *cstore.User, _, _ string) (json.RawMessage, error) {
	return nil, f.call(ctx, "baselines.renewAfterMerge")
}

func (f *fakeServices) RequestReview(ctx context.Context, _ *cstore.User, _, _ string, _ float64) (json.RawMessage, error) {
	return nil, f.call(ctx, "evolutions.requestReview")
}

// fakeWriteBack and fakeReconciliation are the two ticket services, whose methods share a name.
type (
	fakeWriteBack      struct{ *fakeServices }
	fakeReconciliation struct{ *fakeServices }
)

func (f fakeWriteBack) ReconcileAll(ctx context.Context, _ float64) error {
	return f.call(ctx, "tickets.reconcileAll")
}

func (f fakeReconciliation) ReconcileAll(ctx context.Context) error {
	return f.call(ctx, "ticketReconciliation.reconcileAll")
}

// failingStore is the store with the lists of one kind failing, every time or (first) the first time only.
type failingStore struct {
	*store.Store
	kind  store.Kind
	fails atomic.Bool
	first atomic.Bool
}

func (s *failingStore) List(ctx context.Context, kind store.Kind, projectID *string) ([]json.RawMessage, error) {
	if kind == s.kind && (s.fails.Load() || s.first.Swap(false)) {
		return nil, errors.New("the store failed")
	}
	return s.Store.List(ctx, kind, projectID)
}

// emptyLoop is a loop over a store of the test's own that holds no work, with the fake services and a clock the
// test sets.
func emptyLoop(t *testing.T, s platform.StateStore, fakes *fakeServices, now *atomic.Int64, runner ...runtimeplatform.Runner) *Loop {
	t.Helper()
	if s == nil {
		s = apitest.NewDatabase(t).Store()
	}
	dependencies := platform.Dependencies{Store: s, Now: now.Load, OperationsLog: fakes.operationsLog}
	if len(runner) > 0 {
		dependencies.Runner = runner[0]
	}
	c, err := platform.NewContext(dependencies)
	if err != nil {
		t.Fatal(err)
	}
	return NewLoop(c, LoopServices{
		Runs: fakes, Intake: fakes, Benchmarks: fakes, Telemetry: fakes, FactoryDefinitions: fakes, PatternPeriods: fakes,
		Baselines: fakes, Evolutions: fakes, Tickets: fakeWriteBack{fakes}, TicketReconciliation: fakeReconciliation{fakes},
	})
}

func clockAt(ms int64) *atomic.Int64 {
	now := &atomic.Int64{}
	now.Store(ms)
	return now
}

// besideCalls are the calls of the work a pass starts beside itself, which run side by side.
var besideCalls = []string{"factoryDefinitions.observeAll", "telemetry.snapshot", "tickets.reconcileAll"}

func sortedTail(calls []string, n int) []string {
	if len(calls) < n {
		return calls
	}
	out := slices.Clone(calls)
	slices.Sort(out[len(out)-n:])
	return out
}

// A pass reconciles running work's tickets first, then starts the due pattern reviews, reconciles the pull
// requests and remote receipts with the benchmarks, and starts its work beside itself last; Settled waits for it.
func TestPassRunsItsPartsInOrder(t *testing.T) {
	fakes := newFakeServices()
	loop := emptyLoop(t, nil, fakes, clockAt(1_800_000_000_000))
	if err := loop.Pass(t.Context(), nil, PassOptions{}); err != nil {
		t.Fatal(err)
	}
	loop.Settled()
	want := append([]string{"ticketReconciliation.reconcileAll", "patternPeriods.due", "benchmarks.advance"}, besideCalls...)
	if got := sortedTail(fakes.calls(), 3); !slices.Equal(got, want) {
		t.Fatalf("calls %v, want %v", got, want)
	}
}

// Each part a caller does itself is left out of the pass it names.
func TestPassLeavesOutThePartsACallerDoesItself(t *testing.T) {
	fakes := newFakeServices()
	loop := emptyLoop(t, nil, fakes, clockAt(1_800_000_000_000))
	if err := loop.Pass(t.Context(), Due{}, PassOptions{SkipTickets: true, SkipPolls: true, SkipRemote: true, SkipBeside: true}); err != nil {
		t.Fatal(err)
	}
	loop.Settled()
	if got := fakes.calls(); !slices.Equal(got, []string{"patternPeriods.due"}) {
		t.Fatalf("calls %v", got)
	}
}

// A failing duty changes nothing a later pass cannot try again and stops none of the others: every part runs, the
// pass succeeds, and the next pass tries every one of them again.
func TestAFailingDutyStopsNoOtherAndIsTriedAgain(t *testing.T) {
	fakes := newFakeServices()
	for _, name := range append([]string{"ticketReconciliation.reconcileAll", "patternPeriods.due", "benchmarks.advance"}, besideCalls...) {
		fakes.fail[name] = domain.NewError(domain.ProviderUnavailable)
	}
	loop := emptyLoop(t, nil, fakes, clockAt(1_800_000_000_000))
	for range 2 {
		if err := loop.Pass(t.Context(), Due{}, PassOptions{}); err != nil {
			t.Fatalf("a failing duty failed the pass: %v", err)
		}
		loop.Settled()
	}
	once := append([]string{"ticketReconciliation.reconcileAll", "patternPeriods.due", "benchmarks.advance"}, besideCalls...)
	got := fakes.calls()
	if len(got) != 2*len(once) || !slices.Equal(sortedTail(got[:len(once)], 3), once) || !slices.Equal(sortedTail(got[len(once):], 3), once) {
		t.Fatalf("calls %v, want each pass %v", got, once)
	}
	// Each failure, which no record keeps, is logged at each pass with its public category only.
	var want []string
	for range 2 {
		for _, part := range []string{"benchmarks", "factory_definitions", "pattern_reviews", "telemetry_snapshot",
			"ticket_reconciliation", "ticket_write_back"} {
			want = append(want, "control."+part+"_failed provider_unavailable")
		}
	}
	slices.Sort(want)
	if logged := fakes.logs(); !slices.Equal(logged, want) {
		t.Fatalf("logged %v, want %v", logged, want)
	}
}

// A pass whose parts all succeed logs no failure.
func TestASucceedingPassLogsNoFailure(t *testing.T) {
	fakes := newFakeServices()
	loop := emptyLoop(t, nil, fakes, clockAt(1_800_000_000_000))
	if err := loop.Pass(t.Context(), nil, PassOptions{}); err != nil {
		t.Fatal(err)
	}
	loop.Settled()
	if logged := fakes.logs(); len(logged) != 0 {
		t.Fatalf("logged %v", logged)
	}
}

// A pass that cannot read its work fails with that failure and leaves nothing running: the next pass runs again
// in full.
func TestAPassThatCannotReadItsWorkFailsAndTheNextRuns(t *testing.T) {
	failing := &failingStore{Store: apitest.NewDatabase(t).Store(), kind: "requests"}
	failing.fails.Store(true)
	fakes := newFakeServices()
	loop := emptyLoop(t, failing, fakes, clockAt(1_800_000_000_000))
	if err := loop.Pass(t.Context(), nil, PassOptions{}); err == nil || !strings.Contains(err.Error(), "store failed") {
		t.Fatalf("pass answered %v", err)
	}
	loop.Settled()
	// Neither the reconciliation of pull requests nor the work beside the loop started after the failure.
	if got := fakes.calls(); !slices.Equal(got, []string{"ticketReconciliation.reconcileAll", "patternPeriods.due"}) {
		t.Fatalf("calls %v", got)
	}
	failing.fails.Store(false)
	if err := loop.Pass(t.Context(), nil, PassOptions{}); err != nil {
		t.Fatal(err)
	}
	loop.Settled()
	if got := fakes.calls(); !slices.Contains(got, "benchmarks.advance") || !slices.Contains(got, "telemetry.snapshot") {
		t.Fatalf("the next pass did not run in full: %v", got)
	}
}

// A pass while one runs does nothing, and neither does a reconciliation while one runs; once the first ends, a
// pass runs again.
func TestPassesAndReconciliationsNeverOverlap(t *testing.T) {
	fakes := newFakeServices()
	fakes.started = make(chan string, 32)
	release := fakes.hold("ticketReconciliation.reconcileAll")
	loop := emptyLoop(t, nil, fakes, clockAt(1_800_000_000_000))
	first := make(chan error, 1)
	go func() { first <- loop.Pass(context.Background(), nil, PassOptions{SkipBeside: true}) }()
	if name := <-fakes.started; name != "ticketReconciliation.reconcileAll" {
		t.Fatalf("first call %s", name)
	}
	if err := loop.Pass(t.Context(), nil, PassOptions{}); err != nil {
		t.Fatal(err)
	}
	release()
	if err := <-first; err != nil {
		t.Fatal(err)
	}
	if got := fakes.calls(); !slices.Equal(got, []string{"ticketReconciliation.reconcileAll", "patternPeriods.due", "benchmarks.advance"}) {
		t.Fatalf("the overlapping pass did something: %v", got)
	}

	// The reconciliation holds in its benchmarks; another one meanwhile, due or not, does nothing.
	fakes = newFakeServices()
	fakes.started = make(chan string, 32)
	release = fakes.hold("benchmarks.advance")
	loop = emptyLoop(t, nil, fakes, clockAt(1_800_000_000_000))
	done := make(chan error, 1)
	go func() { done <- loop.Remote(context.Background(), Due{"p": true}, RemoteOptions{}) }()
	<-fakes.started
	if err := loop.Remote(t.Context(), Due{"p": true}, RemoteOptions{}); err != nil {
		t.Fatal(err)
	}
	release()
	if err := <-done; err != nil {
		t.Fatal(err)
	}
	if err := loop.Remote(t.Context(), Due{"p": true}, RemoteOptions{}); err != nil {
		t.Fatal(err)
	}
	if got := fakes.calls(); !slices.Equal(got, []string{"benchmarks.advance", "benchmarks.advance"}) {
		t.Fatalf("calls %v", got)
	}
}

// Without due projects the pull requests of every project are read at most every ten seconds, counted from the
// last such reconciliation, a first one included at a clock under ten seconds; a reconciliation of due projects
// runs at every call and leaves that time as it was. Its duties alone (cleanup) leave the benchmarks out.
func TestReconciliationWithoutDueRunsAtMostEveryTenSeconds(t *testing.T) {
	fakes := newFakeServices()
	now := clockAt(5_000)
	loop := emptyLoop(t, nil, fakes, now)
	advances := func() int {
		return len(slices.DeleteFunc(fakes.calls(), func(call string) bool { return call != "benchmarks.advance" }))
	}
	for _, step := range []struct {
		at   int64
		due  Due
		opts RemoteOptions
		want int
	}{
		{5_000, nil, RemoteOptions{}, 0},                 // under ten seconds since the epoch, as since no reconciliation
		{10_000, nil, RemoteOptions{}, 1},                // ten seconds
		{15_000, Due{"p": true}, RemoteOptions{}, 2},     // due projects at every call
		{19_999, nil, RemoteOptions{}, 2},                // under ten seconds since the last one without due
		{20_000, Due{}, RemoteOptions{Cleanup: true}, 2}, // the duties alone
		{20_000, nil, RemoteOptions{}, 3},
	} {
		now.Store(step.at)
		if err := loop.Remote(t.Context(), step.due, step.opts); err != nil {
			t.Fatal(err)
		}
		if got := advances(); got != step.want {
			t.Fatalf("at %d: %d reconciliations, want %d", step.at, got, step.want)
		}
	}
}

// The work beside the loop starts each part once at a time and answers at once; it goes on when the caller's
// context ends, Settled waits for it, and once it ended it starts again.
func TestBesideWorkRunsOnceAtATimeAndSettles(t *testing.T) {
	fakes := newFakeServices()
	fakes.started = make(chan string, 32)
	releaseObserve := fakes.hold("factoryDefinitions.observeAll")
	releaseWrite := fakes.hold("tickets.reconcileAll")
	loop := emptyLoop(t, nil, fakes, clockAt(1_800_000_000_000))
	ctx, cancel := context.WithCancel(t.Context())
	loop.Beside(ctx, 1_800_000_060_000)
	cancel()
	<-fakes.started
	<-fakes.started
	loop.Beside(t.Context(), 1_800_000_060_000)
	settled := make(chan struct{})
	go func() { loop.Settled(); close(settled) }()
	select {
	case <-settled:
		t.Fatal("settled while the work beside the loop ran")
	case <-time.After(50 * time.Millisecond):
	}
	releaseObserve()
	releaseWrite()
	<-settled
	if got := sortedTail(fakes.calls(), 2); !slices.Equal(got, []string{"factoryDefinitions.observeAll", "tickets.reconcileAll"}) {
		t.Fatalf("calls %v", got)
	}
	// The canceled caller's context did not end the work: it ran to its release.
	loop.Beside(t.Context(), 1_800_000_060_000)
	loop.Settled()
	if got := fakes.calls(); len(got) != 4 {
		t.Fatalf("the ended work did not start again: %v", got)
	}
}

// A failing or panicking part of the work beside the loop is dropped: the other part and the next start go on.
func TestBesideWorkFailuresAreDropped(t *testing.T) {
	fakes := newFakeServices()
	fakes.fail["tickets.reconcileAll"] = errors.New("tracker down")
	loop := emptyLoop(t, nil, fakes, clockAt(1_800_000_000_000))
	loop.s.FactoryDefinitions = panicking{}
	loop.Beside(t.Context(), 0)
	loop.Settled()
	loop.Beside(t.Context(), 0)
	loop.Settled()
	if got := fakes.calls(); !slices.Equal(got, []string{"tickets.reconcileAll", "tickets.reconcileAll"}) {
		t.Fatalf("calls %v", got)
	}
	// Each is logged by its part's name with a closed-set code; neither the failure's text nor the panic's value
	// is.
	want := []string{"control.factory_definitions_failed control_panic", "control.factory_definitions_failed control_panic",
		"control.ticket_write_back_failed internal_error", "control.ticket_write_back_failed internal_error"}
	if logged := fakes.logs(); !slices.Equal(logged, want) {
		t.Fatalf("logged %v, want %v", logged, want)
	}
}

// discarding is a runner that removes cached workspaces; the loop's tests give it none to remove.
type discarding struct{ runtimeplatform.Runner }

func (discarding) DiscardWorkspace(context.Context, runtimeplatform.WorkspaceOwner, any) (*rt.RuntimeDiscard, error) {
	return &rt.RuntimeDiscard{Discarded: true}, nil
}

// Ended requests give their cached workspace back at each pass, after the due pattern reviews; a failure of that
// removal stops nothing else of the pass.
func TestAFailingWorkspaceRemovalStopsNothingElse(t *testing.T) {
	failing := &failingStore{Store: apitest.NewDatabase(t).Store(), kind: "projects"}
	failing.first.Store(true)
	fakes := newFakeServices()
	loop := emptyLoop(t, failing, fakes, clockAt(1_800_000_000_000), discarding{})
	if err := loop.Pass(t.Context(), nil, PassOptions{}); err != nil {
		t.Fatalf("the failed removal failed the pass: %v", err)
	}
	loop.Settled()
	if failing.first.Load() {
		t.Fatal("the pass removed no workspace")
	}
	if logged := fakes.logs(); !slices.Equal(logged, []string{"control.workspace_discard_failed internal_error"}) {
		t.Fatalf("logged %v", logged)
	}
	want := append([]string{"ticketReconciliation.reconcileAll", "patternPeriods.due", "benchmarks.advance"}, besideCalls...)
	if got := sortedTail(fakes.calls(), 3); !slices.Equal(got, want) {
		t.Fatalf("calls %v, want %v", got, want)
	}
}

type panicking struct{}

func (panicking) ObserveAll(context.Context, float64) error { panic("observation failed") }
