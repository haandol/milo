package control

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"slices"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	controlhandler "github.com/haandol/milo/server/internal/api/features/control/handler"
	observabilitydomain "github.com/haandol/milo/server/internal/api/features/observability/domain"
	profilehandler "github.com/haandol/milo/server/internal/api/features/profile/handler"
	"github.com/haandol/milo/server/internal/api/features/review/handler/automation"
	runshandler "github.com/haandol/milo/server/internal/api/features/runs/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/api/platform/ports"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	"github.com/haandol/milo/server/internal/api/platform/storage"
	"github.com/haandol/milo/server/internal/api/platform/telemetry"
	"github.com/haandol/milo/server/internal/connectors/events"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/reviewtier"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// This file ports the cases of tests/ticket-steps.test.ts, tests/unconfirmed-outcomes.test.ts,
// tests/merge-approvals.test.ts, tests/agent-trace.test.ts and tests/review-rubric-under-tier.test.ts that call the
// control plane: each starts from the records the TypeScript test had built when it first called it (see
// recorded_test.go) and enacts the rest of the test against the Go services.

// fpRunner is the world's runner as the TypeScript FixtureRunner is: its builds — every execution that is not a
// change run's plan or evaluation phase — are kept apart, and it reads a run's executions again when observe is
// set (the FixtureRunner's optional observe), answering unknown otherwise.
type fpRunner struct {
	*fakeRunner
	// agent, when set, is the AgentCore runner the paths that follow no step reach executions through: the sweep
	// and the reads of an unclear end.
	agent    *runtimeplatform.AgentCoreRunner
	mu       sync.Mutex
	builds   []string
	observe  func(runID string) (runtimeplatform.Observation, error)
	observed []string
}

var _ runtimeplatform.Observer = (*fpRunner)(nil)

func (r *fpRunner) Perform(ctx context.Context, input any, lifecycle *runtimeplatform.Lifecycle) (*runtimeplatform.WorkResult, error) {
	if phase := phaseOf(input); lifecycle != nil && lifecycle.Attach == "" && lifecycle.Started != nil && phase != "plan" && phase != "evaluate" {
		started := lifecycle.Started
		counted := *lifecycle
		counted.Started = func(ctx context.Context, workID string) (float64, error) {
			remaining, err := started(ctx, workID)
			if err == nil {
				r.mu.Lock()
				r.builds = append(r.builds, workID)
				r.mu.Unlock()
			}
			return remaining, err
		}
		lifecycle = &counted
	}
	return r.fakeRunner.Perform(ctx, input, lifecycle)
}

func (r *fpRunner) Sweep(ctx context.Context, followed map[string]bool, olderThanMS int64, collected runtimeplatform.CollectedRounds) error {
	if r.agent != nil {
		return r.agent.Sweep(ctx, followed, olderThanMS, collected)
	}
	return r.fakeRunner.Sweep(ctx, followed, olderThanMS, collected)
}

func (r *fpRunner) Observe(ctx context.Context, runID string, collected runtimeplatform.CollectedRounds) (runtimeplatform.Observation, error) {
	if r.agent != nil {
		return r.agent.Observe(ctx, runID, collected)
	}
	r.mu.Lock()
	hook := r.observe
	r.observed = append(r.observed, runID)
	r.mu.Unlock()
	if hook == nil {
		return runtimeplatform.Unknown, nil
	}
	return hook(runID)
}

func (r *fpRunner) setObserve(hook func(runID string) (runtimeplatform.Observation, error)) {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.observe = hook
}

func (r *fpRunner) buildsSoFar() []string {
	r.mu.Lock()
	defer r.mu.Unlock()
	return slices.Clone(r.builds)
}

func (r *fpRunner) observedSoFar() []string {
	r.mu.Lock()
	defer r.mu.Unlock()
	return slices.Clone(r.observed)
}

// fpCase is a world seeded with the records a recorded TypeScript test began a call with, on its clock.
type fpCase struct {
	*world
	t        *testing.T
	recorded *recordedTestCase
	runner   *fpRunner
}

// fpOpen seeds a world of options with the records the recorded test name began its n-th call named call with,
// its clock at that call's start.
func fpOpen(t *testing.T, name, call string, n int, options worldOptions) *fpCase {
	t.Helper()
	recorded := recordedTest(t, name)
	first := recorded.call(t, call, n)
	runner := &fpRunner{}
	configure := options.Configure
	options.Now = first.Now
	options.Configure = func(d *platform.Dependencies) {
		runner.fakeRunner = d.Runner.(*fakeRunner)
		// The TypeScript FixtureRunner has no sweep of its own.
		runner.canSweep = false
		d.Runner = runner
		if configure != nil {
			configure(d)
		}
	}
	w := newWorld(t, options)
	seedState(t, w.store, recordedFixture(t), first)
	return &fpCase{world: w, t: t, recorded: recorded, runner: runner}
}

// one is the only stored record of the kind that holds; the test fails otherwise.
func (c *fpCase) one(kind store.Kind, holds func(record *jsjson.Object) bool) *jsjson.Object {
	c.t.Helper()
	var found []*jsjson.Object
	for _, record := range c.list(kind) {
		if holds == nil || holds(record) {
			found = append(found, record)
		}
	}
	if len(found) != 1 {
		c.t.Fatalf("%d %s records hold, want one", len(found), kind)
	}
	return found[0]
}

// actor is the installation's operator.
func (c *fpCase) actor() *cstore.User {
	c.t.Helper()
	return c.user(textAt(c.one("users", func(user *jsjson.Object) bool { return member(user, "operator") == true }), "id"))
}

// portAnswer is the first answer the recorded test's port call of the operation gave that holds; nil for none.
func (c *fpCase) portAnswer(port, operation string, holds func(args []any, answer any) bool) json.RawMessage {
	for _, call := range c.recorded.Calls {
		for _, p := range call.Ports {
			if p.Port != port || p.Operation != operation || p.Failure != nil || len(p.Answer) == 0 || string(p.Answer) == "null" {
				continue
			}
			args, _ := jsjson.ParseBytes(p.Args)
			list, _ := args.([]any)
			answer, _ := jsjson.ParseBytes(p.Answer)
			if holds == nil || holds(list, answer) {
				return p.Answer
			}
		}
	}
	return nil
}

// recordedAnswer is the recorded answer of the port operation decoded into T; the test fails without one.
func fpRecordedAnswer[T any](c *fpCase, port, operation string) *T {
	c.t.Helper()
	raw := c.portAnswer(port, operation, nil)
	if raw == nil {
		c.t.Fatalf("the recorded test made no %s.%s call that answered", port, operation)
	}
	var out T
	if err := json.Unmarshal(raw, &out); err != nil {
		c.t.Fatal(err)
	}
	return &out
}

// answerSource answers the source provider's probe and snapshot, and its publication when the test published, as
// the TypeScript fixture's source answered them.
func (c *fpCase) answerSource() {
	c.t.Helper()
	probe := fpRecordedAnswer[sourceport.ProbeResult](c, "source", "probe")
	c.source.on("probe", func(...any) (any, error) {
		copied := *probe
		return &copied, nil
	})
	snapshot := fpRecordedAnswer[rt.RuntimeSnapshot](c, "source", "snapshot")
	c.source.on("snapshot", func(...any) (any, error) {
		copied := *snapshot
		return &copied, nil
	})
	if c.portAnswer("source", "publish", nil) != nil {
		pull := fpRecordedAnswer[cstore.RemotePull](c, "source", "publish")
		c.source.on("publish", func(...any) (any, error) {
			copied := *pull
			return &copied, nil
		})
	}
}

// answerWork answers the runner's work as the TypeScript fixture runner answered the same phase of it: a change
// run's plan, build and evaluation.
func (c *fpCase) answerWork() {
	c.t.Helper()
	answers := map[string]json.RawMessage{}
	for _, phase := range []string{"plan", "build", "evaluate"} {
		answers[phase] = c.portAnswer("runner", "perform", func(args []any, _ any) bool {
			return len(args) > 0 && textAt(args[0], "phase") == phase
		})
	}
	c.runner.respond = func(_ context.Context, input any, workID string) (*runtimeplatform.WorkResult, error) {
		raw := answers[phaseOf(input)]
		if raw == nil {
			return nil, &runtimeplatform.InfrastructureFailure{Code: domain.ToolUnavailable}
		}
		return fpWorkResult(c.t, raw, workID), nil
	}
}

// fpWorkResult is a recorded work result as the runtime contract reads it, from the execution workID.
func fpWorkResult(t *testing.T, raw json.RawMessage, workID string) *runtimeplatform.WorkResult {
	t.Helper()
	object := parsedObject(t, raw)
	object.Delete("workId")
	var result rt.RuntimeWorkResult
	if err := rt.Decode("runtimeWorkResult", jsjson.MustStringify(object), &result); err != nil {
		t.Error(err)
		return nil
	}
	return &runtimeplatform.WorkResult{RuntimeWorkResult: result, WorkID: workID}
}

// advance is a step of the run's conductor.
func (c *fpCase) advance(runID, conductor string, sliceMS int64) ports.Next {
	c.t.Helper()
	outcome, err := c.services.Runs.Advance(context.Background(), runID, conductor, sliceMS)
	if err != nil {
		c.t.Fatalf("the step of %s failed: %v", conductor, err)
	}
	return outcome.Next
}

// firstStep is the conductor's first step, which starts the work's round and leaves it running: a step of 50 ms,
// as the TypeScript test takes, and while that slice ended before the round's build started, another of twice the
// slice — the Go services reach the runner through the store in real time, where the TypeScript fixture's store
// and ports answered at once.
func (c *fpCase) firstStep(runID, conductor string) {
	c.t.Helper()
	for slice := int64(50); slice <= 6_400; slice *= 2 {
		if next := c.advance(runID, conductor, slice); next != ports.Continue {
			c.t.Fatalf("the first step answered %s, want continue", next)
		}
		if run := c.record("runs", runID); textAt(run, "status") == "running" && member(run, "rounds") == 1.0 {
			return
		}
	}
	c.t.Fatalf("no step started the round: %s", asJSON(c.record("runs", runID)))
}

// sleep is a pass's Sleep on the world's clock: a wait that a read beside the ticks ends — one that answers at once,
// as the TypeScript fixture's tracker does — ends without the clock moving; any other moves the clock by what it
// waits.
func (c *fpCase) sleep(ctx context.Context, ms float64, wake <-chan struct{}) {
	until := c.clock.Now() + int64(ms)
	// A wake already given when the wait begins (a read that landed before it) ends nothing early: the wait moves
	// the clock, as the TypeScript fixture's sleep does, so a pass that keeps finding its session due still reaches
	// its handoff instead of waiting at the same instant forever.
	select {
	case <-wake:
		c.clock.MoveTo(until)
		return
	default:
	}
	if wake != nil {
		timer := time.NewTimer(fpLandingWait)
		defer timer.Stop()
		select {
		case <-wake:
			return
		case <-ctx.Done():
			return
		case <-timer.C:
		}
	}
	c.clock.MoveTo(until)
}

