package control

import (
	"context"
	"encoding/json"
	"errors"
	"math"
	"slices"
	"sort"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	controlhandler "github.com/haandol/milo/server/internal/api/features/control/handler"
	runshandler "github.com/haandol/milo/server/internal/api/features/runs/handler"
	"github.com/haandol/milo/server/internal/api/platform/ports"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain/budget"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// The cases of tests/stop-judgement.test.ts that run the control plane: dispatcher passes that judge work which
// has to stop while no live conductor follows it, and the conductor step's record of a conductor execution's end.
// Each starts from the records the TypeScript case started from (its first recorded call, the step of the lost
// conductor) and enacts the rest against the Go services. The case's judgements made on the runs service alone
// (Runs.JudgeStops and Runs.Dispatch) are ported by the runs feature's recorded tests.

// sjMachine is the conductor state machine of the TypeScript cases.
const sjMachine = "arn:aws:states:ap-northeast-1:000000000000:stateMachine:milo-conductor"

// sjStepSliceMS is how long, in real time, a new conductor's step follows the work. The TypeScript cases' steps
// follow it for 50 ms, time enough for the TypeScript services to stop it; the Go services over DynamoDB Local get
// longer. A step that stops the work ends as soon as it did.
const sjStepSliceMS = 2_000

// sjUnreadable is the failure of a list of the running executions.
var sjUnreadable = errors.New("The running executions could not be listed.")

// sjFixture is the TypeScript lostConductor: code work whose first step started its round, which keeps running
// (the runner's gate is held), and whose conductor's state machine execution then ended — no live conductor
// follows the run.
type sjFixture struct {
	*world
	actor     *cstore.User
	runID     string
	projectID string
	requestID string
	lost      string
	// running is the run as the first step left it.
	running *cstore.RunsClass
	// judging is the spy on the passes' stop judgements, once set.
	judging *sjJudging
	// busyWaits closes once the busy work of busyPass first waits (see waits).
	busyWaits  chan struct{}
	busyWaited sync.Once
}

// sjLostConductor builds the case's lost conductor from the TypeScript case named name ("describe > it"): the
// records its first step (the case's first recorded call) left, at the clock it left, with that step's round
// running in the runner and the conductor that dispatch started gone. (The step itself is the runs service's,
// which the runs feature's recorded tests port.)
func sjLostConductor(t *testing.T, name string) *sjFixture {
	t.Helper()
	recorded := recordedTest(t, name)
	first := recorded.call(t, "runs.advance", 0)
	if first.After == nil || first.Failure != nil || !strings.Contains(string(first.Answer), `"continue"`) {
		t.Fatalf("the case's first step answered %s, failure %v", first.Answer, first.Failure)
	}
	w := newWorld(t, worldOptions{Now: first.NowAfter})
	sjSeed(t, w, *first.After, first)
	f := &sjFixture{world: w, busyWaits: make(chan struct{})}
	for _, record := range w.list("runs") {
		if textAt(record, "kind") == "change" {
			run := decodedAs[cstore.RunsClass](t, "runs", record)
			f.runID, f.projectID, f.running = run.ID, run.ProjectID, run
			if run.RequestID != nil {
				f.requestID = *run.RequestID
			}
			conductor, ok := run.Conductor.Get()
			if !ok {
				t.Fatal("the change run names no conductor")
			}
			f.lost = conductor.ID
			f.actor = w.user(run.ActorID)
		}
	}
	workID, ok := f.running.WorkID.Get()
	if f.runID == "" || string(f.running.Status) != "running" || f.running.Rounds != 1 || !ok || workID == "" {
		t.Fatal("the recorded first step left no running round")
	}
	sjAnswerSource(t, w, recorded)
	// The round keeps running in the runner, held by its gate, for a later step to follow.
	w.runner.hold()
	w.runner.mu.Lock()
	w.runner.executions[workID] = "build"
	w.runner.started = append(w.runner.started, workID)
	w.runner.mu.Unlock()
	// The dispatch that claimed the run started its conductor, whose execution then ended.
	w.conductors.mu.Lock()
	w.conductors.starts = append(w.conductors.starts, conductorStart{RunID: f.runID, Conductor: f.lost})
	w.conductors.mu.Unlock()
	return f
}

// sjSeed writes into the world's store the record set state of the fixture, as seedState writes a call's records
// before it, with the call's project secrets and registered sensitive values.
func sjSeed(t *testing.T, w *world, state int, call *recordedCall) {
	t.Helper()
	at := *call
	at.Before = state
	seedState(t, w.store, recordedFixture(t), &at)
}

// sjAnswerSource answers the source provider's probes and snapshots as it answered the TypeScript case.
func sjAnswerSource(t *testing.T, w *world, recorded *recordedTestCase) {
	t.Helper()
	answers := map[string]json.RawMessage{}
	for _, call := range recorded.Calls {
		for _, port := range call.Ports {
			if port.Port == "source" && port.Failure == nil && !port.Pending && answers[port.Operation] == nil {
				answers[port.Operation] = port.Answer
			}
		}
	}
	if answers["probe"] == nil || answers["snapshot"] == nil {
		t.Fatal("the case recorded no source probe or snapshot")
	}
	w.source.on("probe", func(...any) (any, error) {
		var probe sourceport.ProbeResult
		if err := json.Unmarshal(answers["probe"], &probe); err != nil {
			return nil, err
		}
		return &probe, nil
	})
	w.source.on("snapshot", func(...any) (any, error) {
		var snapshot rt.RuntimeSnapshot
		if err := json.Unmarshal(answers["snapshot"], &snapshot); err != nil {
			return nil, err
		}
		return &snapshot, nil
	})
}

func (f *sjFixture) current() *cstore.RunsClass { return f.run(f.runID) }

// builds are the executions the runner started, in order (the TypeScript runner's started: no plan was started
// since the first step).
func (f *sjFixture) builds() []string { return f.runner.startedSoFar() }

func (f *sjFixture) executing(workID string) bool {
	f.runner.mu.Lock()
	defer f.runner.mu.Unlock()
	_, ok := f.runner.executions[workID]
	return ok
}

func (f *sjFixture) publishes() int {
	n := 0
	for _, operation := range f.source.operations() {
		if operation == "publish" {
			n++
		}
	}
	return n
}

// startedConductors are the conductors started, in order.
func (f *sjFixture) startedConductors() []string {
	var out []string
	for _, start := range f.conductors.started() {
		out = append(out, start.Conductor)
	}
	return out
}

func (f *sjFixture) setRunning(conductor string, running bool) {
	f.conductors.mu.Lock()
	defer f.conductors.mu.Unlock()
	if running {
		f.conductors.running[conductor] = true
	} else {
		delete(f.conductors.running, conductor)
	}
}

func (f *sjFixture) isRunning(conductor string) bool {
	f.conductors.mu.Lock()
	defer f.conductors.mu.Unlock()
	return f.conductors.running[conductor]
}

func (f *sjFixture) setFailing(failing bool) {
	f.conductors.mu.Lock()
	defer f.conductors.mu.Unlock()
	f.conductors.failing = failing
}

// unreadable makes every list of the running executions fail.
func (f *sjFixture) unreadable() {
	f.conductors.mu.Lock()
	defer f.conductors.mu.Unlock()
	f.conductors.liveHook = func() (map[string]struct{}, bool, error) { return nil, false, sjUnreadable }
}

// cancel cancels the run as it stands, as its owner does, answering the cancellation's instant (0 when it failed,
// which fails the test: it may run beside the pass, off the test's goroutine).
func (f *sjFixture) cancel() int64 {
	current := f.current()
	raw, err := f.services.Runs.Cancel(context.Background(), f.actor, f.projectID, current.ID, current.Revision)
	if err != nil {
		f.t.Errorf("the cancellation failed: %v", err)
		return 0
	}
	var cancelled cstore.RunsClass
	if err := cstore.Decode("runs", raw, &cancelled); err != nil {
		f.t.Error(err)
		return 0
	}
	at, ok := cancelled.CancelRequestedAt.Get()
	if !ok {
		f.t.Error("the cancelled run records no cancellation instant")
	}
	return int64(at)
}

// allowanceEnd is when the run's active-time allowance ends, judged as run stands now.
func (f *sjFixture) allowanceEnd(run *cstore.RunsClass) int64 {
	f.t.Helper()
	var runs []*cstore.RunsClass
	for _, record := range f.list("runs") {
		member := decodedAs[cstore.RunsClass](f.t, "runs", record)
		if member.ProjectID == f.projectID {
			runs = append(runs, member)
		}
	}
	now := f.clock.Now()
	active, _, err := budget.Usage(runs, run, float64(now))
	if err != nil {
		f.t.Fatal(err)
	}
	return now + int64(budget.RunBudget(run).Limits.ActiveMS-active)
}

// settling is a pass's Sleep that moves the clock by what it waits once the work the control loop runs beside the
// pass settled, as it does long before the wait ends: the TypeScript services' work beside a pass (definition
// reads, ticket write-back, the gauges) lands within the wait, which only moves their clock; the Go services' takes
// some real time over DynamoDB Local. It lets that work go on for a few seconds of real time at most, and no longer
// once wake closes.
func (f *sjFixture) settling() Sleep {
	return func(_ context.Context, ms float64, wake <-chan struct{}) {
		deadline := time.Now().Add(5 * time.Second)
	waiting:
		for !f.services.Loop.Quiet() && time.Now().Before(deadline) {
			select {
			case <-wake:
				break waiting
			case <-time.After(time.Millisecond):
			}
		}
		f.clock.Add(int64(math.Ceil(ms)))
	}
}

// sjLandingLeases are the world's leases, whose controller lease a tick lets go once the work the control loop
// started beside it landed (for a few seconds of real time at most): the TypeScript services' work beside a tick
// touches only their in-memory store and lands before the pass goes on, which the Go services' over DynamoDB Local does
// not by itself.
type sjLandingLeases struct {
	*fakeLeases
	f *sjFixture
}

func (l sjLandingLeases) ReleaseLease(ctx context.Context, lease store.Lease) error {
	if lease.Name == ControllerLease {
		deadline := time.Now().Add(5 * time.Second)
		for !l.f.services.Loop.Quiet() && time.Now().Before(deadline) {
			time.Sleep(time.Millisecond)
		}
	}
	return l.fakeLeases.ReleaseLease(ctx, lease)
}

// landingApp is the world's application over sjLandingLeases.
func (f *sjFixture) landingApp() Application {
	app := f.app()
	app.Store = sjLandingLeases{fakeLeases: f.leases, f: f}
	return app
}

// pass is one dispatcher pass at the clock's time; waiting inside it moves the clock.
func (f *sjFixture) pass() {
	f.t.Helper()
	answer, err := DispatchPass(context.Background(), f.landingApp(), f.conductors, PassOptions{Now: f.clock.Now, BudgetMS: MS(0),
		TelemetryWait: Wait(0), Sleep: f.settling()})
	if err != nil || answer.Status != Dispatched {
		f.t.Fatalf("the pass answered %v, %v", answer, err)
	}
}

func (f *sjFixture) advance(conductor string, sliceMS int64) ports.Next {
	f.t.Helper()
	outcome, err := f.services.Runs.Advance(context.Background(), f.runID, conductor, sliceMS)
	if err != nil {
		f.t.Fatalf("the step of %s failed: %v", conductor, err)
	}
	return outcome.Next
}

// sjConductor is the run's conductor; the zero one when it names none.
func sjConductor(run *cstore.RunsClass) (cstore.RunConductor, bool) { return run.Conductor.Get() }

// sjExpect fails the test unless the run stands as want says: each field present in want, as toMatchObject.
type sjRunWant struct {
	status, stage   string
	rounds          float64
	conductor       string
	noConductor     bool
	cancelRequested bool
	activeSinceNull bool
}

func sjExpect(t *testing.T, run *cstore.RunsClass, want sjRunWant) {
	t.Helper()
	if want.status != "" && string(run.Status) != want.status {
		t.Errorf("status %s, want %s", run.Status, want.status)
	}
	if want.stage != "" && run.Stage != want.stage {
		t.Errorf("stage %s, want %s", run.Stage, want.stage)
	}
	if want.rounds != 0 && run.Rounds != want.rounds {
		t.Errorf("rounds %v, want %v", run.Rounds, want.rounds)
	}
	conductor, ok := sjConductor(run)
	if want.conductor != "" && (!ok || conductor.ID != want.conductor) {
		t.Errorf("conductor %+v (%v), want %s", conductor, ok, want.conductor)
	}
	if want.noConductor && (ok || !run.Conductor.Present || !run.Conductor.Null) {
		t.Errorf("conductor %+v, want null", conductor)
	}
	if want.cancelRequested && !run.CancelRequested {
		t.Error("no cancellation requested")
	}
	if want.activeSinceNull && run.ActiveSince != nil {
		t.Errorf("active since %v, want null", *run.ActiveSince)
	}
}

// nothingStarted fails the test when judging started a round or published: the runner started the first build
// only and the source was asked for no publication.
func (f *sjFixture) nothingStarted() {
	f.t.Helper()
	if builds := f.builds(); len(builds) != 1 {
		f.t.Errorf("the runner started %v, want the first build only", builds)
	}
	if n := f.publishes(); n != 0 {
		f.t.Errorf("%d publications", n)
	}
}

func sjEqual(a, b []string) bool { return slices.Equal(a, b) }

// tests/stop-judgement.test.ts > work that has to stop while no live conductor follows it > gives a cancelled run
// whose conductor ended a new conductor at once, which stops the work within the grace
func TestACancelledRunWhoseConductorEndedGetsANewConductorThatStopsItWithinTheGrace(t *testing.T) {
	t.Parallel()
	f := sjLostConductor(t, "work that has to stop while no live conductor follows it > gives a cancelled run whose conductor ended a new conductor at once")
	f.clock.Add(5_000)
	stop := f.cancel()
	// The cancellation's announcement starts a pass a second later, long before the takeover delay ends.
	f.clock.Set(stop + 1_000)
	f.pass()
	replaced, ok := sjConductor(f.current())
	if !ok || replaced.ID == f.lost || !replaced.Confirmed {
		t.Fatalf("the run's conductor is %+v (%v), want a confirmed new one", replaced, ok)
	}
	if got := f.startedConductors(); !sjEqual(got, []string{f.lost, replaced.ID}) {
		t.Fatalf("started %v", got)
	}
	// The new conductor's step follows the same execution and stops it: the end is confirmed in the grace.
	f.clock.Set(stop + 3_000)
	if next := f.advance(replaced.ID, 5_000); next != ports.End {
		t.Fatalf("the new conductor's step answered %s, want end", next)
	}
	ended := f.current()
	sjExpect(t, ended, sjRunWant{status: "cancelled", rounds: 1, noConductor: true})
	if ended.UpdatedAt-float64(stop) > TerminationGraceMS {
		t.Errorf("ended %v ms after the cancellation", ended.UpdatedAt-float64(stop))
	}
	workID, _ := f.running.WorkID.Get()
	if f.executing(workID) {
		t.Error("the execution still runs")
	}
	f.nothingStarted()
}

// tests/stop-judgement.test.ts > work that has to stop while no live conductor follows it > marks a cancelled run
// unconfirmed at the end of its grace when no conductor can be started
func TestACancelledRunNoConductorCanFollowIsMarkedUnconfirmedAtTheEndOfItsGrace(t *testing.T) {
	t.Parallel()
	f := sjLostConductor(t, "work that has to stop while no live conductor follows it > marks a cancelled run unconfirmed at the end of its grace when no conductor can be started")
	f.setFailing(true)
	f.clock.Add(5_000)
	stop := f.cancel()
	f.clock.Set(stop + 1_000)
	// The pass waits within itself for the grace end, since no conductor follows the run.
	f.pass()
	marked := f.current()
	sjExpect(t, marked, sjRunWant{status: "unknown", stage: "termination_unknown", rounds: 1, activeSinceNull: true, cancelRequested: true})
	if d := marked.UpdatedAt - float64(stop); d < 0 || d > TerminationGraceMS {
		t.Errorf("marked %v ms after the cancellation", d)
	}
	// It keeps its place and its logical change's reservation: the same work answers the marked run.
	requestID := f.requestID
	raw, err := f.services.Runs.Enqueue(context.Background(), f.actor, f.projectID, cstore.TaskKindChange, &requestID, runshandler.EnqueueOptions{})
	if err != nil {
		t.Fatalf("queueing the work again failed: %v", err)
	}
	if answer := parsedObject(t, raw); textAt(answer, "id") != marked.ID || textAt(answer, "status") != "unknown" {
		t.Errorf("queueing the work again answered %s", raw)
	}
	f.nothingStarted()
}

// tests/stop-judgement.test.ts > work that has to stop while no live conductor follows it > marks a run whose
// allowance ended %i ms after a pass unconfirmed within the grace when no conductor runs
func TestARunWhoseAllowanceEndedIsMarkedUnconfirmedWithinTheGraceWhenNoConductorRuns(t *testing.T) {
	t.Parallel()
	// Scheduled passes come a minute apart; the allowance ends this long after one of them.
	for _, offset := range []int64{0, 10_000, 25_000, 40_000, 55_000} {
		t.Run(jsNumber(offset), func(t *testing.T) {
			t.Parallel()
			f := sjLostConductor(t, "work that has to stop while no live conductor follows it > marks a run whose allowance ended "+
				jsNumber(offset)+" ms after a pass unconfirmed within the grace when no conductor runs")
			f.setFailing(true)
			end := f.allowanceEnd(f.running)
			var marks []float64
			for at := end - offset; len(marks) == 0 && at <= end+3*60_000; at += 60_000 {
				f.clock.Set(at)
				f.pass()
				if run := f.current(); string(run.Status) != "running" {
					marks = append(marks, run.UpdatedAt)
				}
			}
			sjExpect(t, f.current(), sjRunWant{status: "unknown", stage: "termination_unknown", rounds: 1})
			// Never before the allowance ended, and never later than its grace.
			if len(marks) == 0 {
				t.Fatal("never marked")
			}
			if d := marks[0] - float64(end); d < 0 || d > TerminationGraceMS {
				t.Errorf("marked %v ms after the allowance ended", d)
			}
			f.nothingStarted()
		})
	}
}

// jsNumber is a whole number as JavaScript prints it.
func jsNumber(n int64) string { return string(jsjson.MustStringify(float64(n))) }

// tests/stop-judgement.test.ts > work that has to stop while no live conductor follows it > marks only once the
// grace is over when the running conductors cannot be read
func TestAStopIsMarkedOnlyOnceTheGraceIsOverWhenTheRunningConductorsCannotBeRead(t *testing.T) {
	t.Parallel()
	f := sjLostConductor(t, "work that has to stop while no live conductor follows it > marks only once the grace is over when the running conductors cannot be read")
	f.unreadable()
	f.clock.Add(5_000)
	stop := f.cancel()
	f.clock.Set(stop + 1_000)
	f.pass()
	marked := f.current()
	sjExpect(t, marked, sjRunWant{status: "unknown", stage: "termination_unknown", conductor: f.lost})
	if d := marked.UpdatedAt - float64(stop); d != TerminationGraceMS {
		t.Errorf("marked %v ms after the cancellation, want %d", d, TerminationGraceMS)
	}
}

// tests/stop-judgement.test.ts > work that has to stop while no live conductor follows it > leaves stopping work a
// live conductor follows to that conductor
func TestStoppingWorkALiveConductorFollowsIsLeftToThatConductor(t *testing.T) {
	t.Parallel()
	f := sjLostConductor(t, "work that has to stop while no live conductor follows it > leaves stopping work a live conductor follows to that conductor")
	// The conductor still runs: its step stops the work and judges the grace itself.
	f.setRunning(f.lost, true)
	f.clock.Add(5_000)
	stop := f.cancel()
	f.clock.Set(stop + TerminationGraceMS + 1_000)
	f.pass()
	sjExpect(t, f.current(), sjRunWant{status: "running", stage: "stopping", conductor: f.lost})
	if got := f.startedConductors(); !sjEqual(got, []string{f.lost}) {
		t.Errorf("started %v", got)
	}
}

// sjExecutionEnd is the end of an execution of machine as EventBridge delivers it.
func sjExecutionEnd(name, status, machine string) json.RawMessage {
	event, _ := json.Marshal(map[string]any{
		"source": "aws.states", "detail-type": "Step Functions Execution Status Change",
		"detail": map[string]any{"stateMachineArn": machine,
			"executionArn": strings.Replace(machine, ":stateMachine:", ":execution:", 1) + ":" + name, "name": name, "status": status},
	})
	return event
}

// tests/stop-judgement.test.ts > the record of a conductor execution end that the conductor step receives >
// records the end on the run that names the conductor, whatever the running executions list
func TestAConductorsEndIsRecordedOnTheRunThatNamesIt(t *testing.T) {
	t.Parallel()
	f := sjLostConductor(t, "the record of a conductor execution end that the conductor step receives > records the end on the run that names the conductor")
	f.setRunning(f.lost, true)
	ctx := context.Background()
	if name, ok, err := RecordConductorEnd(ctx, f.services, sjExecutionEnd(f.lost, "FAILED", sjMachine), sjMachine); err != nil || !ok || name != f.lost {
		t.Fatalf("the end answered %q, %v, %v", name, ok, err)
	}
	if conductor, ok := sjConductor(f.current()); !ok || conductor.ID != f.lost || conductor.Ended == nil || !*conductor.Ended {
		t.Fatalf("the run's conductor is %+v", conductor)
	}
	// Recording it again changes nothing.
	recorded := asJSON(f.record("runs", f.runID))
	if name, ok, err := RecordConductorEnd(ctx, f.services, sjExecutionEnd(f.lost, "ABORTED", sjMachine), sjMachine); err != nil || !ok || name != f.lost {
		t.Fatalf("the end again answered %q, %v, %v", name, ok, err)
	}
	if got := asJSON(f.record("runs", f.runID)); got != recorded {
		t.Errorf("the run changed:\n got %s\nwant %s", got, recorded)
	}
}

// tests/stop-judgement.test.ts > the record of a conductor execution end that the conductor step receives >
// records nothing for a step, the schedule, a change announcement, a running execution or another machine
func TestNothingButAConductorsEndOfTheMachineIsRecorded(t *testing.T) {
	t.Parallel()
	f := sjLostConductor(t, "the record of a conductor execution end that the conductor step receives > records nothing for a step")
	ctx := context.Background()
	before := asJSON(f.record("runs", f.runID))
	step, _ := json.Marshal(map[string]any{"runId": f.runID, "conductor": f.lost, "loop": 0})
	for _, event := range []json.RawMessage{
		step,
		json.RawMessage(`{"scheduledAt":"2026-11-26T07:16:00Z"}`),
		json.RawMessage(`{"source":"milo.control","detail-type":"Milo state changed","detail":{}}`),
		sjExecutionEnd(f.lost, "RUNNING", sjMachine),
	} {
		if name, ok, err := RecordConductorEnd(ctx, f.services, event, sjMachine); err != nil || ok {
			t.Errorf("%s answered %q, %v, %v", event, name, ok, err)
		}
	}
	other := strings.Replace(sjMachine, "milo-conductor", "other", 1)
	if name, ok, err := RecordConductorEnd(ctx, f.services, sjExecutionEnd(f.lost, "FAILED", sjMachine), other); err != nil || ok {
		t.Errorf("another machine's end answered %q, %v, %v", name, ok, err)
	}
	// An end that names a conductor no run names records nothing either.
	if name, ok, err := RecordConductorEnd(ctx, f.services, sjExecutionEnd("another-conductor", "FAILED", sjMachine), sjMachine); err != nil ||
		!ok || name != "another-conductor" {
		t.Errorf("another conductor's end answered %q, %v, %v", name, ok, err)
	}
	if got := asJSON(f.record("runs", f.runID)); got != before {
		t.Errorf("the run changed:\n got %s\nwant %s", got, before)
	}
}

// sjBusyPeriods holds a tick's pass of the control loop with busy before it does anything: the TypeScript
// busyPass's slow reads before any claim.
type sjBusyPeriods struct {
	inner controlhandler.PatternPeriods
	busy  func()
}

func (b sjBusyPeriods) Due(ctx context.Context) error {
	b.busy()
	return b.inner.Due(ctx)
}

// sjBeside stands for the work the control loop runs beside itself: busy, once, as the work the pass waits for
// beside itself (none when busy is nil, as the TypeScript busyPass's beside does nothing).
type sjBeside struct {
	once *sync.Once
	busy func()
}

func (b sjBeside) ObserveAll(context.Context, float64) error {
	if b.busy != nil {
		b.once.Do(b.busy)
	}
	return nil
}

func (sjBeside) ReconcileAll(context.Context, float64) error { return nil }

// waits marks the first wait of the busy work of busyPass.
func (f *sjFixture) waits() { f.busyWaited.Do(func() { close(f.busyWaits) }) }

// busyPass is a dispatcher pass at the clock's time that stays busy: busy runs inside it as its slow work — the
// reads before any claim, or the work it waits for beside itself — and moves the clock as that work takes time.
// Stops are judged beside it every few real milliseconds, standing for the pass's ten seconds.
func (f *sjFixture) busyPass(where string, busy func()) {
	f.t.Helper()
	f.rewireLoop(func(loop *controlhandler.LoopServices) {
		if where == "reads" {
			loop.PatternPeriods = sjBusyPeriods{inner: loop.PatternPeriods, busy: busy}
			loop.FactoryDefinitions = sjBeside{}
		} else {
			loop.FactoryDefinitions = sjBeside{once: &sync.Once{}, busy: busy}
		}
		loop.Tickets = sjBeside{}
	})
	if f.judging == nil {
		f.spyJudgements()
	}
	// The pass waits, as the TypeScript one does, only once busy reached its first wait: there the TypeScript busy
	// work, whose store reads and writes land in the same turn of the event loop, first lets the pass go on.
	sleep := func(_ context.Context, ms float64, _ <-chan struct{}) {
		select {
		case <-f.busyWaits:
		case <-time.After(5 * time.Second):
		}
		f.clock.Add(int64(math.Ceil(ms)))
	}
	answer, err := DispatchPass(context.Background(), f.app(), f.conductors, PassOptions{Now: f.clock.Now, BudgetMS: MS(120_000),
		TelemetryWait: Wait(0), JudgeEvery: Wait(5 * time.Millisecond), Sleep: sleep})
	if err != nil || answer.Status != Dispatched {
		f.t.Fatalf("the busy pass answered %v, %v", answer, err)
	}
}

// judged lets real time pass until the lost conductor alone no longer follows the run; it never fails itself.
// The TypeScript case waits up to 500 ms; the Go services over DynamoDB Local get longer.
func (f *sjFixture) judged() {
	f.waits()
	deadline := time.Now().Add(5 * time.Second)
	for time.Now().Before(deadline) {
		run := f.current()
		if conductor, ok := sjConductor(run); string(run.Status) != "running" || !ok || conductor.ID != f.lost {
			return
		}
		time.Sleep(5 * time.Millisecond)
	}
}

// replacedWithin fails the test unless the run's conductor is a confirmed new one, recorded within the grace of
// stop.
func (f *sjFixture) replacedWithin(run *cstore.RunsClass, stop int64, confirmed bool) {
	f.t.Helper()
	conductor, ok := sjConductor(run)
	if !ok || conductor.ID == f.lost || confirmed && !conductor.Confirmed {
		f.t.Errorf("the run's conductor is %+v (%v), want a confirmed new one", conductor, ok)
	}
	if d := f.replacedAt() - float64(stop); d > TerminationGraceMS {
		f.t.Errorf("replaced %v ms after the stop", d)
	}
}

// replacedAt is when the run's conductor was first recorded as another than the lost one: the update time of the
// earliest such revision. A later write (the new conductor's start confirmed after the test moved the clock on)
// does not move it.
func (f *sjFixture) replacedAt() float64 {
	f.t.Helper()
	var after int64
	for {
		revisions, err := f.store.Revisions(context.Background(), "runs", f.runID, f.projectID, after, store.PageSize)
		if err != nil {
			f.t.Fatal(err)
		}
		for _, raw := range revisions {
			revision := decodedAs[cstore.RunsClass](f.t, "runs", parsedObject(f.t, raw))
			if conductor, ok := sjConductor(revision); ok && conductor.ID != f.lost {
				return revision.UpdatedAt
			}
			after = int64(revision.Revision)
		}
		if len(revisions) < store.PageSize {
			f.t.Fatal("no revision of the run names another conductor")
			return 0
		}
	}
}

// tests/stop-judgement.test.ts > work that has to stop while a busy pass runs > hands work whose allowance ended
// while the pass waited for its background work to a new conductor within the grace
func TestWorkWhoseAllowanceEndedWhileABusyPassWaitedIsHandedToANewConductor(t *testing.T) {
	t.Parallel()
	f := sjLostConductor(t, "work that has to stop while a busy pass runs > hands work whose allowance ended while the pass waited for its background work")
	// The conductor still ran when the pass began; it ends a second before the allowance does.
	f.setRunning(f.lost, true)
	end := f.allowanceEnd(f.running)
	f.clock.Set(end - 52_000)
	// The work the pass waits for beside itself (ticket write-back, definition reads) keeps it busy for 90 seconds,
	// well past the allowance's end and its grace.
	f.busyPass("background", func() {
		f.clock.Set(end - 1_000)
		f.setRunning(f.lost, false)
		f.clock.Set(end + 5_000)
		f.judged()
		f.clock.Set(end + 38_000)
	})
	run := f.current()
	f.replacedWithin(run, end, true)
	if run.UpdatedAt < float64(end) {
		t.Errorf("replaced %v ms before the allowance ended", float64(end)-run.UpdatedAt)
	}
	// Judging started, sent and published nothing new: the same execution is stopped by the new conductor.
	f.nothingStarted()
}

// tests/stop-judgement.test.ts > work that has to stop while a busy pass runs > hands work cancelled while the
// pass waited for its background work to a new conductor within the grace
func TestWorkCancelledWhileABusyPassWaitedForItsBackgroundWorkIsHandedToANewConductor(t *testing.T) {
	t.Parallel()
	f := sjLostConductor(t, "work that has to stop while a busy pass runs > hands work cancelled while the pass waited for its background work")
	var stop int64
	f.busyPass("background", func() {
		// A person cancels five seconds into the wait, which goes on for another minute.
		f.clock.Add(5_000)
		stop = f.cancel()
		f.judged()
		f.clock.Add(60_000)
	})
	f.replacedWithin(f.current(), stop, true)
	f.nothingStarted()
}

// tests/stop-judgement.test.ts > work that has to stop while a busy pass runs > hands work cancelled while the
// pass read tickets and the provider to a new conductor within the grace
func TestWorkCancelledWhileABusyPassReadIsHandedToANewConductor(t *testing.T) {
	t.Parallel()
	f := sjLostConductor(t, "work that has to stop while a busy pass runs > hands work cancelled while the pass read tickets and the provider")
	var stop int64
	// The reads before any claim take 45 seconds; the cancellation comes five seconds into them.
	f.busyPass("reads", func() {
		if stop != 0 {
			return
		}
		f.clock.Add(5_000)
		stop = f.cancel()
		f.judged()
		f.clock.Add(40_000)
	})
	f.replacedWithin(f.current(), stop, false)
	f.nothingStarted()
}

// tests/stop-judgement.test.ts > work that has to stop while a busy pass runs > marks work no conductor can follow
// unconfirmed within its grace while the pass stays busy, and starts nothing
func TestWorkNoConductorCanFollowIsMarkedWithinItsGraceWhileThePassStaysBusy(t *testing.T) {
	t.Parallel()
	f := sjLostConductor(t, "work that has to stop while a busy pass runs > marks work no conductor can follow unconfirmed within its grace")
	f.setFailing(true)
	var stop int64
	f.busyPass("background", func() {
		f.clock.Add(5_000)
		stop = f.cancel()
		// Time passes in steps while the work goes on; the end of the grace comes in the middle of it.
		for range 8 {
			f.clock.Add(5_000)
			f.waits()
			time.Sleep(20 * time.Millisecond)
			// Real time lets the judgement beside the pass come at this instant, however slow the services are.
			f.awaitJudgement(2 * time.Second)
		}
	})
	marked := f.current()
	sjExpect(t, marked, sjRunWant{status: "unknown", stage: "termination_unknown", rounds: 1, cancelRequested: true})
	if d := marked.UpdatedAt - float64(stop); d < 0 || d > TerminationGraceMS {
		t.Errorf("marked %v ms after the cancellation", d)
	}
	f.nothingStarted()
}

// sjHappening is something that happens at a set instant, whether or not a pass runs then: a person cancels,
// say.
type sjHappening struct {
	at   int64
	act  func()
	done bool
}

// sjNotice is a pass a notification starts at at; for an execution end, the conductor step records the
// conductors ended first.
type sjNotice struct {
	at    int64
	ended []string
}

// sjForever is an instant no happening reaches.
const sjForever = math.MaxInt64

// schedule runs the scheduled dispatcher passes, a minute apart from start, each told its scheduled instant, until
// settled or four of them ran, and at each instant of notified a pass of one tick, as the conductor step runs it at
// once. Each happening happens at its instant: inside a pass while that pass waits past it, otherwise between
// passes. No pass starts for a happening: its announcement is lost. meanwhile is what else happens by an instant,
// at instants only known as time goes by: a new conductor's first step, say.
func (f *sjFixture) schedule(start int64, happenings []*sjHappening, settled func() bool, notified []sjNotice, meanwhile func(until int64)) {
	f.t.Helper()
	if meanwhile == nil {
		meanwhile = func(int64) {}
	}
	ctx := context.Background()
	var all []*sjHappening
	var happen func(until int64)
	settling := f.settling()
	sleep := func(ctx context.Context, ms float64, wake <-chan struct{}) {
		until := f.clock.Now() + int64(math.Ceil(ms))
		happen(until)
		// The work beside the pass lands within the wait (see settling).
		settling(ctx, 0, wake)
		f.clock.MoveTo(until)
	}
	// A notification runs its pass of one tick through the conductor step at its instant, whatever the scheduled
	// pass does meanwhile, which holds no lease while it waits between its ticks.
	notices := make([]*sjHappening, len(notified))
	for i, notice := range notified {
		notices[i] = &sjHappening{at: notice.at, act: func() {
			// The conductor step records each execution end it is delivered before the pass the end starts.
			for _, name := range notice.ended {
				if _, _, err := RecordConductorEnd(ctx, f.services, sjExecutionEnd(name, "FAILED", sjMachine), sjMachine); err != nil {
					f.t.Errorf("recording the end of %s failed: %v", name, err)
				}
			}
			if _, err := DispatchPass(ctx, f.landingApp(), f.conductors, PassOptions{Now: f.clock.Now, BudgetMS: MS(0), TelemetryWait: Wait(0),
				Notified: true, Sleep: sleep}); err != nil {
				f.t.Errorf("the notified pass failed: %v", err)
			}
		}}
	}
	all = append(append(all, happenings...), notices...)
	sort.SliceStable(all, func(i, j int) bool { return all[i].at < all[j].at })
	happen = func(until int64) {
		for _, happening := range all {
			if !happening.done && happening.at <= until {
				meanwhile(happening.at)
				f.clock.MoveTo(happening.at)
				happening.done = true
				happening.act()
			}
		}
		meanwhile(until)
	}
	for n := range int64(4) {
		at := start + n*60_000
		happen(at)
		f.clock.MoveTo(at)
		if _, err := DispatchPass(ctx, f.landingApp(), f.conductors, PassOptions{Now: f.clock.Now, BudgetMS: MS(0), TelemetryWait: Wait(0),
			ScheduledAt: MS(at), Sleep: sleep}); err != nil {
			f.t.Fatalf("the scheduled pass at %d failed: %v", at-start, err)
		}
		if settled() {
			return
		}
	}
}

// newConductorSteps are the steps of a conductor that replaced the first one, as its state machine execution
// takes them whatever the dispatcher pass does meanwhile: the first two seconds after it was recorded, and each
// later one ten seconds after the one before answered to continue, until one ends the work, which it does once the
// work has to stop. Its conductor is a confirmed new one, which no execution end has named.
func (f *sjFixture) newConductorSteps() func(until int64) {
	var due *struct {
		conductor string
		at        int64
	}
	return func(until int64) {
		for range 100 {
			run := f.current()
			conductor, ok := sjConductor(run)
			if string(run.Status) != "running" || !ok || conductor.ID == f.lost {
				return
			}
			if due == nil || due.conductor != conductor.ID {
				if !conductor.Confirmed || conductor.Ended != nil {
					f.t.Errorf("the new conductor is %+v, want a confirmed one no end named", conductor)
				}
				due = &struct {
					conductor string
					at        int64
				}{conductor.ID, int64(conductor.Since) + 2_000}
			}
			if due.at > until {
				return
			}
			f.clock.MoveTo(due.at)
			outcome, err := f.services.Runs.Advance(context.Background(), f.runID, conductor.ID, sjStepSliceMS)
			if err != nil {
				f.t.Errorf("the new conductor's step failed: %v", err)
				return
			}
			if outcome.Next == ports.End {
				return
			}
			due.at = f.clock.Now() + 10_000
		}
	}
}

// cancelAt cancels the run at at, keeping the cancellation's instant in stopped.
func (f *sjFixture) cancelAt(at int64, stopped *int64) *sjHappening {
	return &sjHappening{at: at, act: func() { *stopped = f.cancel() }}
}

func (f *sjFixture) stillRunning() bool { return string(f.current().Status) == "running" }

// replacedOrEnded reports whether the run ended or its first conductor no longer follows it.
func (f *sjFixture) replacedOrEnded() bool {
	run := f.current()
	conductor, ok := sjConductor(run)
	return string(run.Status) != "running" || !ok || conductor.ID != f.lost
}

// stoppedByNewConductor is how the work ended once the new conductor's first step stopped it.
func (f *sjFixture) stoppedByNewConductor() *cstore.RunsClass {
	f.t.Helper()
	f.newConductorSteps()(sjForever)
	if started := f.startedConductors(); len(started) != 2 {
		f.t.Errorf("started %v, want the first conductor and a new one", started)
	}
	return f.current()
}

// endedWithin fails the test unless the run ended as status with its round and no conductor within the grace of
// stop.
func (f *sjFixture) endedWithin(run *cstore.RunsClass, status string, stop int64) {
	f.t.Helper()
	sjExpect(f.t, run, sjRunWant{status: status, rounds: 1, noConductor: true})
	if d := run.UpdatedAt - float64(stop); d > TerminationGraceMS {
		f.t.Errorf("ended %v ms after the stop", d)
	}
}

// deadline is by when work whose stop came at stop has to have stopped or been marked unconfirmed: the end of its
// grace, or, when its stop was first judged only after the grace was over — every notice of it was lost, and the
// next scheduled pass's first tick judged it — 30 seconds after that first judgement, as the run records it. It
// answers the first judgement too.
func (f *sjFixture) deadline(run *cstore.RunsClass, stop int64) (judged, deadline float64) {
	f.t.Helper()
	graceEnd := float64(stop) + TerminationGraceMS
	judged = float64(stop)
	if recorded, ok := run.StopJudged.Get(); ok && recorded.Stop == float64(stop) {
		judged = recorded.At
	} else {
		f.t.Errorf("the run records no judgement of its stop at %d: %+v", stop, run.StopJudged)
	}
	if judged < graceEnd {
		return judged, graceEnd
	}
	return judged, judged + TerminationGraceMS
}

// markedByDeadline fails the test unless the cancelled run was marked unconfirmed, its first conductor kept, never
// before the grace of stop was over — its conductor may still run as far as anyone can read — and by its deadline:
// the grace's end, or 30 seconds after a first judgement that came only after it.
func (f *sjFixture) markedByDeadline(stop int64) {
	f.t.Helper()
	marked := f.current()
	sjExpect(f.t, marked, sjRunWant{status: "unknown", stage: "termination_unknown", rounds: 1, cancelRequested: true, conductor: f.lost})
	judged, deadline := f.deadline(marked, stop)
	if d := marked.UpdatedAt - float64(stop); d < TerminationGraceMS {
		f.t.Errorf("marked %v ms after the cancellation, before its grace was over", d)
	}
	if marked.UpdatedAt < judged || marked.UpdatedAt > deadline {
		f.t.Errorf("marked %v ms after the cancellation, want from its first judgement %v ms after it to its deadline %v ms after it",
			marked.UpdatedAt-float64(stop), judged-float64(stop), deadline-float64(stop))
	}
}

// endedByDeadline fails the test unless the work whose stop came at stop ended by its deadline (see deadline) as
// status with its round, no conductor and its execution stopped. A stop first judged after its grace, every notice
// of it lost, gives the new conductor 30 seconds from that judgement to stop the work.
func (f *sjFixture) endedByDeadline(run *cstore.RunsClass, status string, stop int64) {
	f.t.Helper()
	_, deadline := f.deadline(run, stop)
	if run.UpdatedAt > deadline {
		f.t.Errorf("ended %v ms after the stop, its deadline %v ms after it", run.UpdatedAt-float64(stop), deadline-float64(stop))
	}
	sjExpect(f.t, run, sjRunWant{status: status, rounds: 1, noConductor: true})
	workID, _ := f.running.WorkID.Get()
	if f.executing(workID) {
		f.t.Error("the execution still runs")
	}
}

// tests/stop-judgement.test.ts > work that has to stop between passes while no live conductor is known to follow
// it > marks a run cancelled %i ms after a quiet pass at the end of its grace while the running conductors cannot
// be read
func TestARunCancelledAfterAQuietPassIsMarkedAtTheEndOfItsGraceWhileTheConductorsCannotBeRead(t *testing.T) {
	t.Parallel()
	// The cancellation comes this long after a quiet scheduled pass began; its announcement is lost.
	for _, offset := range []int64{5_000, 20_000, 25_000, 29_000, 45_000} {
		t.Run(jsNumber(offset), func(t *testing.T) {
			t.Parallel()
			f := sjLostConductor(t, "work that has to stop between passes while no live conductor is known to follow it > marks a run cancelled "+
				jsNumber(offset)+" ms after a quiet pass")
			f.unreadable()
			start := f.clock.Now()
			var stop int64
			f.schedule(start, []*sjHappening{f.cancelAt(start+offset, &stop)}, func() bool { return !f.stillRunning() }, nil, nil)
			// Its conductor may still run, so it is never marked before the grace is over. The quiet pass ended at once,
			// so the next scheduled pass judges the stop first: marked at the grace's end when that judgement came
			// within it, and otherwise within 30 seconds of that judgement.
			f.markedByDeadline(stop)
			// Judging started, sent and published nothing.
			if got := f.startedConductors(); !sjEqual(got, []string{f.lost}) {
				t.Errorf("started %v", got)
			}
			f.nothingStarted()
		})
	}
}

// tests/stop-judgement.test.ts > work that has to stop between passes while no live conductor is known to follow
// it > stops a run cancelled %i ms after a pass within the grace though its young conductor ended and the
// announcement was lost
func TestARunCancelledAfterAPassIsStoppedWithinTheGraceThoughItsYoungConductorEnded(t *testing.T) {
	t.Parallel()
	// The run's conductor was recorded with the pass, so it is within its takeover delay when the cancellation
	// comes this long after the pass began; the cancellation's announcement is lost.
	for _, offset := range []int64{10_000, 20_000, 40_000} {
		t.Run(jsNumber(offset), func(t *testing.T) {
			t.Parallel()
			f := sjLostConductor(t, "work that has to stop between passes while no live conductor is known to follow it > stops a run cancelled "+
				jsNumber(offset)+" ms after a pass")
			start := f.clock.Now()
			var stop int64
			// The next scheduled pass judges the stop first and gives the work a new conductor, whose first step follows
			// the same execution and ends it by the stop's deadline (see endedByDeadline).
			steps := f.newConductorSteps()
			f.schedule(start, []*sjHappening{f.cancelAt(start+offset, &stop)}, func() bool { return !f.stillRunning() }, nil, steps)
			steps(sjForever)
			if started := f.startedConductors(); len(started) != 2 {
				t.Errorf("started %v", started)
			}
			f.endedByDeadline(f.current(), "cancelled", stop)
			f.nothingStarted()
		})
	}
}

// sjJudging records the clock of every stop judgement a pass makes, as it began, and of those that ended.
type sjJudging struct {
	*runshandler.Runs
	clock *testClock
	mu    sync.Mutex
	at    []int64
	ended []int64
}

func (j *sjJudging) JudgeStops(ctx context.Context, conductors ports.ConductorPort, horizon *float64) (*float64, error) {
	at := j.clock.Now()
	j.mu.Lock()
	j.at = append(j.at, at)
	j.mu.Unlock()
	answer, err := j.Runs.JudgeStops(ctx, conductors, horizon)
	j.mu.Lock()
	j.ended = append(j.ended, at)
	j.mu.Unlock()
	return answer, err
}

func (j *sjJudging) judged() []int64 {
	j.mu.Lock()
	defer j.mu.Unlock()
	return slices.Clone(j.at)
}

// judgedSince reports whether a judgement that began at at or later has ended.
func (j *sjJudging) judgedSince(at int64) bool {
	j.mu.Lock()
	defer j.mu.Unlock()
	return slices.ContainsFunc(j.ended, func(ended int64) bool { return ended >= at })
}

// spyJudgements makes the world's passes judge through a spy.
func (f *sjFixture) spyJudgements() *sjJudging {
	judging := &sjJudging{Runs: f.services.Runs, clock: f.clock}
	f.runs = judging
	f.judging = judging
	return judging
}

// awaitJudgement lets real time pass, up to timeout, until a judgement at the clock's instant or later ended; it
// never fails itself.
func (f *sjFixture) awaitJudgement(timeout time.Duration) {
	at := f.clock.Now()
	deadline := time.Now().Add(timeout)
	for !f.judging.judgedSince(at) && time.Now().Before(deadline) {
		time.Sleep(time.Millisecond)
	}
}

// tests/stop-judgement.test.ts > work that has to stop between passes while no live conductor is known to follow
// it > judges running work its live conductor follows at each tick of its project, holding no lease between ticks
func TestRunningWorkALiveConductorFollowsIsJudgedAtEachTickOfItsProject(t *testing.T) {
	t.Parallel()
	f := sjLostConductor(t, "work that has to stop between passes while no live conductor is known to follow it > judges running work its live conductor follows")
	f.setRunning(f.lost, true)
	judging := f.spyJudgements()
	start := f.clock.Now()
	f.pass()
	// The pass ticks its project once, at its start, and ends then, holding no lease after it: no polling interval
	// is shorter than the schedule's minute, so the next tick comes with the next scheduled pass.
	var instants []int64
	for _, at := range judging.judged() {
		if !slices.Contains(instants, at-start) {
			instants = append(instants, at-start)
		}
	}
	if !slices.Equal(instants, []int64{0}) {
		t.Errorf("judged at %v, want [0]", instants)
	}
	if d := f.clock.Now() - start; d != 0 {
		t.Errorf("the pass ended %d ms after it began, want at once", d)
	}
	// Nothing is taken from the live conductor.
	sjExpect(t, f.current(), sjRunWant{status: "running", conductor: f.lost})
	if got := f.startedConductors(); !sjEqual(got, []string{f.lost}) {
		t.Errorf("started %v", got)
	}
}

// sjLiveConductor is the lost conductor's work whose conductor still runs when the first scheduled pass looks, so
// that pass is quiet and short.
func sjLiveConductor(t *testing.T, name string) *sjFixture {
	f := sjLostConductor(t, name)
	f.setRunning(f.lost, true)
	return f
}

// conductorEnds ends the run's conductor execution at at — its step failed past the retries, say — which starts
// a pass; with unreadable, the running executions cannot be listed from then on.
func (f *sjFixture) conductorEnds(at int64, unreadable bool) *sjHappening {
	return &sjHappening{at: at, act: func() {
		f.setRunning(f.lost, false)
		if unreadable {
			f.unreadable()
		}
	}}
}

const sjQuietPass = "work whose conductor execution ends after a quiet pass, before a stop whose announcement is lost > "

// tests/stop-judgement.test.ts > work whose conductor execution ends after a quiet pass, before a stop whose
// announcement is lost > stops a run whose conductor ended %i ms after the pass and that was cancelled at %i ms
// within the grace
func TestARunWhoseConductorEndedAfterAQuietPassIsStoppedWithinTheGraceOfItsCancellation(t *testing.T) {
	t.Parallel()
	// The conductor ends this long after the quiet pass began, and the cancellation comes later still.
	for _, c := range [][2]int64{{2_000, 5_000}, {5_000, 20_000}, {30_000, 40_000}, {2_000, 55_000}} {
		endsAt, cancelledAt := c[0], c[1]
		t.Run(jsNumber(endsAt)+"-"+jsNumber(cancelledAt), func(t *testing.T) {
			t.Parallel()
			f := sjLiveConductor(t, sjQuietPass+"stops a run whose conductor ended "+jsNumber(endsAt)+
				" ms after the pass and that was cancelled at "+jsNumber(cancelledAt)+" ms within the grace")
			start := f.clock.Now()
			var stop int64
			f.schedule(start, []*sjHappening{f.conductorEnds(start+endsAt, false), f.cancelAt(start+cancelledAt, &stop)},
				f.replacedOrEnded, []sjNotice{{at: start + endsAt}}, f.newConductorSteps())
			// The cancellation's announcement is lost: the next tick judges it, at the latest the next scheduled pass's
			// first, and the new conductor that tick starts ends the work by the stop's deadline.
			f.endedByDeadline(f.stoppedByNewConductor(), "cancelled", stop)
			// Judging started no round and published nothing.
			f.nothingStarted()
		})
	}
}

// tests/stop-judgement.test.ts > work whose conductor execution ends after a quiet pass, before a stop whose
// announcement is lost > stops a run whose conductor ended %i ms after the pass and whose allowance then ends,
// within the grace
func TestARunWhoseConductorEndedAfterAQuietPassIsStoppedWithinTheGraceOfItsAllowance(t *testing.T) {
	t.Parallel()
	for _, endsAt := range []int64{2_000, 5_000} {
		t.Run(jsNumber(endsAt), func(t *testing.T) {
			t.Parallel()
			f := sjLiveConductor(t, sjQuietPass+"stops a run whose conductor ended "+jsNumber(endsAt)+" ms after the pass and whose allowance then ends")
			end := f.allowanceEnd(f.running)
			// The allowance ends 20 seconds after the quiet pass began; nothing announces it.
			start := end - 20_000
			f.clock.Set(start)
			f.schedule(start, []*sjHappening{f.conductorEnds(start+endsAt, false)}, f.replacedOrEnded, []sjNotice{{at: start + endsAt}},
				f.newConductorSteps())
			f.endedWithin(f.stoppedByNewConductor(), "failed", end)
			f.nothingStarted()
		})
	}
}

// tests/stop-judgement.test.ts > work whose conductor execution ends after a quiet pass, before a stop whose
// announcement is lost > marks a run cancelled after its conductor ended at the end of its grace when the running
// conductors then cannot be read
func TestARunCancelledAfterItsConductorEndedIsMarkedAtItsGraceEndWhenTheConductorsCannotBeRead(t *testing.T) {
	t.Parallel()
	f := sjLiveConductor(t, sjQuietPass+"marks a run cancelled after its conductor ended at the end of its grace")
	start := f.clock.Now()
	var stop int64
	f.schedule(start, []*sjHappening{f.conductorEnds(start+5_000, true), f.cancelAt(start+10_000, &stop)},
		func() bool { return !f.stillRunning() }, []sjNotice{{at: start + 5_000}}, nil)
	// Its conductor may still run as far as anyone can read, so it is marked once the grace is over and by the
	// stop's deadline, counted from the next scheduled pass's first judgement when that came after the grace.
	f.markedByDeadline(stop)
	if got := f.startedConductors(); !sjEqual(got, []string{f.lost}) {
		t.Errorf("started %v", got)
	}
	f.nothingStarted()
}

// tests/stop-judgement.test.ts > work whose conductor execution ends after a quiet pass, before a stop whose
// announcement is lost > leaves cancelled work its live conductor follows to it when another conductor’s end starts
// a pass
func TestCancelledWorkItsLiveConductorFollowsIsLeftToItWhenAnotherConductorsEndStartsAPass(t *testing.T) {
	t.Parallel()
	f := sjLiveConductor(t, sjQuietPass+"leaves cancelled work its live conductor follows to it")
	start := f.clock.Now()
	var stop int64
	// Another execution of the machine ends — a handover, say — and starts a pass; this run's conductor runs.
	f.schedule(start, []*sjHappening{f.cancelAt(start+5_000, &stop)}, func() bool { return false },
		[]sjNotice{{at: start + 2_000}, {at: start + 6_000}}, nil)
	f.leftToItsLiveConductor(stop)
}

// leftToItsLiveConductor fails the test unless the stopping work, its grace over, is still left to its first
// conductor, whose own step then stops it.
func (f *sjFixture) leftToItsLiveConductor(stop int64) *cstore.RunsClass {
	f.t.Helper()
	if d := f.clock.Now() - stop; d <= TerminationGraceMS {
		f.t.Errorf("the passes ended %d ms after the cancellation, within its grace", d)
	}
	run := f.current()
	sjExpect(f.t, run, sjRunWant{status: "running", stage: "stopping", conductor: f.lost})
	if got := f.startedConductors(); !sjEqual(got, []string{f.lost}) {
		f.t.Errorf("started %v", got)
	}
	// Its own step stops the work.
	if next := f.advance(f.lost, 5_000); next != ports.End {
		f.t.Errorf("its conductor's step answered %s, want end", next)
	}
	if f.current().Stage == "termination_unknown" {
		dtGraceDeviation(f.t)
	}
	sjExpect(f.t, f.current(), sjRunWant{status: "cancelled", noConductor: true})
	return run
}

const sjStillListed = "work whose conductor execution ended while the running executions still list it > "

// recordsEnd records the run's conductor's end at at, as the conductor step does once the conductor-end rule
// delivers it.
func (f *sjFixture) recordsEnd(at int64) *sjHappening {
	return &sjHappening{at: at, act: func() {
		if name, ok, err := RecordConductorEnd(context.Background(), f.services, sjExecutionEnd(f.lost, "FAILED", sjMachine), sjMachine); err != nil ||
			!ok || name != f.lost {
			f.t.Errorf("the end answered %q, %v, %v", name, ok, err)
		}
	}}
}

// endsListed is the run's conductor's end at at, whose pass knows it — which starts once a pass running then has
// handed over — while the running executions keep listing it for as long as the test runs.
func (f *sjFixture) endsListed(at int64) sjNotice { return sjNotice{at: at, ended: []string{f.lost}} }

// tests/stop-judgement.test.ts > work whose conductor execution ended while the running executions still list it
// > stops a run whose conductor ended %i ms after the pass and that was cancelled at %i ms within the grace
func TestARunWhoseEndedConductorIsStillListedIsStoppedWithinTheGraceOfItsCancellation(t *testing.T) {
	t.Parallel()
	// The conductor ends this long after the quiet pass began, and the cancellation comes later: within the pass its
	// end started, or after it, when only scheduled passes come.
	for _, c := range [][2]int64{{2_000, 5_000}, {5_000, 20_000}, {2_000, 55_000}, {2_000, 110_000}} {
		endsAt, cancelledAt := c[0], c[1]
		t.Run(jsNumber(endsAt)+"-"+jsNumber(cancelledAt), func(t *testing.T) {
			t.Parallel()
			f := sjLiveConductor(t, sjStillListed+"stops a run whose conductor ended "+jsNumber(endsAt)+
				" ms after the pass and that was cancelled at "+jsNumber(cancelledAt)+" ms within the grace")
			start := f.clock.Now()
			var stop int64
			f.schedule(start, []*sjHappening{f.cancelAt(start+cancelledAt, &stop), f.recordsEnd(start + endsAt)}, f.replacedOrEnded,
				[]sjNotice{f.endsListed(start + endsAt)}, f.newConductorSteps())
			// The running executions still list the ended conductor.
			if !f.isRunning(f.lost) {
				t.Error("the running executions no longer list the ended conductor")
			}
			f.endedByDeadline(f.stoppedByNewConductor(), "cancelled", stop)
			f.nothingStarted()
		})
	}
}

// tests/stop-judgement.test.ts > work whose conductor execution ended while the running executions still list it
// > stops a run whose allowance ends after its conductor ended within the grace
func TestARunWhoseAllowanceEndsAfterItsStillListedConductorEndedIsStoppedWithinTheGrace(t *testing.T) {
	t.Parallel()
	f := sjLiveConductor(t, sjStillListed+"stops a run whose allowance ends after its conductor ended within the grace")
	end := f.allowanceEnd(f.running)
	start := end - 20_000
	f.clock.Set(start)
	f.schedule(start, []*sjHappening{f.recordsEnd(start + 2_000)}, f.replacedOrEnded, []sjNotice{f.endsListed(start + 2_000)},
		f.newConductorSteps())
	if !f.isRunning(f.lost) {
		t.Error("the running executions no longer list the ended conductor")
	}
	f.endedWithin(f.stoppedByNewConductor(), "failed", end)
	if n := f.publishes(); n != 0 {
		t.Errorf("%d publications", n)
	}
}

// tests/stop-judgement.test.ts > work whose conductor execution ended while the running executions still list it
// > stops a run cancelled after its conductor ended within the grace although the running executions then cannot
// be read
func TestARunCancelledAfterItsConductorEndedIsStoppedWithinTheGraceThoughTheConductorsCannotBeRead(t *testing.T) {
	t.Parallel()
	f := sjLiveConductor(t, sjStillListed+"stops a run cancelled after its conductor ended within the grace although")
	start := f.clock.Now()
	var stop int64
	// From the conductor's end on, the running executions cannot be listed at all.
	unreadable := &sjHappening{at: start + 5_000, act: f.unreadable}
	// The end is known, so the next tick after the cancellation, whose announcement is lost, gives the work a new
	// conductor instead of waiting out the grace unconfirmed; its first step comes two seconds later.
	steps := f.newConductorSteps()
	f.schedule(start, []*sjHappening{unreadable, f.recordsEnd(start + 5_000), f.cancelAt(start+10_000, &stop)},
		func() bool { return !f.stillRunning() }, []sjNotice{f.endsListed(start + 5_000)}, steps)
	steps(sjForever)
	// The stop is first judged by the next scheduled pass, after its grace. The new conductor has 30 seconds from
	// that judgement to stop the work; but while the running executions cannot be read, the dispatcher cannot tell
	// that conductor follows the work, and may mark its end unconfirmed at once instead — never before the grace is
	// over, and within the same 30 seconds.
	if run := f.current(); string(run.Status) == "unknown" {
		_, deadline := f.deadline(run, stop)
		sjExpect(t, run, sjRunWant{status: "unknown", stage: "termination_unknown", rounds: 1, cancelRequested: true})
		if run.UpdatedAt < float64(stop)+TerminationGraceMS || run.UpdatedAt > deadline {
			t.Errorf("marked %v ms after the stop, its deadline %v ms after it", run.UpdatedAt-float64(stop), deadline-float64(stop))
		}
	} else {
		f.endedByDeadline(run, "cancelled", stop)
	}
	if started := f.startedConductors(); len(started) != 2 || started[0] != f.lost {
		t.Errorf("started %v, want the first conductor and a new one", started)
	}
	if builds := f.builds(); len(builds) != 1 {
		t.Errorf("the runner started %v", builds)
	}
}

// tests/stop-judgement.test.ts > work whose conductor execution ended while the running executions still list it
// > replaces the ended conductor of running work after the takeover delay though the running executions still
// list it
func TestTheEndedConductorOfRunningWorkIsReplacedThoughTheRunningExecutionsStillListIt(t *testing.T) {
	t.Parallel()
	f := sjLiveConductor(t, sjStillListed+"replaces the ended conductor of running work after the takeover delay")
	start := f.clock.Now()
	f.schedule(start, []*sjHappening{f.recordsEnd(start + 2_000)}, func() bool { return false }, []sjNotice{f.endsListed(start + 2_000)}, nil)
	run := f.current()
	if !f.isRunning(f.lost) {
		t.Error("the running executions no longer list the ended conductor")
	}
	conductor, ok := sjConductor(run)
	if string(run.Status) != "running" || !ok || conductor.ID == f.lost {
		t.Fatalf("the run is %s with conductor %+v (%v), want running with a new one", run.Status, conductor, ok)
	}
	if got := f.startedConductors(); !sjEqual(got, []string{f.lost, conductor.ID}) {
		t.Errorf("started %v", got)
	}
	if builds := f.builds(); len(builds) != 1 {
		t.Errorf("the runner started %v", builds)
	}
}

// tests/stop-judgement.test.ts > work whose conductor execution ended while the running executions still list it
// > leaves a run its live conductor follows to it when an execution end names another conductor
func TestARunItsLiveConductorFollowsIsLeftToItWhenAnEndNamesAnotherConductor(t *testing.T) {
	t.Parallel()
	f := sjLiveConductor(t, sjStillListed+"leaves a run its live conductor follows to it when an execution end names another conductor")
	start := f.clock.Now()
	var stop int64
	before, _ := sjConductor(f.current())
	f.schedule(start, []*sjHappening{f.cancelAt(start+5_000, &stop)}, func() bool { return false },
		[]sjNotice{{at: start + 2_000, ended: []string{"another-conductor"}}, {at: start + 6_000, ended: []string{"another-conductor"}}}, nil)
	run := f.leftToItsLiveConductor(stop)
	if conductor, _ := sjConductor(run); conductor.Ended != nil || conductor.Since != before.Since {
		t.Errorf("the conductor is %+v, want the one it had (since %v), no end recorded", conductor, before.Since)
	}
}

// tests/stop-judgement.test.ts > work that has to stop while a busy pass cannot read the running conductors > marks
// work cancelled while the pass waits for its background work at the end of its grace
//
// The TypeScript case runs the pass with its own options on faked timers (vi.useFakeTimers), which keep the clock
// of its waits, its stop watch and its lease renewals alike. The Go pass's stop watch and lease renewals run on real
// time, so the case runs the pass with its default budget and judgement interval and a Sleep that waits for the
// test's clock, which the test moves on in one-second steps; at each step it lets the pass do what it does at that
// instant (until it waits past it, or a judgement at it ended), and the leases are renewed every few real
// milliseconds, as often as the faked renewals came for the clock.
func TestWorkCancelledWhileABusyPassWaitsIsMarkedAtTheEndOfItsGraceWhenTheConductorsCannotBeRead(t *testing.T) {
	t.Parallel()
	f := sjLostConductor(t, "work that has to stop while a busy pass cannot read the running conductors > marks work cancelled while the pass waits")
	f.unreadable()
	// The work the pass waits for beside itself (ticket write-back, definition reads) goes on for minutes.
	release := make(chan struct{})
	f.rewireLoop(func(loop *controlhandler.LoopServices) {
		loop.FactoryDefinitions = sjBeside{once: &sync.Once{}, busy: func() { <-release }}
		loop.Tickets = sjBeside{}
	})
	judging := f.spyJudgements()
	var sleepingUntil atomic.Int64
	sleep := func(ctx context.Context, ms float64, wake <-chan struct{}) {
		until := f.clock.Now() + int64(math.Ceil(ms))
		sleepingUntil.Store(until)
		defer sleepingUntil.Store(0)
		for f.clock.Now() < until {
			select {
			case <-wake:
				return
			case <-ctx.Done():
				return
			case <-time.After(200 * time.Microsecond):
			}
		}
	}
	started := f.clock.Now()
	passed := make(chan error, 1)
	go func() {
		_, err := DispatchPass(context.Background(), f.app(), f.conductors, PassOptions{Now: f.clock.Now, TelemetryWait: Wait(0), Sleep: sleep,
			renew: 2 * time.Millisecond})
		passed <- err
	}()
	ended := false
	// step moves the timers' clock on by a second and lets the pass's work run at the new instant.
	step := func() {
		now := f.clock.Add(1_000)
		deadline := time.Now().Add(5 * time.Second)
		for !ended && time.Now().Before(deadline) {
			select {
			case err := <-passed:
				if err != nil {
					t.Errorf("the pass failed: %v", err)
				}
				ended = true
				return
			default:
			}
			if sleepingUntil.Load() > now || judging.judgedSince(now) {
				return
			}
			time.Sleep(200 * time.Microsecond)
		}
	}
	// A person cancels 73 seconds into the pass, between two judgements of the watch.
	for range 73 {
		step()
	}
	stop := f.cancel()
	if stop-started != 73_000 {
		t.Fatalf("cancelled %d ms into the pass, want 73000", stop-started)
	}
	var marked float64
	for second := 0; second < 45 && marked == 0; second++ {
		step()
		if run := f.current(); string(run.Status) != "running" {
			marked = run.UpdatedAt
		}
	}
	close(release)
	// The pass goes on ticking until a handoff finds the work beside its ticks ended.
	for second := 0; second < 240 && !ended; second++ {
		step()
	}
	if !ended {
		t.Fatal("the pass did not end")
	}
	sjExpect(t, f.current(), sjRunWant{status: "unknown", stage: "termination_unknown", conductor: f.lost})
	// Never before its grace is over, since its conductor may still run, and not a judgement later either.
	if d := marked - float64(stop); d != TerminationGraceMS {
		t.Errorf("marked %v ms after the cancellation, want %d", d, TerminationGraceMS)
	}
	if got := f.startedConductors(); !sjEqual(got, []string{f.lost}) {
		t.Errorf("started %v", got)
	}
	f.nothingStarted()
}