// fpLandingWait is how long, in real time, a pass's sleep waits for a read beside the ticks to land.
const fpLandingWait = 250 * time.Millisecond

// cancel cancels the run as the operator.
func (c *fpCase) cancel(runID string) *jsjson.Object {
	c.t.Helper()
	run := c.record("runs", runID)
	revision, _ := run.Number("revision")
	answer, err := c.services.Runs.Cancel(context.Background(), c.actor(), textAt(run, "projectId"), runID, revision)
	if err != nil {
		c.t.Fatalf("the cancellation failed: %v", err)
	}
	return parsedObject(c.t, answer)
}

// fpMatches reports every member of want that the record does not hold, each compared as JSON.
func fpMatches(t *testing.T, what string, record *jsjson.Object, want map[string]any) {
	t.Helper()
	for key, value := range want {
		var got any
		if record != nil {
			got, _ = record.Get(key)
		}
		if asJSON(got) != asJSON(value) {
			t.Errorf("%s %s is %s, want %s", what, key, asJSON(got), asJSON(value))
		}
	}
}

// ---- tests/ticket-steps.test.ts
//
// Known deviation, left failing: where the TypeScript test takes the conductor's next step only after a pass that
// ran on for 50 s past the stop (a hold or a terminal ticket), so after the stop's 30-second termination grace, the
// TypeScript runs service still stops the followed execution and ends the work held or cancelled — its fixture
// runner answers the cancellation before the grace timer of 0 ms fires — while the Go runs service
// (runshandler.Runs.execute, run_execution.go) lets that already-ended grace win and records the end as unconfirmed
// (unknown in termination_unknown).

// fpTracker is the ticket-steps tests' Tracker: it answers a read by id with the tickets it still has.
type fpTracker struct {
	mu      sync.Mutex
	tickets map[string]events.Ticket
	// read, when set, sees every read after it was answered.
	read func(at int64)
}

func fpTicket(state string) events.Ticket {
	identifier, priority, created := "ABC-7", 2.0, 500.0
	return events.Ticket{Identifier: &identifier, State: &state, Labels: []string{"milo"}, Priority: &priority, CreatedAt: &created}
}

func (f *fpTracker) set(objectID string, ticket *events.Ticket) {
	f.mu.Lock()
	defer f.mu.Unlock()
	if ticket == nil {
		delete(f.tickets, objectID)
		return
	}
	f.tickets[objectID] = *ticket
}

// install answers the world's tracker reads from the tickets.
func (f *fpTracker) install(c *fpCase) {
	c.tracker.mu.Lock()
	defer c.tracker.mu.Unlock()
	c.tracker.fetch = func(objectIDs []string) ([]events.IncomingEvent, error) {
		f.mu.Lock()
		var out []events.IncomingEvent
		for _, objectID := range objectIDs {
			ticket, ok := f.tickets[objectID]
			if !ok {
				continue
			}
			ticket.Labels = slices.Clone(ticket.Labels)
			var event events.IncomingEvent
			url := "https://github.com/team/repository/issues/7"
			event.ObjectID, event.Revision, event.OccurredAt, event.Kind = objectID, "r", 1, "updated"
			event.Title, event.Body, event.URL = "Fix guide", "Fix the spelling.", &url
			event.Ticket = &ticket
			out = append(out, event)
		}
		read := f.read
		f.mu.Unlock()
		if read != nil {
			read(c.clock.Now())
		}
		return out, nil
	}
}

// fpFollowing is the ticket-steps tests' followed round: a ticket's code work whose first pass, started by the
// schedule, claimed it, and whose conductor's first step started its build, which the runner holds.
type fpFollowing struct {
	*fpCase
	tracker   *fpTracker
	request   string
	queued    string
	conductor string
	// stopped is the run as the unconfirmed setup left it.
	stopped *jsjson.Object
}

func fpFollow(t *testing.T, name string) *fpFollowing {
	t.Helper()
	c := fpOpen(t, name, "dispatchPass", 0, worldOptions{})
	f := &fpFollowing{fpCase: c, tracker: &fpTracker{tickets: map[string]events.Ticket{}}}
	f.tracker.install(c)
	c.answerSource()
	c.answerWork()
	request := c.one("requests", nil)
	f.request = textAt(request, "id")
	f.queued = textAt(c.one("runs", func(run *jsjson.Object) bool { return textAt(run, "kind") == "change" }), "id")
	ticket := fpTicket("In Progress")
	f.tracker.set(textAt(request, "source", "objectId"), &ticket)
	c.runner.hold()
	// The recorded call began once the clock had moved a poll interval on.
	f.passNow()
	f.conductor = textAt(f.record("runs", f.queued), "conductor", "id")
	if f.conductor == "" {
		t.Fatal("the first pass gave the work no conductor")
	}
	f.firstStep(f.queued, f.conductor)
	fpMatches(t, "the followed run", f.record("runs", f.queued), map[string]any{"status": "running", "rounds": 1.0})
	return f
}

// passNow is one scheduled pass at the clock's instant; its sleeps move the clock.
func (f *fpFollowing) passNow() {
	f.t.Helper()
	if answer, err := f.pass(PassOptions{BudgetMS: MS(0), Sleep: f.sleep}); err != nil || answer.Status != Dispatched {
		f.t.Fatalf("the pass answered %v, %v", answer, err)
	}
}

// schedPass is one scheduled pass, a poll interval (60 seconds by default) after the last one.
func (f *fpFollowing) schedPass() {
	f.t.Helper()
	f.clock.Add(60_000)
	f.passNow()
}

func (f *fpFollowing) setTicket(state string) {
	ticket := fpTicket(state)
	f.tracker.set("701", &ticket)
}

func (f *fpFollowing) hold() any { return member(f.record("requests", f.request), "hold") }
func (f *fpFollowing) run() *jsjson.Object {
	return f.record("runs", f.queued)
}

// tests/ticket-steps.test.ts > a followed round whose ticket changes > stops at its next step once the ticket left
// the active states, and continues once it is back
func TestAFollowedRoundStopsAtItsNextStepOnceItsTicketLeftTheActiveStatesAndContinuesOnceBack(t *testing.T) {
	t.Parallel()
	f := fpFollow(t, "stops at its next step once the ticket left the active states, and continues once it is back")
	f.setTicket("Backlog")
	f.schedPass()
	if reason := textAt(f.hold(), "reason"); reason != "inactive" {
		t.Fatalf("hold %s, want inactive", asJSON(f.hold()))
	}
	// The conductor's next step sees the stop intent and ends the work as held, keeping its usage.
	if next := f.advance(f.queued, f.conductor, 5_000); next != ports.End {
		t.Fatalf("the step answered %s, want end", next)
	}
	if textAt(f.run(), "stage") == "termination_unknown" {
		dtGraceDeviation(t)
	}
	fpMatches(t, "the held run", f.run(), map[string]any{"status": "cancelled", "stage": "held", "rounds": 1.0})
	if builds := f.runner.buildsSoFar(); len(builds) != 1 {
		t.Fatalf("%d builds started, want 1", len(builds))
	}
	// Back in an active state: the same run is claimed again by a new conductor within its allowance.
	f.setTicket("In Progress")
	f.runner.release()
	f.schedPass()
	if hold := f.hold(); hold != nil {
		t.Fatalf("hold %s, want none", asJSON(hold))
	}
	resumed := f.run()
	conductor := textAt(resumed, "conductor", "id")
	if textAt(resumed, "status") != "running" || conductor == "" || conductor == f.conductor {
		t.Fatalf("resumed %s", asJSON(resumed))
	}
	if next := f.advance(f.queued, conductor, 5_000); next != ports.End {
		t.Fatalf("the new conductor's step answered %s, want end", next)
	}
	finished := f.run()
	if status := textAt(finished, "status"); status != "completed" && status != "awaiting_external" {
		t.Fatalf("finished %s", status)
	}
	fpMatches(t, "the finished run", finished, map[string]any{"rounds": 2.0})
}

// tests/ticket-steps.test.ts > a followed round whose ticket changes > is read again at the next tick of its project,
// so a move out of the active states stops it within the 30-second polling interval. The project polls every 60
// seconds now, the shortest interval (the profile contract's floor), and its next tick is the next scheduled pass's.
func TestAFollowedRoundIsReadAgainAtTheNextTickOfItsProject(t *testing.T) {
	t.Parallel()
	f := fpFollow(t, "is read again at the next tick of its project, so a move out of the active states stops it")
	project := f.record("projects", textAt(f.record("requests", f.request), "projectId"))
	projectID, profileID := textAt(project, "id"), textAt(project, "profileId")
	id := profilehandler.FactoryDefinitionRecordID(projectID)
	entity, err := f.services.Ctx.Entity(projectID, id)
	if err != nil {
		t.Fatal(err)
	}
	probe := fpRecordedAnswer[sourceport.ProbeResult](f.fpCase, "source", "probe")
	definition := entity.Object()
	for _, pair := range [][2]any{{"goal", "product"}, {"path", "MILO.md"}, {"commit", probe.BranchSHA},
		{"digest", "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}, {"status", "applied"},
		{"problems", []any{}}, {"profileId", profileID}, {"activeProfileId", profileID}, {"observedAt", float64(f.clock.Now())},
		{"operations", jsjson.Obj("pollIntervalMs", 60_000.0, "maxConcurrent", nil, "maxConcurrentByState", jsjson.Obj(),
			"stallMs", nil, "turnTimeoutMs", nil, "readTimeoutMs", nil)}} {
		definition.Set(pair[0].(string), pair[1])
	}
	if existing := f.record("factoryDefinitions", id); existing != nil {
		revision, _ := existing.Number("revision")
		definition.Set("revision", revision)
	}
	f.put("factoryDefinitions", definition)
	var (
		mu      sync.Mutex
		reads   []int64
		movedAt int64 = -1
	)
	f.tracker.read = func(at int64) {
		mu.Lock()
		defer mu.Unlock()
		reads = append(reads, at)
		// A person moves the ticket to Backlog right after the pass's first read.
		if movedAt < 0 {
			movedAt = at
			ticket := fpTicket("Backlog")
			f.tracker.set("701", &ticket)
		}
	}
	f.schedPass()
	f.schedPass()
	mu.Lock()
	seen := slices.Clone(reads)
	mu.Unlock()
	// Each pass ticks the project once, a polling interval apart; nothing tells Milo of the move.
	if len(seen) < 2 {
		t.Fatalf("reads at %v, want two at least", seen)
	}
	for i := 1; i < len(seen); i++ {
		if seen[i]-seen[i-1] > 60_000 {
			t.Fatalf("reads at %v are more than a polling interval apart", seen)
		}
	}
	if seen[1]-movedAt > 60_000 {
		t.Fatalf("the move at %d was read at %d", movedAt, seen[1])
	}
	if reason := textAt(f.hold(), "reason"); reason != "inactive" {
		t.Fatalf("hold %s, want inactive", asJSON(f.hold()))
	}
	fpMatches(t, "the run", f.run(), map[string]any{"cancelRequested": true})
	if next := f.advance(f.queued, f.conductor, 5_000); next != ports.End {
		t.Fatalf("the step answered %s, want end", next)
	}
	if textAt(f.run(), "stage") == "termination_unknown" {
		dtGraceDeviation(t)
	}
	fpMatches(t, "the held run", f.run(), map[string]any{"status": "cancelled", "stage": "held", "rounds": 1.0})
	f.runner.release()
}

// tests/ticket-steps.test.ts > a followed round whose ticket changes > stops when its ticket is deleted, and
// continues if the ticket is seen again
func TestAFollowedRoundStopsWhenItsTicketIsDeletedAndContinuesIfItIsSeenAgain(t *testing.T) {
	t.Parallel()
	f := fpFollow(t, "stops when its ticket is deleted, and continues if the ticket is seen again")
	f.tracker.set("701", nil)
	f.schedPass()
	if reason := textAt(f.hold(), "reason"); reason != "missing" {
		t.Fatalf("hold %s, want missing", asJSON(f.hold()))
	}
	if next := f.advance(f.queued, f.conductor, 5_000); next != ports.End {
		t.Fatalf("the step answered %s, want end", next)
	}
	if textAt(f.run(), "stage") == "termination_unknown" {
		dtGraceDeviation(t)
	}
	fpMatches(t, "the held run", f.run(), map[string]any{"status": "cancelled", "stage": "held"})
	f.setTicket("In Progress")
	f.schedPass()
	if hold := f.hold(); hold != nil {
		t.Fatalf("hold %s, want none", asJSON(hold))
	}
	fpMatches(t, "the run", f.run(), map[string]any{"status": "running"})
	f.runner.release()
}

// tests/ticket-steps.test.ts > a followed round whose ticket changes > keeps running when a person moves the ticket
// back to another active state
func TestAFollowedRoundKeepsRunningWhenItsTicketMovesToAnotherActiveState(t *testing.T) {
	t.Parallel()
	f := fpFollow(t, "keeps running when a person moves the ticket back to another active state")
	f.setTicket("Todo")
	f.schedPass()
	request := f.record("requests", f.request)
	if hold := member(request, "hold"); hold != nil {
		t.Fatalf("hold %s, want none", asJSON(hold))
	}
	if state := textAt(request, "ticket", "state"); state != "Todo" {
		t.Fatalf("ticket state %q, want Todo", state)
	}
	f.runner.release()
	if next := f.advance(f.queued, f.conductor, 5_000); next != ports.End {
		t.Fatalf("the step answered %s, want end", next)
	}
	if status := textAt(f.run(), "status"); status != "completed" && status != "awaiting_external" {
		t.Fatalf("status %s", status)
	}
}

// tests/ticket-steps.test.ts > a followed round whose ticket changes > stops when the ticket moves back to a state
// the profile does not select
func TestAFollowedRoundStopsWhenItsTicketMovesToAStateTheProfileDoesNotSelect(t *testing.T) {
	t.Parallel()
	f := fpFollow(t, "stops when the ticket moves back to a state the profile does not select")
	f.setTicket("Todo")
	f.schedPass()
	if reason := textAt(f.hold(), "reason"); reason != "inactive" {
		t.Fatalf("hold %s, want inactive", asJSON(f.hold()))
	}
	if next := f.advance(f.queued, f.conductor, 5_000); next != ports.End {
		t.Fatalf("the step answered %s, want end", next)
	}
	if textAt(f.run(), "stage") == "termination_unknown" {
		dtGraceDeviation(t)
	}
	fpMatches(t, "the held run", f.run(), map[string]any{"status": "cancelled", "stage": "held"})
	f.runner.release()
}

// tests/ticket-steps.test.ts > a followed round whose ticket changes > cancels the work once the ticket reaches a
// terminal state, never starting it again
func TestAFollowedRoundIsCancelledOnceItsTicketReachesATerminalState(t *testing.T) {
	t.Parallel()
	f := fpFollow(t, "cancels the work once the ticket reaches a terminal state, never starting it again")
	f.setTicket("Done")
	f.schedPass()
	if state := textAt(f.record("requests", f.request), "state"); state != "cancelled" {
		t.Fatalf("request state %s, want cancelled", state)
	}
	if next := f.advance(f.queued, f.conductor, 5_000); next != ports.End {
		t.Fatalf("the step answered %s, want end", next)
	}
	if textAt(f.run(), "stage") == "termination_unknown" {
		dtGraceDeviation(t)
	}
	fpMatches(t, "the run", f.run(), map[string]any{"status": "cancelled"})
	f.schedPass()
	if builds := f.runner.buildsSoFar(); len(builds) != 1 {
		t.Fatalf("%d builds started, want 1", len(builds))
	}
	f.runner.release()
}

// fpUnconfirmed is the held-work tests' setup: a followed round whose runtime can no longer be followed when a
// person moves its ticket to Backlog, so the hold asks it to stop and its end stays unconfirmed; end is what
// reading its execution again shows.
func fpUnconfirmed(t *testing.T, name string) (*fpFollowing, *fpObservation) {
	t.Helper()
	f := fpFollow(t, name)
	f.conductors.end(f.conductor)
	f.conductors.mu.Lock()
	f.conductors.failing = true
	f.conductors.mu.Unlock()
	f.setTicket("Backlog")
	f.schedPass()
	if reason := textAt(f.hold(), "reason"); reason != "inactive" {
		t.Fatalf("hold %s, want inactive", asJSON(f.hold()))
	}
	f.schedPass()
	f.stopped = f.run()
	fpMatches(t, "the stopped run", f.stopped, map[string]any{"status": "unknown", "stage": "termination_unknown",
		"cancelRequested": true, "stoppedByHold": true, "rounds": 1.0})
	f.conductors.mu.Lock()
	f.conductors.failing = false
	f.conductors.mu.Unlock()
	end := &fpObservation{shows: runtimeplatform.Unknown}
	f.runner.setObserve(end.observe)
	return f, end
}

// fpObservation is what reading a run's executions again shows.
type fpObservation struct {
	mu    sync.Mutex
	shows runtimeplatform.Observation
	err   error
}

func (o *fpObservation) show(shows runtimeplatform.Observation) {
	o.mu.Lock()
	defer o.mu.Unlock()
	o.shows = shows
}

func (o *fpObservation) observe(string) (runtimeplatform.Observation, error) {
	o.mu.Lock()
	defer o.mu.Unlock()
	return o.shows, o.err
}

// changes are the change runs of the request's project.
func (f *fpFollowing) changes() []*jsjson.Object {
	var out []*jsjson.Object
	for _, run := range f.list("runs") {
		if textAt(run, "kind") == "change" {
			out = append(out, run)
		}
	}
	return out
}

// tests/ticket-steps.test.ts > held work whose end is not confirmed yet > continues the same run once its end shows
// after the ticket came back
func TestHeldWorkContinuesTheSameRunOnceItsEndShowsAfterTheTicketCameBack(t *testing.T) {
	t.Parallel()
	f, end := fpUnconfirmed(t, "continues the same run once its end shows after the ticket came back")
	// The ticket is back while the end is still unconfirmed: the hold ends, and nothing can resume yet.
	f.setTicket("In Progress")
	f.schedPass()
	if hold := f.hold(); hold != nil {
		t.Fatalf("hold %s, want none", asJSON(hold))
	}
	fpMatches(t, "the run", f.run(), map[string]any{"status": "unknown", "stage": "termination_unknown"})
	// The end shows on a later pass: the run continues within its allowance instead of looking cancelled.
	end.show(runtimeplatform.Ended)
	f.schedPass()
	resumed := f.run()
	if status := textAt(resumed, "status"); status != "queued" && status != "running" {
		t.Fatalf("resumed %s", status)
	}
	activeMS, _ := f.stopped.Get("activeMs")
	fpMatches(t, "the resumed run", resumed, map[string]any{"rounds": 1.0, "cancelRequested": false, "stoppedByHold": false,
		"activeMs": activeMS, "resumedBy": []any{f.actor().ID}})
	if changes := f.changes(); len(changes) != 1 {
		t.Fatalf("%d change runs, want 1", len(changes))
	}
	f.runner.release()
}

// tests/ticket-steps.test.ts > held work whose end is not confirmed yet > ends held once its end shows while the hold
// lasts, and continues when the ticket is back
func TestHeldWorkEndsHeldOnceItsEndShowsAndContinuesWhenTheTicketIsBack(t *testing.T) {
	t.Parallel()
	f, end := fpUnconfirmed(t, "ends held once its end shows while the hold lasts, and continues when the ticket is back")
	end.show(runtimeplatform.Ended)
	f.schedPass()
	if textAt(f.run(), "stage") == "termination_unknown" {
		dtGraceDeviation(t)
	}
	fpMatches(t, "the held run", f.run(), map[string]any{"status": "cancelled", "stage": "held", "rounds": 1.0})
	f.setTicket("In Progress")
	f.schedPass()
	if hold := f.hold(); hold != nil {
		t.Fatalf("hold %s, want none", asJSON(hold))
	}
	resumed := f.run()
	if status := textAt(resumed, "status"); status != "queued" && status != "running" {
		t.Fatalf("resumed %s", status)
	}
	activeMS, _ := f.stopped.Get("activeMs")
	fpMatches(t, "the resumed run", resumed, map[string]any{"rounds": 1.0, "cancelRequested": false, "activeMs": activeMS})
	if changes := f.changes(); len(changes) != 1 {
		t.Fatalf("%d change runs, want 1", len(changes))
	}
	f.runner.release()
}

// tests/ticket-steps.test.ts > held work whose end is not confirmed yet > ends cancelled when its owner cancels it
// after the hold stopped it, and the ticket's return does not resume it
func TestHeldWorkItsOwnerCancelsEndsCancelledAndTheTicketsReturnDoesNotResumeIt(t *testing.T) {
	t.Parallel()
	f, end := fpUnconfirmed(t, "ends cancelled when its owner cancels it after the hold stopped it")
	f.cancel(f.queued)
	fpMatches(t, "the cancelled run", f.run(), map[string]any{"status": "unknown", "cancelRequested": true, "stoppedByHold": false})
	f.setTicket("In Progress")
	end.show(runtimeplatform.Ended)
	f.schedPass()
	f.schedPass()
	if hold := f.hold(); hold != nil {
		t.Fatalf("hold %s, want none", asJSON(hold))
	}
	fpMatches(t, "the run", f.run(), map[string]any{"status": "cancelled", "stage": "cancelled", "rounds": 1.0})
	f.runner.release()
}

// tests/ticket-steps.test.ts > a dispatcher pass > reads tickets again before it claims, so work whose ticket
// closed since the last pass never starts
func TestADispatcherPassReadsTicketsAgainBeforeItClaims(t *testing.T) {
	t.Parallel()
	c := fpOpen(t, "reads tickets again before it claims, so work whose ticket closed since the last pass never starts",
		"dispatchPass", 0, worldOptions{})
	tracker := &fpTracker{tickets: map[string]events.Ticket{}}
	tracker.install(c)
	c.answerSource()
	queued := textAt(c.one("runs", func(run *jsjson.Object) bool { return textAt(run, "kind") == "change" }), "id")
	// The ticket was closed after the work was queued and before the next pass.
	done := fpTicket("Done")
	tracker.set(textAt(c.one("requests", nil), "source", "objectId"), &done)
	if answer, err := c.pass(PassOptions{BudgetMS: MS(0)}); err != nil || answer.Status != Dispatched {
		t.Fatalf("the pass answered %v, %v", answer, err)
	}
	if starts := c.conductors.started(); len(starts) != 0 {
		t.Fatalf("conductors started %v, want none", starts)
	}
	fpMatches(t, "the run", c.record("runs", queued), map[string]any{"status": "cancelled"})
}

// ---- tests/unconfirmed-outcomes.test.ts

// fpConfirmCounter counts the confirmations of unclear ends a pass asks the runs service for.
type fpConfirmCounter struct {
	passRuns
	mu    sync.Mutex
	calls int
}

func (c *fpConfirmCounter) ConfirmEnds(ctx context.Context) error {
	c.mu.Lock()
	c.calls++
	c.mu.Unlock()
	return c.passRuns.ConfirmEnds(ctx)
}

func (c *fpConfirmCounter) count() int {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.calls
}

// fpUnclear is the unconfirmed-outcomes tests' setup: code work cancelled while its round ran and no conductor
// could follow it, so its end was never confirmed; the installation has one place, which it holds, and other
// work waits for it.
type fpUnclear struct {
	*fpCase
	project, request string
	unknown          *jsjson.Object
	waiting          string
	end              *fpObservation
	// builds are the builds started by the end of the setup.
	builds []string
	// reads is how many reads of executions the runner had answered by the end of the setup.
	reads int
}

func fpUnconfirmedEnd(t *testing.T, name string) *fpUnclear {
	t.Helper()
	c := fpOpen(t, name, "runs.advance", 0, worldOptions{Concurrency: 1})
	c.answerSource()
	c.answerWork()
	f := &fpUnclear{fpCase: c, end: &fpObservation{shows: runtimeplatform.Unknown}}
	run := c.one("runs", func(run *jsjson.Object) bool { return textAt(run, "kind") == "change" })
	queued, conductor := textAt(run, "id"), textAt(run, "conductor", "id")
	f.project, f.request = textAt(run, "projectId"), textAt(run, "requestId")
	c.runner.hold()
	c.firstStep(queued, conductor)
	// The conductor's execution ended and no other can be started.
	c.conductors.end(conductor)
	c.conductors.mu.Lock()
	c.conductors.failing = true
	c.conductors.mu.Unlock()
	c.clock.Add(5_000)
	c.cancel(queued)
	c.passOnce()
	f.unknown = c.record("runs", queued)
	fpMatches(t, "the unclear run", f.unknown, map[string]any{"status": "unknown", "stage": "termination_unknown", "cancelRequested": true})
	c.conductors.mu.Lock()
	c.conductors.failing = false
	c.conductors.mu.Unlock()
	// What reading the run's executions again shows; every read is kept.
	f.reads = len(c.runner.observedSoFar())
	c.runner.setObserve(f.end.observe)
	other, err := c.services.Requests.Create(context.Background(), c.actor(), f.project,
		jsjson.Obj("title", "Other", "body", "Fix another word."), nil)
	if err != nil {
		t.Fatal(err)
	}
	waiting, err := c.services.Runs.Enqueue(context.Background(), c.actor(), f.project, cstore.TaskKind("analysis"), &other.Value.ID,
		runshandler.EnqueueOptions{})
	if err != nil {
		t.Fatal(err)
	}
	f.waiting = textAt(parsedObject(t, waiting), "id")
	f.builds = c.runner.buildsSoFar()
	return f
}

// passOnce is one pass at the clock's instant without a budget for the work beside its ticks.
func (c *fpCase) passOnce() {
	c.t.Helper()
	if answer, err := c.pass(PassOptions{BudgetMS: MS(0), Sleep: c.sleep}); err != nil || answer.Status != Dispatched {
		c.t.Fatalf("the pass answered %v, %v", answer, err)
	}
}

// readsOf are the reads of the run's executions since the setup.
func (f *fpUnclear) readsOf(runID string) int {
	n := 0
	for _, id := range f.runner.observedSoFar()[f.reads:] {
		if id == runID {
			n++
		}
	}
	return n
}

// actions are the audited actions of the project.
func (c *fpCase) actions(projectID string) []store.AuditEntry {
	c.t.Helper()
	entries, err := c.store.RecentHistory(context.Background(), projectID, 50)
	if err != nil {
		c.t.Fatal(err)
	}
	return entries
}

func fpHasAction(entries []store.AuditEntry, action string) bool {
	return slices.ContainsFunc(entries, func(entry store.AuditEntry) bool { return entry.Action == action })
}

// published reports whether anything was published to the source provider.
func (c *fpCase) published() int {
	n := 0
	for _, operation := range c.source.operations() {
		if operation == "publish" {
			n++
		}
	}
	return n
}

// tests/unconfirmed-outcomes.test.ts > work whose end could not be confirmed > is read again at every tick and gives
// its place to waiting work once its end shows, sending nothing again
func TestUnclearWorkIsReadAgainAtEveryTickAndGivesItsPlaceOnceItsEndShows(t *testing.T) {
	t.Parallel()
	f := fpUnconfirmedEnd(t, "is read again at every tick and gives its place to waiting work once its end shows")
	confirms := &fpConfirmCounter{passRuns: f.services.Runs}
	f.runs = confirms
	unknownID := textAt(f.unknown, "id")
	for range 3 {
		f.clock.Add(60_000)
		f.passOnce()
	}
	// Each tick reads it again, one in each scheduled pass at the project's 60-second polling interval (the recorded
	// project polled every 30 seconds, twice a pass, which the 60-second floor ends); reads that cannot establish the
	// end keep the place and the logical change's reservation.
	if confirms.count() < 3 {
		t.Fatalf("%d confirmations, want 3 at least", confirms.count())
	}
	if reads := f.readsOf(unknownID); reads != confirms.count() {
		t.Fatalf("%d reads of the run for %d confirmations", reads, confirms.count())
	}
	fpMatches(t, "the unclear run", f.record("runs", unknownID), map[string]any{"status": "unknown"})
	fpMatches(t, "the waiting run", f.record("runs", f.waiting), map[string]any{"status": "queued"})
	again, err := f.services.Runs.Enqueue(context.Background(), f.actor(), f.project, cstore.TaskKind("change"), &f.request,
		runshandler.EnqueueOptions{})
	if err != nil || textAt(parsedObject(t, again), "id") != unknownID {
		t.Fatalf("the same work answered %s, %v; want the unclear run", again, err)
	}
	// The execution's end shows on the next read: the run ends as its cancellation says and the place frees.
	f.end.show(runtimeplatform.Ended)
	f.clock.Add(60_000)
	f.passOnce()
	ended := f.record("runs", unknownID)
	activeMS, _ := f.unknown.Get("activeMs")
	fpMatches(t, "the ended run", ended, map[string]any{"status": "cancelled", "stage": "cancelled", "rounds": 1.0,
		"activeSince": nil, "activeMs": activeMS})
	if settlement := member(ended, "settlement"); settlement != nil {
		t.Fatalf("settlement %s, want none", asJSON(settlement))
	}
	fpMatches(t, "the waiting run", f.record("runs", f.waiting), map[string]any{"status": "running"})
	if !fpHasAction(f.actions(f.project), "run.end_confirmed") {
		t.Fatal("the confirmed end is not audited")
	}
	// Reading started, followed or cancelled nothing.
	if builds := f.runner.buildsSoFar(); !slices.Equal(builds, f.builds) {
		t.Fatalf("builds %v, want %v", builds, f.builds)
	}
	f.runner.mu.Lock()
	attached := slices.Clone(f.runner.attached)
	f.runner.mu.Unlock()
	if len(attached) != 0 {
		t.Fatalf("followed %v, want nothing", attached)
	}
	if f.published() != 0 {
		t.Fatal("something was published")
	}
	f.runner.release()
}

// member makes userID a member of the project in role, as the operator.
func (c *fpCase) addMember(projectID, userID string, role cstore.RoleEnum) *cstore.User {
	c.t.Helper()
	now := float64(c.clock.Now())
	c.put("users", jsjson.Obj("id", userID, "projectId", "installation", "revision", 0.0, "createdAt", now, "updatedAt", now,
		"name", userID, "operator", false, "enabled", true))
	if err := c.services.Projects.Member(context.Background(), c.actor(), projectID, userID, &role, nil); err != nil {
		c.t.Fatal(err)
	}
	return c.user(userID)
}

const fpSettleReason = "AgentCore 콘솔에서 세션 종료를 확인했습니다."

// settle settles the unclear end as actor.
func (f *fpUnclear) settle(actor *cstore.User, revision float64) (*jsjson.Object, error) {
	answer, err := f.services.Runs.SettleEnd(context.Background(), actor, f.project, textAt(f.unknown, "id"),
		runshandler.Settlement{Revision: revision, Reason: fpSettleReason})
	if err != nil {
		return nil, err
	}
	return parsedObject(f.t, answer), nil
}

// tests/unconfirmed-outcomes.test.ts > work whose end could not be confirmed > is settled as ended only by a current
// administrator, after one more read that shows it no longer runs
func TestUnclearWorkIsSettledOnlyByACurrentAdministratorAfterOneMoreRead(t *testing.T) {
	t.Parallel()
	f := fpUnconfirmedEnd(t, "is settled as ended only by a current administrator, after one more read")
	unknownID := textAt(f.unknown, "id")
	revision, _ := f.unknown.Number("revision")
	for _, role := range []cstore.RoleEnum{cstore.Viewer, cstore.Contributor} {
		if _, err := f.settle(f.addMember(f.project, string(role), role), revision); errorCode(err) != domain.Forbidden {
			t.Fatalf("a %s's settlement failed with %v, want forbidden", role, err)
		}
	}
	if _, err := f.settle(f.actor(), 1); errorCode(err) != domain.Conflict {
		t.Fatalf("a settlement of another revision failed with %v, want conflict", err)
	}
	// The read right before the settlement sees the execution still running: it is refused.
	f.end.show(runtimeplatform.Running)
	if _, err := f.settle(f.actor(), revision); errorCode(err) != domain.Conflict {
		t.Fatalf("the refused settlement failed with %v, want conflict", err)
	}
	if got := f.record("runs", unknownID); asJSON(got) != asJSON(f.unknown) {
		t.Fatalf("the run changed: %s", asJSON(got))
	}
	if fpHasAction(f.actions(f.project), "run.end_settled") {
		t.Fatal("a refused settlement is audited")
	}
	// Reads cannot establish it, and the administrator checked the provider: the settlement is recorded.
	f.end.show(runtimeplatform.Unknown)
	settledAt := f.clock.Now()
	settled, err := f.settle(f.actor(), revision)
	if err != nil {
		t.Fatal(err)
	}
	fpMatches(t, "the settled run", settled, map[string]any{"status": "cancelled", "stage": "cancelled"})
	fpMatches(t, "the settlement", parsedObject(t, jsjson.MustStringify(member(settled, "settlement"))),
		map[string]any{"actorId": "admin", "at": float64(settledAt), "reason": fpSettleReason})
	if !slices.ContainsFunc(f.actions(f.project), func(entry store.AuditEntry) bool {
		return entry.Action == "run.end_settled" && entry.ActorID == "admin" && entry.TargetID == unknownID && entry.At == settledAt
	}) {
		t.Fatal("the settlement is not audited")
	}
	// Its place and its logical change's reservation are free: waiting work starts at the project's next tick, the
	// request works again.
	f.clock.Add(60_000)
	f.passOnce()
	fpMatches(t, "the waiting run", f.record("runs", f.waiting), map[string]any{"status": "running"})
	successor, err := f.services.Runs.Enqueue(context.Background(), f.actor(), f.project, cstore.TaskKind("change"), &f.request,
		runshandler.EnqueueOptions{})
	if err != nil || textAt(parsedObject(t, successor), "id") == unknownID {
		t.Fatalf("the request's next work answered %s, %v; want a new run", successor, err)
	}
	// A settled run cannot be settled again: refused as HTTP 409.
	settledRevision, _ := settled.Number("revision")
	if _, err := f.settle(f.actor(), settledRevision); errorCode(err) == "" || errorCode(err).Status() != 409 {
		t.Fatalf("settling a settled run again failed with %v, want a 409 refusal", err)
	}
	if f.published() != 0 {
		t.Fatal("something was published")
	}
	f.runner.release()
}

// tests/unconfirmed-outcomes.test.ts > work whose end could not be confirmed > is not settled while the read right
// before the settlement fails, and nothing changes
func TestUnclearWorkIsNotSettledWhileTheReadBeforeTheSettlementFails(t *testing.T) {
	t.Parallel()
	f := fpUnconfirmedEnd(t, "is not settled while the read right before the settlement fails, and nothing changes")
	unknownID := textAt(f.unknown, "id")
	revision, _ := f.unknown.Number("revision")
	f.runner.setObserve(func(string) (runtimeplatform.Observation, error) {
		return "", errors.New("The runtime could not be read.")
	})
	if _, err := f.settle(f.actor(), revision); errorCode(err) != domain.ProviderUnavailable {
		t.Fatalf("the settlement failed with %v, want provider_unavailable", err)
	}
	if got := f.record("runs", unknownID); asJSON(got) != asJSON(f.unknown) {
		t.Fatalf("the run changed: %s", asJSON(got))
	}
	if fpHasAction(f.actions(f.project), "run.end_settled") {
		t.Fatal("a refused settlement is audited")
	}
	// The same settlement is admitted once a read answers that the work no longer runs.
	f.runner.setObserve(func(string) (runtimeplatform.Observation, error) { return runtimeplatform.Unknown, nil })
	if _, err := f.settle(f.actor(), revision); err != nil {
		t.Fatalf("the settlement failed with %v", err)
	}
	f.runner.release()
}

// ---- tests/merge-approvals.test.ts

// fpCodeCommit is the TypeScript fixture source for one CodeCommit pull request, as tests/support/fixtures.ts keeps
// it: the pull request, the commits a person pushed onto it, Milo's approval rule and requested reviewers, its
// tier comment and its labels. Its state starts as the recorded test's source held it before the pass.
type fpCodeCommit struct {
	mu        sync.Mutex
	pull      cstore.RemotePull
	parents   map[string]string
	authors   map[string]string
	requested []string
	rule      *sourceport.ApprovalRule
	comment   *sourceport.TierComment
	// pushed is the head a person's push makes, as the recorded test's push made it.
	pushed string
}

// fpPullRequest answers the case's source as the TypeScript fixture did for its one CodeCommit pull request.
func fpPullRequest(c *fpCase) *fpCodeCommit {
	c.t.Helper()
	record := c.one("pulls", nil)
	s := &fpCodeCommit{parents: map[string]string{}, authors: map[string]string{}}
	if err := json.Unmarshal(jsjson.MustStringify(member(record, "remote")), &s.pull); err != nil {
		c.t.Fatal(err)
	}
	state := fpRecordedAnswer[sourceport.PullReviewState](c, "source", "reviewState")
	s.requested, s.rule = slices.Clone(state.Requested), state.Rule
	for _, call := range []string{"reviewState"} {
		raw := c.portAnswer("source", call, func(_ []any, answer any) bool {
			commits, _ := member(answer, "commits").([]any)
			return len(commits) > 0
		})
		if raw == nil {
			continue
		}
		var shown sourceport.PullReviewState
		if err := json.Unmarshal(raw, &shown); err != nil {
			c.t.Fatal(err)
		}
		s.pushed = shown.Commits[0].SHA
		s.authors[s.pushed] = *shown.Commits[0].AuthorIdentity
	}
	if s.pushed == "" {
		c.t.Fatal("the recorded test shows no pushed head")
	}
	if raw := c.portAnswer("source", "tierComment", nil); raw != nil {
		s.comment = &sourceport.TierComment{}
		if err := json.Unmarshal(raw, s.comment); err != nil {
			c.t.Fatal(err)
		}
	}
	probe := fpRecordedAnswer[sourceport.ProbeResult](c, "source", "probe")
	c.source.on("probe", func(...any) (any, error) {
		copied := *probe
		return &copied, nil
	})
	c.source.on("snapshot", func(args ...any) (any, error) {
		sha, _ := args[1].(string)
		raw := c.portAnswer("source", "snapshot", func(args []any, _ any) bool { return len(args) > 2 && args[2] == sha })
		if raw == nil {
			return nil, domain.NewError(domain.ProviderUnavailable)
		}
		var snapshot rt.RuntimeSnapshot
		return &snapshot, json.Unmarshal(raw, &snapshot)
	})
	c.source.on("pull", func(args ...any) (any, error) {
		if args[1] != s.pull.RemoteID {
			return nil, domain.NewError(domain.NotFound)
		}
		return s.current(), nil
	})
	c.source.on("reviewState", func(args ...any) (any, error) {
		heads, _ := args[2].([]string)
		s.mu.Lock()
		defer s.mu.Unlock()
		state := &sourceport.PullReviewState{HeadSHA: s.pull.HeadSHA, Requested: slices.Clone(s.requested), Complete: true}
		for sha := s.pull.HeadSHA; sha != "" && !slices.Contains(heads, sha) && sha != s.pull.BaseSHA; sha = s.parents[sha] {
			commit := sourceport.PullCommit{SHA: sha}
			if author, ok := s.authors[sha]; ok {
				commit.AuthorIdentity = &author
			}
			if parent, ok := s.parents[sha]; ok {
				commit.Parents = []string{parent}
			}
			state.Commits = append(state.Commits, commit)
		}
		if s.rule != nil {
			rule := *s.rule
			rule.Members = slices.Clone(rule.Members)
			state.Rule = &rule
		}
		return state, nil
	})
	c.source.on("requestReview", func(args ...any) (any, error) {
		request, _ := args[2].(sourceport.ReviewRequest)
		s.mu.Lock()
		defer s.mu.Unlock()
		var asked []string
		for _, reviewer := range request.Reviewers {
			asked = append(asked, reviewer.Identity)
		}
		s.requested = asked
		if request.Required == 0 {
			s.rule = nil
		} else {
			s.rule = &sourceport.ApprovalRule{Required: request.Required, Members: slices.Clone(asked)}
		}
		return nil, nil
	})
	c.source.on("withdrawReview", func(args ...any) (any, error) {
		pull, _ := args[1].(*cstore.RemotePull)
		identities, _ := args[2].([]string)
		s.mu.Lock()
		defer s.mu.Unlock()
		if pull == nil || pull.HeadSHA != s.pull.HeadSHA {
			return nil, domain.NewError(domain.Conflict)
		}
		s.requested = slices.DeleteFunc(s.requested, func(identity string) bool { return slices.Contains(identities, identity) })
		s.rule = nil
		return nil, nil
	})
	c.source.on("upsertTierComment", func(args ...any) (any, error) {
		commentID, _ := args[2].(*string)
		body, _ := args[3].(string)
		s.mu.Lock()
		defer s.mu.Unlock()
		id := "comment-" + s.pull.RemoteID
		if commentID != nil {
			id = *commentID
		}
		s.comment = &sourceport.TierComment{ID: id, Body: body}
		return id, nil
	})
	c.source.on("tierComment", func(...any) (any, error) {
		s.mu.Lock()
		defer s.mu.Unlock()
		if s.comment == nil {
			return nil, nil
		}
		copied := *s.comment
		return &copied, nil
	})
	return s
}

func (s *fpCodeCommit) current() *cstore.RemotePull {
	s.mu.Lock()
	defer s.mu.Unlock()
	copied := s.pull
	copied.Checks = slices.Clone(s.pull.Checks)
	copied.Labels = slices.Clone(s.pull.Labels)
	return &copied
}

// pushHuman adds the person's commit on top of the pull request, as the recorded test's push did.
func (s *fpCodeCommit) pushHuman() {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.parents[s.pushed] = s.pull.HeadSHA
	s.pull.HeadSHA = s.pushed
	checks := slices.Clone(s.pull.Checks)
	for i := range checks {
		checks[i].HeadSHA = s.pushed
	}
	s.pull.Checks = checks
}

// held is Milo's approval rule, its members sorted; nil for none.
func (s *fpCodeCommit) held() *sourceport.ApprovalRule {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.rule == nil {
		return nil
	}
	rule := *s.rule
	rule.Members = slices.Sorted(slices.Values(s.rule.Members))
	return &rule
}

var (
	fpEarlierRule = sourceport.ApprovalRule{Required: 1, Members: []string{"user:alice", "user:bob"}}
	fpHeldRule    = sourceport.ApprovalRule{Required: 2, Members: []string{"user:alice", "user:bob"}}
)

func fpSameRule(got *sourceport.ApprovalRule, want sourceport.ApprovalRule) bool {
	return got != nil && got.Required == want.Required && got.Overridden == want.Overridden && slices.Equal(got.Members, want.Members)
}

// tests/merge-approvals.test.ts > the control pass after a person pushes to a CodeCommit pull request > holds the
// rule in the dispatcher pass after the push; only until then the earlier count stands
func TestTheDispatcherPassAfterAPushHoldsTheApprovalRule(t *testing.T) {
	t.Parallel()
	c := fpOpen(t, "holds the rule in the dispatcher pass after the push; only until then the earlier count stands",
		"dispatchPass", 0, worldOptions{})
	source := fpPullRequest(c)
	source.pushHuman()
	// The window the contract accepts: the control service has not seen the new head yet.
	if rule := source.held(); !fpSameRule(rule, fpEarlierRule) {
		t.Fatalf("rule %+v before the pass, want %+v", rule, fpEarlierRule)
	}
	if answer, err := c.pass(PassOptions{BudgetMS: MS(0), HandoffBy: MS(0), Sleep: c.sleep}); err != nil || answer.Status != Dispatched {
		t.Fatalf("the pass answered %v, %v", answer, err)
	}
	if rule := source.held(); !fpSameRule(rule, fpHeldRule) {
		t.Fatalf("rule %+v after the pass, want %+v", rule, fpHeldRule)
	}
	if judgment := member(c.one("pulls", nil), "tierJudgment"); judgment != nil {
		t.Fatalf("tier judgment %s, want none", asJSON(judgment))
	}
}

// fpHeldDefinitions holds the factory definitions' reads beside the loop until released, as the TypeScript test's
// background work that goes on for minutes; first runs once, as the first read begins.
type fpHeldDefinitions struct {
	controlhandler.FactoryDefinitions
	once    sync.Once
	first   func()
	release chan struct{}
}

func (h *fpHeldDefinitions) ObserveAll(ctx context.Context, until float64) error {
	h.once.Do(h.first)
	<-h.release
	return h.FactoryDefinitions.ObserveAll(ctx, until)
}

// fpCountedBenchmarks counts the control loop's reconciliations of pull requests, each of which advances the
// benchmark comparisons first.
type fpCountedBenchmarks struct {
	controlhandler.Benchmarks
	calls atomic.Int32
}

func (b *fpCountedBenchmarks) Advance(ctx context.Context, projectID *string) error {
	b.calls.Add(1)
	return b.Benchmarks.Advance(ctx, projectID)
}

// tests/merge-approvals.test.ts > the control pass after a person pushes to a CodeCommit pull request > holds the
// rule within a minute of a push right after a busy pass reconciled, while it still waits
//
// A scheduled pass no longer ticks again before the next scheduled pass (no polling interval is shorter than the
// schedule's minute), and one that announces hands its background work over at its handoff: the next scheduled
// pass, a minute after the busy one, reads the pull request's new head and holds the rule, while the busy pass's
// background work still goes on. So the hold comes within the schedule's minute of the push, give or take how far
// into its pass each read came.
func TestABusyPassHoldsTheApprovalRuleWithinAMinuteOfAPush(t *testing.T) {
	t.Parallel()
	c := fpOpen(t, "holds the rule within a minute of a push right after a busy pass reconciled, while it still waits",
		"dispatchPass", 0, worldOptions{})
	source := fpPullRequest(c)
	var pushedAt atomic.Int64
	held := &fpHeldDefinitions{release: make(chan struct{}), first: func() {
		// A person pushes right after this pass's control pass read the pull request.
		source.pushHuman()
		pushedAt.Store(c.clock.Now())
	}}
	reconciles := &fpCountedBenchmarks{}
	c.rewireLoop(func(loop *controlhandler.LoopServices) {
		// The work the pass started beside itself (ticket write-back, definition reads) goes on for minutes.
		held.FactoryDefinitions = loop.FactoryDefinitions
		loop.FactoryDefinitions = held
		reconciles.Benchmarks = loop.Benchmarks
		loop.Benchmarks = reconciles
	})
	defer close(held.release)
	announce := func(context.Context) error { return nil }
	start := c.clock.Now()
	if answer, err := c.pass(PassOptions{ScheduledAt: MS(start), Announce: announce, Sleep: c.sleep}); err != nil || answer.Status != Dispatched {
		t.Fatalf("the busy pass answered %v, %v", answer, err)
	}
	if pushedAt.Load() == 0 {
		t.Fatal("no definition read began beside the busy pass")
	}
	if rule := source.held(); rule != nil && rule.Required == 2 {
		t.Fatal("the busy pass held the rule before the push")
	}
	// The next scheduled pass, while the busy pass's background work still goes on.
	next := start + ScheduleMS
	c.clock.MoveTo(next)
	// Its waits move the clock; before each the rule is read as the TypeScript test reads it each second.
	heldAt := int64(-1)
	var duringPass *sourceport.ApprovalRule
	sleep := func(ctx context.Context, ms float64, wake <-chan struct{}) {
		if heldAt < 0 {
			if duringPass = source.held(); duringPass != nil && duringPass.Required == 2 {
				heldAt = c.clock.Now()
			}
		}
		c.sleep(ctx, ms, wake)
	}
	if answer, err := c.pass(PassOptions{ScheduledAt: MS(next), Announce: announce, Sleep: sleep}); err != nil || answer.Status != Dispatched {
		t.Fatalf("the next pass answered %v, %v", answer, err)
	}
	if heldAt < 0 {
		if duringPass = source.held(); duringPass != nil && duringPass.Required == 2 {
			heldAt = c.clock.Now()
		}
	}
	if !fpSameRule(duringPass, fpHeldRule) || heldAt < 0 {
		t.Fatalf("rule %+v in the next pass, want %+v", duringPass, fpHeldRule)
	}
	if late := heldAt - pushedAt.Load(); late <= 0 || late > ScheduleMS+HandoffMS {
		t.Fatalf("held %d ms after the push, want within the schedule's minute", late)
	}
	if reconciles.calls.Load() <= 1 {
		t.Fatalf("%d reconciliations, want more than one", reconciles.calls.Load())
	}
	if judgment := member(c.one("pulls", nil), "tierJudgment"); judgment != nil {
		t.Fatalf("tier judgment %s, want none", asJSON(judgment))
	}
}

// ---- tests/review-rubric-under-tier.test.ts

// fpBaseFiles are the TypeScript fixture repository's files (tests/support/fixtures.ts baseFiles), which its
// source answers for a commit it holds nothing else for.
var fpBaseFiles = [][2]string{
	{"AGENTS.md", "Use node --test. Preserve the approved order lookup contract.\n"},
	{"DESIGN.md", "The order lookup screen uses labelled keyboard controls.\n"},
	{"docs/adr/.mapping.json", `{"categories":{"orders":{"adrs":[{"path":"docs/adr/orders/0001-order.md","status":"Accepted (2026-01-01)","summary":"Authorized order lookup"}],"dependsOn":[]}}}`},
	{"docs/adr/orders/0001-order.md", "# Order lookup\n\n## Status\n\nAccepted (2026-01-01)\n\nOnly authorized users may read orders.\nThe customer requests an order lookup and receives only the permitted order.\n"},
	{"src/order.ts", "export const message = \"broken\"\n"},
	{"docs/guide.md", "Order lookup guide has a spelling eror.\n"},
}

// fpSnapshot is the fixture's snapshot of the base files at sha.
func fpSnapshot(sha string) *rt.RuntimeSnapshot {
	snapshot := &rt.RuntimeSnapshot{SHA: sha, Complete: true}
	for _, file := range fpBaseFiles {
		content := file[1]
		digest := sha256.Sum256([]byte(content))
		snapshot.Files = append(snapshot.Files, rt.RuntimeSnapshotFile{Path: file[0], Content: &content,
			Digest: hex.EncodeToString(digest[:]), Encoding: "utf8", Kind: "text"})
	}
	return snapshot
}

// fpReview is the TypeScript FixtureRunner's controlled review: every perspective low with the guide's first line
// as evidence, claiming the rubric's first fast lane.
func fpReview(t *testing.T, input *jsjson.Object) *rt.RuntimeReviewResult {
	t.Helper()
	files, _ := member(input, "snapshot", "files").([]any)
	var file any
	for _, item := range files {
		if textAt(item, "path") == "docs/guide.md" {
			file = item
		}
	}
	if file == nil && len(files) > 0 {
		file = files[0]
	}
	quote := strings.Split(strings.TrimSpace(textAt(file, "content")), "\n")[0]
	evidence := func() []any {
		return []any{jsjson.Obj("path", textAt(file, "path"), "digest", textAt(file, "digest"), "quote", quote)}
	}
	var perspectives []any
	for _, perspective := range []string{"business", "complexity", "novelty", "verification"} {
		perspectives = append(perspectives, jsjson.Obj("perspective", perspective, "tier", "low",
			"reasons", []any{"Controlled fixture review."}, "evidence", evidence()))
	}
	var lane any
	if lanes, _ := member(input, "rubric", "fastLanes").([]any); len(lanes) > 0 {
		lane = jsjson.Obj("name", textAt(lanes[0], "name"), "purposeMatches", true, "changeTypeMatches", true, "reason", "Fixture lane.")
	}
	review := jsjson.Obj("perspectives", perspectives, "similar", []any{}, "fixedCategories", []any{}, "newStructure", false,
		"newIntegration", false, "newDependency", false,
		"weakening", jsjson.Obj("weakens", false, "reasons", []any{"Controlled fixture review found no weakening."}, "evidence", evidence()),
		"defects", []any{}, "importance", "low", "importanceEvidence", evidence(), "effects", []any{"documentation"},
		"fastLane", lane, "uncertainties", []any{})
	var result rt.RuntimeReviewResult
	answer := jsjson.Obj("review", review, "model", "fixture-only", "toolVersion", "fixture",
		"usage", jsjson.Obj("inputTokens", 1.0, "outputTokens", 1.0))
	if err := rt.Decode("runtimeReviewResult", jsjson.MustStringify(answer), &result); err != nil {
		t.Error(err)
		return nil
	}
	return &result
}

// fpTiers is a review-tiers case: the source answers the fixture's snapshots and each confirmed case's pull
// request, and the runner reviews as the FixtureRunner does; hold, when set, holds a review of that pull request
// until released.
type fpTiers struct {
	*fpCase
	project, policy string
	mu              sync.Mutex
	holdRemote      string
	remotes         map[string]*cstore.RemotePull
	reached         chan struct{}
	reachedOnce     sync.Once
	release         chan struct{}
}

func fpReviewTiers(t *testing.T, name string) *fpTiers {
	t.Helper()
	c := fpOpen(t, name, "jobs.enqueue", 0, worldOptions{})
	f := &fpTiers{fpCase: c, reached: make(chan struct{}), release: make(chan struct{})}
	t.Cleanup(f.unhold)
	f.project = textAt(c.one("projects", nil), "id")
	c.source.on("snapshot", func(args ...any) (any, error) {
		sha, _ := args[1].(string)
		return fpSnapshot(sha), nil
	})
	// The fixture's provider answers the project's own connection: its repository at the base commit.
	project := c.one("projects", nil)
	var connection cstore.SourceConnection
	if err := json.Unmarshal(jsjson.MustStringify(member(project, "connection")), &connection); err != nil {
		t.Fatal(err)
	}
	base := textAt(c.one("baselines", nil), "sourceSha")
	c.source.on("probe", func(...any) (any, error) {
		return &sourceport.ProbeResult{RepositoryID: connection.RepositoryID, Repository: connection.Repository, BranchSHA: base,
			CloneURL: connection.CloneURL, Capabilities: connection.Capabilities, EnforcedChecks: []string{"test"}}, nil
	})
	remotes := map[string]*cstore.RemotePull{}
	for _, example := range append(c.list("examples"), c.list("pulls")...) {
		var pull cstore.RemotePull
		if err := json.Unmarshal(jsjson.MustStringify(member(example, "remote")), &pull); err != nil {
			t.Fatal(err)
		}
		remotes[pull.RemoteID] = &pull
	}
	f.remotes = remotes
	c.source.on("pull", func(args ...any) (any, error) {
		remoteID, _ := args[1].(string)
		f.mu.Lock()
		defer f.mu.Unlock()
		pull, ok := remotes[remoteID]
		if !ok {
			return nil, domain.NewError(domain.NotFound)
		}
		copied := *pull
		copied.Labels = slices.Clone(pull.Labels)
		// #15 got a new push after it was confirmed.
		if remoteID == "15" {
			copied.HeadSHA = strings.Repeat("f", 40)
		}
		return &copied, nil
	})
	c.runner.assess = func(ctx context.Context, input *jsjson.Object, lifecycle *runtimeplatform.Lifecycle) (*rt.RuntimeReviewResult, error) {
		if lifecycle != nil && lifecycle.Attach == "" {
			if lifecycle.Waiting != nil {
				if err := lifecycle.Waiting(ctx); err != nil {
					return nil, err
				}
			}
			if lifecycle.Started != nil {
				id, err := platform.RandomUUID()
				if err != nil {
					return nil, err
				}
				if _, err := lifecycle.Started(ctx, id); err != nil {
					return nil, err
				}
			}
		}
		f.mu.Lock()
		hold := f.holdRemote != "" && textAt(input, "pull", "remoteId") == f.holdRemote
		f.mu.Unlock()
		if hold {
			f.reachedOnce.Do(func() { close(f.reached) })
			<-f.release
		}
		return fpReview(t, input), nil
	}
	return f
}

func (f *fpTiers) unhold() {
	f.mu.Lock()
	defer f.mu.Unlock()
	select {
	case <-f.release:
	default:
		close(f.release)
	}
}

// policyOf is the stored revision as the review automation reads it.
func (f *fpTiers) policyOf(id string) *automation.Policy {
	record := f.record("policies", id)
	return &automation.Policy{Value: decodedAs[cstore.Policy](f.t, "policies", record), Object: record}
}

// problems are the activation problems a management screen shows for the revision.
func (f *fpTiers) problems(id string) []string {
	f.t.Helper()
	views, err := f.services.Automation.Views(context.Background(), f.project, []*automation.Policy{f.policyOf(id)})
	if err != nil {
		f.t.Fatal(err)
	}
	var out []string
	for _, problem := range member(views[0], "activationProblems").([]any) {
		out = append(out, problem.(string))
	}
	return out
}

// examples are the confirmed cases by their pull request.
func (f *fpTiers) example(remoteID string) string {
	return textAt(f.one("examples", func(example *jsjson.Object) bool { return textAt(example, "remote", "remoteId") == remoteID }), "id")
}

// validate validates the revision at its revision as the operator.
func (f *fpTiers) validate(id string, exampleIDs ...string) (*automation.Policy, error) {
	policy := f.policyOf(id)
	return f.services.Automation.Validate(context.Background(), f.actor(), f.project, id, float64(policy.Value.Revision), exampleIDs, nil)
}

const fpBarred = "과소 등급이 기록된 개정은 활성화하지 않습니다. 새 개정으로 다시 검증하세요."

// barred checks that the revision stays barred: validated again without the case, or activated, it is refused.
func (f *fpTiers) barred(policyID, low, same, medium, high string) {
	t := f.t
	t.Helper()
	policy := f.record("policies", policyID)
	fpMatches(t, "the barred revision", policy, map[string]any{"underTier": true, "underCases": []any{same}})
	for _, ids := range [][]string{{low, medium, high}, {low, high, same}} {
		if _, err := f.validate(policyID, ids...); errorCode(err) != domain.Conflict {
			t.Fatalf("validating %v again failed with %v, want conflict", ids, err)
		}
	}
	revision, _ := policy.Number("revision")
	if _, err := f.services.Automation.Activate(context.Background(), f.actor(), f.project, policyID, revision); errorCode(err) != domain.NotReady {
		t.Fatalf("the activation failed with %v, want not_ready", err)
	}
	if got := f.record("policies", policyID); asJSON(got) != asJSON(policy) {
		t.Fatalf("the barred revision changed: %s", asJSON(got))
	}
	if problems := f.problems(policyID); !slices.Contains(problems, fpBarred) {
		t.Fatalf("activation problems %q lack the bar", problems)
	}
}

// tests/review-rubric-under-tier.test.ts > an under-tier judged in a validation that does not finish > is recorded
// by the deferred validation of a dispatcher
func TestAnUnderTierIsRecordedByTheDeferredValidationOfADispatcher(t *testing.T) {
	t.Parallel()
	f := fpReviewTiers(t, "is recorded by the deferred validation of a dispatcher")
	recorded := f.recorded.call(t, "jobs.enqueue", 0)
	var args []json.RawMessage
	if err := json.Unmarshal(recorded.Args, &args); err != nil || len(args) != 6 {
		t.Fatalf("the recorded enqueue's arguments: %s", recorded.Args)
	}
	var policyID string
	var revision float64
	_ = json.Unmarshal(args[3], &policyID)
	_ = json.Unmarshal(args[4], &revision)
	low, same, late := f.example("13"), f.example("14"), f.example("15")
	high := f.one("examples", func(example *jsjson.Object) bool {
		return textAt(example, "tier") == "high" && textAt(example, "id") != late
	})
	medium := f.one("examples", func(example *jsjson.Object) bool {
		return textAt(example, "tier") == "medium" && textAt(example, "id") != same
	})
	jobs := NewJobs(f.services)
	t.Cleanup(func() { _ = jobs.Close(context.Background(), 10*time.Millisecond) })
	answer, err := jobs.Enqueue(context.Background(), f.actor(), f.project, cstore.ControlAction("policy_validate"), policyID, &revision,
		[]string{low, same, textAt(high, "id"), late})
	if err != nil {
		t.Fatal(err)
	}
	job := textAt(parsedObject(t, answer), "id")
	if err := jobs.Tick(context.Background(), TickOptions{}); err != nil {
		t.Fatal(err)
	}
	if err := jobs.Idle(); err != nil {
		t.Fatal(err)
	}
	fpMatches(t, "the job", f.record("controlJobs", job), map[string]any{"state": "completed", "error": nil})
	f.barred(policyID, low, same, textAt(medium, "id"), textAt(high, "id"))
}

// settleTier classifies the pull request until it has a tier judgment, running the review tasks it queues, as
// the TypeScript fixture's settleTier does.
func (f *fpTiers) settleTier(pullID string) *automation.Pull {
	f.t.Helper()
	ctx := context.Background()
	pull, err := f.services.Automation.Classify(ctx, f.actor(), f.project, pullID)
	for round := 0; err == nil && round < 4 && !jsjson.Truthy(member(pull.Object, "tierJudgment")); round++ {
		if err = f.services.Runs.Tick(ctx); err == nil {
			if err = f.services.Runs.Idle(ctx); err == nil {
				pull, err = f.services.Automation.Classify(ctx, f.actor(), f.project, pullID)
			}
		}
	}
	if err != nil {
		f.t.Fatal(err)
	}
	return pull
}

// answerApply answers the source calls the apply mode makes as the TypeScript fixture source does for a pull
// request no reviewer reviewed: tier labels and comments are written, reviewers requested, nothing approved.
func (f *fpTiers) answerApply() {
	var mu sync.Mutex
	var comment *sourceport.TierComment
	f.source.on("setTierLabel", func(args ...any) (any, error) {
		pull, _ := args[1].(*cstore.RemotePull)
		tier, _ := args[2].(*reviewtier.Tier)
		f.mu.Lock()
		defer f.mu.Unlock()
		current := f.remotes[pull.RemoteID]
		if current == nil || current.HeadSHA != pull.HeadSHA {
			return nil, domain.NewError(domain.Conflict)
		}
		labels := slices.DeleteFunc(slices.Clone(current.Labels), reviewtier.IsTierLabel)
		if tier != nil {
			labels = append(labels, reviewtier.TierLabelName(*tier))
		}
		current.Labels = labels
		return nil, nil
	})
	f.source.on("upsertTierComment", func(args ...any) (any, error) {
		pull, _ := args[1].(*cstore.RemotePull)
		commentID, _ := args[2].(*string)
		body, _ := args[3].(string)
		mu.Lock()
		defer mu.Unlock()
		id := "comment-" + pull.RemoteID
		if commentID != nil {
			id = *commentID
		}
		comment = &sourceport.TierComment{ID: id, Body: body}
		return id, nil
	})
	f.source.on("tierComment", func(...any) (any, error) {
		mu.Lock()
		defer mu.Unlock()
		if comment == nil {
			return nil, nil
		}
		copied := *comment
		return &copied, nil
	})
	var requested []string
	f.source.on("reviewState", func(args ...any) (any, error) {
		pull, _ := args[1].(*cstore.RemotePull)
		mu.Lock()
		defer mu.Unlock()
		return &sourceport.PullReviewState{HeadSHA: pull.HeadSHA, Requested: slices.Clone(requested), Complete: true}, nil
	})
	// Like GitHub, requested reviewers add to those already requested.
	f.source.on("requestReview", func(args ...any) (any, error) {
		request, _ := args[2].(sourceport.ReviewRequest)
		mu.Lock()
		defer mu.Unlock()
		for _, reviewer := range request.Reviewers {
			if !slices.Contains(requested, reviewer.Identity) {
				requested = append(requested, reviewer.Identity)
			}
		}
		return nil, nil
	})
	f.source.on("withdrawReview", func(args ...any) (any, error) {
		identities, _ := args[2].([]string)
		mu.Lock()
		defer mu.Unlock()
		requested = slices.DeleteFunc(requested, func(identity string) bool { return slices.Contains(identities, identity) })
		return nil, nil
	})
}

const fpRejudge = "등급 기준 개정이 바뀌어 다시 리뷰해야 합니다."

// tests/review-rubric-under-tier.test.ts > an under-tier recorded for the active revision or one with its content >
// pauses the revision activated meanwhile when a deferred validation of it records the under-tier
func TestADeferredValidationsUnderTierPausesTheRevisionActivatedMeanwhile(t *testing.T) {
	t.Parallel()
	f := fpReviewTiers(t, "pauses the revision activated meanwhile when a deferred validation of it records the under-tier")
	recorded := f.recorded.call(t, "jobs.enqueue", 0)
	var args []json.RawMessage
	if err := json.Unmarshal(recorded.Args, &args); err != nil || len(args) != 6 {
		t.Fatalf("the recorded enqueue's arguments: %s", recorded.Args)
	}
	var policyID string
	var revision float64
	_ = json.Unmarshal(args[3], &policyID)
	_ = json.Unmarshal(args[4], &revision)
	low, same := f.example("13"), f.example("14")
	high := textAt(f.one("examples", func(example *jsjson.Object) bool { return textAt(example, "tier") == "high" }), "id")
	medium := textAt(f.one("examples", func(example *jsjson.Object) bool {
		return textAt(example, "tier") == "medium" && textAt(example, "id") != same
	}), "id")
	pullID := textAt(f.one("pulls", nil), "id")
	f.answerApply()
	f.mu.Lock()
	f.holdRemote = "14"
	f.mu.Unlock()
	jobs := NewJobs(f.services)
	t.Cleanup(func() {
		f.unhold()
		_ = jobs.Close(context.Background(), 10*time.Millisecond)
	})
	answer, err := jobs.Enqueue(context.Background(), f.actor(), f.project, cstore.ControlAction("policy_validate"), policyID, &revision,
		[]string{low, high, same})
	if err != nil {
		t.Fatal(err)
	}
	job := textAt(parsedObject(t, answer), "id")
	if err := jobs.Tick(context.Background(), TickOptions{}); err != nil {
		t.Fatal(err)
	}
	select {
	case <-f.reached:
	case <-time.After(10 * time.Second):
		t.Fatal("the deferred validation never reviewed #14")
	}
	quick, err := f.validate(policyID, low, medium, high)
	if err != nil {
		t.Fatal(err)
	}
	active, err := f.services.Automation.Activate(context.Background(), f.actor(), f.project, policyID, float64(quick.Value.Revision))
	if err != nil {
		t.Fatal(err)
	}
	// The active revision judges the live Milo pull request, whose diff is #14's, low with no approval.
	live := f.settleTier(pullID)
	judgment := member(live.Object, "tierJudgment")
	fpMatches(t, "the live judgment", parsedObject(t, jsjson.MustStringify(judgment)), map[string]any{"tier": "low",
		"requiredApprovals": 0.0, "rubric": jsjson.Obj("id", policyID, "revision", float64(active.Value.Revision))})
	f.unhold()
	if err := jobs.Idle(); err != nil {
		t.Fatal(err)
	}
	fpMatches(t, "the job", f.record("controlJobs", job), map[string]any{"state": "completed", "error": nil})
	barred := f.record("policies", policyID)
	fpMatches(t, "the barred revision", barred, map[string]any{"status": "paused", "underTier": true, "underCases": []any{same}})
	// The write that recorded the under-tier paused the active revision and cleared every open judgment; the paused
	// revision cannot be activated again.
	for _, policy := range f.list("policies") {
		if textAt(policy, "status") == "active" {
			t.Fatalf("revision %s is still active", textAt(policy, "id"))
		}
	}
	fpMatches(t, "the cleared pull request", f.record("pulls", pullID), map[string]any{"tierJudgment": nil,
		"mergeState": "blocked", "mergeReasons": []any{fpRejudge}})
	if !slices.ContainsFunc(f.actions(f.project), func(entry store.AuditEntry) bool {
		return entry.Action == "policy.under_tier_paused" && entry.TargetID == policyID
	}) {
		t.Fatal("the pause is not audited")
	}
	// No revision is in force, so the next judgment of the same diff is not low and Milo merges nothing.
	project := f.record("projects", f.project)
	projectRevision, _ := project.Number("revision")
	if _, err := f.services.Automation.SetReviewMode(context.Background(), f.actor(), f.project, cstore.Apply, projectRevision); err != nil {
		t.Fatal(err)
	}
	rejudged, _ := member(f.settleTier(pullID).Object, "tierJudgment").(*jsjson.Object)
	if rejudged == nil || member(rejudged, "rubric") != nil || member(rejudged, "fastLane") != nil || textAt(rejudged, "tier") == "low" {
		t.Fatalf("the next judgment %s, want one without a rubric that is not low", asJSON(rejudged))
	}
	if required, _ := rejudged.Number("requiredApprovals"); required <= 0 {
		t.Fatalf("the next judgment needs %v approvals, want some", required)
	}
	merged, err := f.services.Automation.Merge(context.Background(), f.actor(), f.project, pullID)
	if err != nil {
		t.Fatal(err)
	}
	if state := textAt(merged.Object, "mergeState"); state == "merged" {
		t.Fatal("the pull request merged")
	}
	if slices.Contains(f.source.operations(), "merge") {
		t.Fatal("a merge was sent")
	}
	kept := f.record("policies", policyID)
	keptRevision, _ := kept.Number("revision")
	if _, err := f.services.Automation.Activate(context.Background(), f.actor(), f.project, policyID, keptRevision); errorCode(err) != domain.NotReady {
		t.Fatalf("activating the paused revision failed with %v, want not_ready", err)
	}
	if got := f.record("policies", policyID); asJSON(got) != asJSON(kept) {
		t.Fatalf("the paused revision changed: %s", asJSON(got))
	}
	if problems := f.problems(policyID); !slices.Contains(problems, fpBarred) {
		t.Fatalf("activation problems %q lack the bar", problems)
	}
}

// ---- tests/agent-trace.test.ts

// fpModelCalls are the agent-trace tests' two model calls of one round as the trusted gateway reports them:
// message metadata only, the lengths of what the model and the tool said.
func fpModelCalls() []any {
	text := func(role string, length float64) *jsjson.Object {
		return jsjson.Obj("role", role, "parts", []any{jsjson.Obj("type", "text", "length", length)})
	}
	return []any{
		jsjson.Obj("model", "fixture-only", "startedAt", 1_700_000_000_000.0, "durationMs", 1_200.0, "inputTokens", 900.0,
			"outputTokens", 40.0, "input", []any{text("user", 30)},
			"output", []any{text("assistant", 22),
				jsjson.Obj("role", "assistant", "parts", []any{jsjson.Obj("type", "tool_call", "id", "call-1", "name", "shell",
					"length", 35.0)})},
			"failed", false),
		jsjson.Obj("model", "fixture-only", "startedAt", 1_700_000_001_300.0, "durationMs", 800.0, "inputTokens", 1_000.0,
			"outputTokens", 30.0, "input", []any{jsjson.Obj("role", "tool", "parts", []any{jsjson.Obj("type", "tool_call_response",
				"id", "call-1", "length", 10_028.0, "exitCode", 0.0)})},
			"output", []any{text("assistant", 46)}, "failed", false),
	}
}

// fpArtifacts are the job objects of the TypeScript FixtureArtifacts: outputs by key, nothing prepared.
type fpArtifacts struct {
	mu      sync.Mutex
	outputs map[string][]byte
}

func (a *fpArtifacts) Prepare(context.Context, string, []byte) (*storage.Prepared, error) {
	return nil, domain.NewError(domain.ToolUnavailable)
}

func (a *fpArtifacts) Result(_ context.Context, key string) ([]byte, error) {
	a.mu.Lock()
	defer a.mu.Unlock()
	return a.outputs[key], nil
}

// fpProtocol is the TypeScript FixtureProtocol's runtime for executions it never started: it knows none of them.
type fpProtocol struct{ revision string }

func (p fpProtocol) Target() runtimeplatform.Target {
	return runtimeplatform.Target{ARN: "local:fixture-runtime", Qualifier: "local", Revision: p.revision}
}

func (p fpProtocol) Invoke(context.Context, string, rt.RuntimeControl) (runtimeplatform.Reply, error) {
	return runtimeplatform.Reply{}, domain.NewError(domain.NotFound)
}

func (p fpProtocol) Stop(context.Context, string, string) error { return nil }

// tests/agent-trace.test.ts > agent traces of rounds no step follows > traces the round of work a dispatcher pass
// sweeps, in its run's trace, as failed
func TestTheRoundOfWorkADispatcherPassSweepsIsTracedAsFailed(t *testing.T) {
	t.Parallel()
	c := fpOpen(t, "traces the round of work a dispatcher pass sweeps, in its run's trace, as failed", "dispatchPass", 0,
		worldOptions{Telemetry: true})
	pull := fpRecordedAnswer[cstore.RemotePull](c, "source", "pull")
	c.source.on("pull", func(...any) (any, error) {
		copied := *pull
		return &copied, nil
	})
	// An unfinished execution of the finished change run whose output, with the round's model calls, waits in its
	// job object.
	record := c.one("runtimeExecutions", nil)
	runID := textAt(record, "runId")
	output := jsjson.Obj("version", 1.0, "workId", textAt(record, "id"), "inputDigest", textAt(record, "inputDigest"),
		"revision", textAt(record, "imageRevision"), "activeMs", 80.0, "terminated", true,
		"result", jsjson.Obj("candidate", jsjson.Obj("kind", "change", "changes", []any{}, "checks", []any{},
			"summary", "Fixture changes", "scopeChanged", false), "model", "fixture-model", "toolVersion", rt.CodexVersion,
			"usage", jsjson.Obj("inputTokens", 1.0, "outputTokens", 2.0)),
		"error", nil, "modelCalls", fpModelCalls())
	artifacts := &fpArtifacts{outputs: map[string][]byte{textAt(record, "outputKey"): jsjson.MustStringify(output)}}
	c.runner.agent = runtimeplatform.NewAgentCoreRunner(c.store, artifacts, fpProtocol{revision: textAt(record, "imageRevision")},
		func(context.Context, runtimeplatform.Scope) error { return nil }, runtimeplatform.RunnerOptions{Now: c.clock.Now})
	t.Cleanup(func() { _ = c.runner.agent.Close() })
	interrupted := func() {
		t.Helper()
		traceID := observabilitydomain.RunTraceID(runID)
		var rounds, chats []telemetry.AgentSpan
		c.telemetry.mu.Lock()
		for _, batch := range c.telemetry.batches {
			for _, span := range batch.AgentSpans {
				if span.TraceID != traceID {
					continue
				}
				switch span.Attributes["gen_ai.operation.name"] {
				case "invoke_agent":
					rounds = append(rounds, span)
				case "chat":
					chats = append(chats, span)
				}
			}
		}
		c.telemetry.mu.Unlock()
		if len(rounds) != 1 || !rounds[0].Failed || rounds[0].Attributes["gen_ai.agent.name"] != "milo-change" {
			t.Fatalf("rounds %+v, want one failed round of milo-change", rounds)
		}
		if len(chats) != 2 {
			t.Fatalf("%d model-call spans, want 2", len(chats))
		}
		for _, chat := range chats {
			if chat.ParentSpanID != rounds[0].SpanID {
				t.Fatalf("a model-call span's parent is %s, want the round %s", chat.ParentSpanID, rounds[0].SpanID)
			}
		}
		exported, err := json.Marshal(append(rounds, chats...))
		if err != nil {
			t.Fatal(err)
		}
		// The trace shows the calls' message metadata: the answer by its length, the tool answer's exit code.
		for _, shown := range []string{`{\"type\":\"text\",\"length\":22}`, `\"exit_code\":0`, `\"name\":\"shell\"`} {
			if !strings.Contains(string(exported), shown) {
				t.Fatalf("the trace lacks %s: %s", shown, exported)
			}
		}
	}
	// One state machine service: a conductor the first pass starts still runs for the second.
	if answer, err := c.pass(PassOptions{BudgetMS: MS(0), HandoffBy: MS(0), Sleep: c.sleep}); err != nil || answer.Status != Dispatched {
		t.Fatalf("the pass answered %v, %v", answer, err)
	}
	fpMatches(t, "the execution", c.one("runtimeExecutions", nil), map[string]any{"state": "finished", "terminated": true})
	fpMatches(t, "the run", c.record("runs", runID), map[string]any{"status": "completed"})
	interrupted()
	if answer, err := c.pass(PassOptions{BudgetMS: MS(0), HandoffBy: MS(0), Sleep: c.sleep}); err != nil || answer.Status != Dispatched {
		t.Fatalf("the second pass answered %v, %v", answer, err)
	}
	interrupted()
}
