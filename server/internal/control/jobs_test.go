package control

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"slices"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"

	reviewhandler "github.com/haandol/milo/server/internal/api/features/review/handler"
	runshandler "github.com/haandol/milo/server/internal/api/features/runs/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// The control-jobs cases of tests/control-jobs.test.ts, against the Go port. Each case seeds the records its
// TypeScript test had built when it made its first control-plane call, and re-enacts the rest against the Go
// services. Where the TypeScript test spied on the store's list or atomic, the case puts cjStore between the
// services and the store; where it spied on a service a job runs, the case replaces Jobs.actions with cjActions.
// Close timeouts the TypeScript test drove with vi.useFakeTimers are short real timeouts here (Jobs.Close takes a
// time.Duration): the work they bound is held on a channel that only the test opens, so the timeout always ends
// first, whatever the machine's speed.

// cjStore is the services' state store with List and Atomic a case intercepts, as vi.spyOn(f.store, ...) does.
type cjStore struct {
	platform.StateStore
	mu sync.Mutex
	// list runs after a list read its rows, before they are answered; an error fails the list.
	list func(kind store.Kind) error
	// atomic runs before an atomic operation; an error fails it without running it.
	atomic func() error
}

func (s *cjStore) setList(hook func(kind store.Kind) error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.list = hook
}

func (s *cjStore) setAtomic(hook func() error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.atomic = hook
}

func (s *cjStore) List(ctx context.Context, kind store.Kind, projectID *string) ([]json.RawMessage, error) {
	rows, err := s.StateStore.List(ctx, kind, projectID)
	if err != nil {
		return nil, err
	}
	s.mu.Lock()
	hook := s.list
	s.mu.Unlock()
	if hook != nil {
		if err := hook(kind); err != nil {
			return nil, err
		}
	}
	return rows, nil
}

func (s *cjStore) Atomic(ctx context.Context, operation func(ctx context.Context) error) error {
	s.mu.Lock()
	hook := s.atomic
	s.mu.Unlock()
	if hook != nil {
		if err := hook(); err != nil {
			return err
		}
	}
	return s.StateStore.Atomic(ctx, operation)
}

// cjActions are the services a job runs, with the event poll and the baseline adoption observed and the poll
// replaced when poll is set, as the TypeScript tests' vi.spyOn(f.intake, 'poll') and vi.spyOn(f.baselines,
// 'adopt') do.
type cjActions struct {
	jobActions
	mu     sync.Mutex
	polled []string
	adopts int
	poll   func(ctx context.Context) (int, error)
}

func (a *cjActions) Poll(ctx context.Context, actor *cstore.User, id string) (int, error) {
	a.mu.Lock()
	a.polled = append(a.polled, id)
	hook := a.poll
	a.mu.Unlock()
	if hook != nil {
		return hook(ctx)
	}
	return a.jobActions.Poll(ctx, actor, id)
}

func (a *cjActions) Adopt(ctx context.Context, actor *cstore.User, projectID, id string, revision int64) (json.RawMessage, error) {
	a.mu.Lock()
	a.adopts++
	a.mu.Unlock()
	return a.jobActions.Adopt(ctx, actor, projectID, id, revision)
}

func (a *cjActions) polls() []string {
	a.mu.Lock()
	defer a.mu.Unlock()
	return slices.Clone(a.polled)
}

// spy replaces the jobs' actions with observed ones.
func cjSpy(jobs *Jobs) *cjActions {
	spy := &cjActions{jobActions: jobs.actions}
	jobs.actions = spy
	return spy
}

// cjCase is a case's world: the services over the seeded store, the intercepting store, the jobs, and the first
// recorded call's arguments.
type cjCase struct {
	*world
	st *cjStore
	// source answers as the TypeScript FixtureSource does.
	source *cjSource
	jobs   *Jobs
	args   []any
}

// cjSetup seeds a world with the records the TypeScript test named test had when it made its first control-plane
// call, at that call's clock.
func cjSetup(t *testing.T, test string) *cjCase {
	t.Helper()
	call := &recordedTest(t, test).Calls[0]
	st := &cjStore{}
	w := newWorld(t, worldOptions{Now: call.Now, Configure: func(d *platform.Dependencies) {
		st.StateStore = d.Store
		d.Store = st
	}})
	seedState(t, w.store, recordedFixture(t), call)
	c := &cjCase{world: w, st: st, jobs: cjJobs(t, w), source: cjFixtureSource(w)}
	if err := json.Unmarshal(call.Args, &c.args); err != nil {
		t.Fatal(err)
	}
	return c
}

// cjJobs are new control jobs of the world's services, closed (10 ms) when the test ends, as the TypeScript
// tests' afterEach closes them.
func cjJobs(t *testing.T, w *world) *Jobs {
	jobs := NewJobs(w.services)
	t.Cleanup(func() { _ = jobs.Close(context.Background(), 10*time.Millisecond) })
	return jobs
}

// arg is the recorded first call's argument at index as text: the actor's id at 0, the project at 1, the target at 3.
func (c *cjCase) arg(index int) string {
	text, _ := c.args[index].(string)
	return text
}

// revisionArg is the recorded first call's revision argument.
func (c *cjCase) revisionArg(t *testing.T) *float64 {
	value, ok := c.args[4].(float64)
	if !ok {
		t.Fatalf("the recorded call names no revision: %v", c.args)
	}
	return &value
}

func (c *cjCase) actor() *cstore.User { return c.user(c.arg(0)) }

func (c *cjCase) enqueue(t *testing.T, jobs *Jobs, actor *cstore.User, projectID string, action cstore.ControlAction, targetID string,
	revision *float64, exampleIDs []string) string {
	t.Helper()
	answer, err := jobs.Enqueue(context.Background(), actor, projectID, action, targetID, revision, exampleIDs)
	if err != nil {
		t.Fatalf("enqueue %s: %v", action, err)
	}
	return textAt(parsedObject(t, answer), "id")
}

func (c *cjCase) tick(t *testing.T) {
	t.Helper()
	if err := c.jobs.Tick(context.Background(), TickOptions{}); err != nil {
		t.Fatalf("tick: %v", err)
	}
}

func (c *cjCase) job(id string) *jsjson.Object { return c.record("controlJobs", id) }

// terminal waits until the job is completed, failed or unknown, and answers it.
func (c *cjCase) terminal(t *testing.T, id string) *jsjson.Object {
	t.Helper()
	eventually(t, "job "+id+" to end", func() bool {
		state := textAt(c.job(id), "state")
		return state == "completed" || state == "failed" || state == "unknown"
	})
	return c.job(id)
}

// cjMatch fails unless each member of the record is the JSON value given.
func cjMatch(t *testing.T, label string, record *jsjson.Object, want map[string]any) {
	t.Helper()
	for key, value := range want {
		if got := asJSON(member(record, key)); got != asJSON(value) {
			t.Errorf("%s: %s is %s, want %s (record %s)", label, key, got, asJSON(value), asJSON(record))
		}
	}
}

// failure fails unless err is the public failure of the code.
func cjFailure(t *testing.T, label string, err error, code domain.Code) {
	t.Helper()
	if errorCode(err) != code {
		t.Fatalf("%s: answered %v, want %s", label, err, code)
	}
}

// cjGate is a deferred answer of a spied call: it answers once the test opens it.
type cjGate struct {
	open chan struct{}
	once sync.Once
}

func newCJGate() *cjGate { return &cjGate{open: make(chan struct{})} }

func (g *cjGate) resolve() { g.once.Do(func() { close(g.open) }) }

func (c *cjCase) jobsOf(state string) int {
	n := 0
	for _, job := range c.list("controlJobs") {
		if textAt(job, "state") == state {
			n++
		}
	}
	return n
}

func (j *Jobs) cjFailure() error {
	j.mu.Lock()
	defer j.mu.Unlock()
	if j.failure == nil {
		return nil
	}
	return j.failure
}

// tests/control-jobs.test.ts > deferred control admission and current service authority > deduplicates concurrent
// enqueue requests and completes the actual event polling operation
func TestControlJobsDeduplicateConcurrentEnqueuesAndCompleteThePoll(t *testing.T) {
	t.Parallel()
	c := cjSetup(t, "deduplicates concurrent enqueue requests and completes the actual event polling operation")
	actor, projectID, connection := c.actor(), c.arg(1), c.arg(3)
	ids := make([]string, 5)
	errs := make([]error, 5)
	var group sync.WaitGroup
	for i := range ids {
		group.Go(func() {
			answer, err := c.jobs.Enqueue(context.Background(), actor, projectID, cstore.EventsPoll, connection, nil, nil)
			errs[i] = err
			if err == nil {
				ids[i] = textAt(parsedObject(t, answer), "id")
			}
		})
	}
	group.Wait()
	for _, err := range errs {
		if err != nil {
			t.Fatalf("a concurrent enqueue failed: %v", err)
		}
	}
	slices.Sort(ids)
	if len(slices.Compact(slices.Clone(ids))) != 1 {
		t.Fatalf("the enqueues answered jobs %v, want one", ids)
	}
	if jobs := c.list("controlJobs"); len(jobs) != 1 {
		t.Fatalf("%d jobs recorded, want 1", len(jobs))
	}
	c.tick(t)
	cjMatch(t, "the job", c.terminal(t, ids[0]), map[string]any{"state": "completed", "result": jsjson.Obj("count", 0), "error": nil})
}

// tests/control-jobs.test.ts > deferred control admission and current service authority > rejects missing or
// invalid reviewed revision %s before recording intent (null, 0, -1, 1.5)
func TestControlJobsRejectAMissingOrInvalidReviewedRevisionBeforeRecordingIntent(t *testing.T) {
	t.Parallel()
	for _, c := range []struct {
		name     string
		revision *float64
	}{{"null", nil}, {"0", new(0.0)}, {"-1", new(-1.0)}, {"1.5", new(1.5)}} {
		t.Run(c.name, func(t *testing.T) {
			k := cjSetup(t, "rejects missing or invalid reviewed revision "+c.name+" before recording intent")
			_, err := k.jobs.Enqueue(context.Background(), k.actor(), k.arg(1), cstore.BaselineAdopt, k.arg(3), c.revision, nil)
			cjFailure(t, "the enqueue", err, domain.InvalidInput)
			if jobs := k.list("controlJobs"); len(jobs) != 0 {
				t.Fatalf("%d jobs recorded", len(jobs))
			}
		})
	}
}

// tests/control-jobs.test.ts > deferred control admission and current service authority > rejects unknown actions
// and targets from another project
func TestControlJobsRejectUnknownActionsAndTargetsOfAnotherProject(t *testing.T) {
	t.Parallel()
	c := cjSetup(t, "rejects unknown actions and targets from another project")
	actor, connection := c.actor(), c.arg(3)
	other := ""
	for _, project := range c.list("projects") {
		if textAt(project, "name") == "Other" {
			other = textAt(project, "id")
		}
	}
	if other == "" {
		t.Fatal("the seeded state holds no project named Other")
	}
	_, err := c.jobs.Enqueue(context.Background(), actor, c.arg(1), cstore.ControlAction("__proto__"), connection, nil, nil)
	cjFailure(t, "an unknown action", err, domain.InvalidInput)
	_, err = c.jobs.Enqueue(context.Background(), actor, other, cstore.EventsPoll, connection, nil, nil)
	cjFailure(t, "another project's target", err, domain.NotFound)
	if jobs := c.list("controlJobs"); len(jobs) != 0 {
		t.Fatalf("%d jobs recorded", len(jobs))
	}
}

// tests/control-jobs.test.ts > deferred control admission and current service authority > rechecks the reviewed
// revision before calling a deferred service
func TestControlJobsRecheckTheReviewedRevisionBeforeCallingTheService(t *testing.T) {
	t.Parallel()
	c := cjSetup(t, "rechecks the reviewed revision before calling a deferred service")
	projectID, targetID := c.arg(1), c.arg(3)
	id := c.enqueue(t, c.jobs, c.actor(), projectID, cstore.BaselineAdopt, targetID, c.revisionArg(t), nil)
	spy := cjSpy(c.jobs)
	c.edit("baselines", targetID, func(record *jsjson.Object) { record.Set("summary", "Changed review") })
	c.tick(t)
	cjMatch(t, "the job", c.terminal(t, id), map[string]any{"state": "failed", "error": "conflict", "result": nil})
	if spy.adopts != 0 {
		t.Fatalf("the adoption was called %d times", spy.adopts)
	}
	if baseline := member(c.record("projects", projectID), "baselineId"); baseline != nil {
		t.Fatalf("the project adopted %v", baseline)
	}
}

// tests/control-jobs.test.ts > deferred control admission and current service authority > does not dispatch when
// the queued actor is %s (revoked, downgraded, disabled)
func TestControlJobsDoNotDispatchWhenTheQueuedActorLostStanding(t *testing.T) {
	t.Parallel()
	for _, change := range []string{"revoked", "downgraded", "disabled"} {
		t.Run(change, func(t *testing.T) {
			c := cjSetup(t, "does not dispatch when the queued actor is "+change)
			queued, projectID, connection := c.actor(), c.arg(1), c.arg(3)
			before := asJSON(c.record("eventConnections", connection))
			id := c.enqueue(t, c.jobs, queued, projectID, cstore.EventsPoll, connection, nil, nil)
			spy := cjSpy(c.jobs)
			switch change {
			case "disabled":
				c.edit("users", queued.ID, func(record *jsjson.Object) { record.Set("enabled", false) })
			default:
				var role *cstore.RoleEnum
				if change == "downgraded" {
					viewer := cstore.Viewer
					role = &viewer
				}
				if err := c.services.Projects.Member(context.Background(), cjAdmin(t, c, projectID, queued.ID), projectID, queued.ID, role, nil); err != nil {
					t.Fatal(err)
				}
			}
			c.tick(t)
			want := "forbidden"
			if change == "disabled" {
				want = "unauthenticated"
			}
			cjMatch(t, "the job", c.terminal(t, id), map[string]any{"state": "failed", "error": want})
			if polls := spy.polls(); len(polls) != 0 {
				t.Fatalf("polled %v", polls)
			}
			if after := asJSON(c.record("eventConnections", connection)); after != before {
				t.Fatalf("the connection changed:\n%s\nwas\n%s", after, before)
			}
		})
	}
}

// cjAdmin is the project's administrator other than except: the TypeScript fixture's actor.
func cjAdmin(t *testing.T, c *cjCase, projectID, except string) *cstore.User {
	t.Helper()
	for _, membership := range c.list("memberships") {
		if textAt(membership, "projectId") == projectID && textAt(membership, "role") == "admin" && textAt(membership, "userId") != except {
			return c.user(textAt(membership, "userId"))
		}
	}
	t.Fatal("the project has no other administrator")
	return nil
}

// tests/control-jobs.test.ts > deferred control admission and current service authority > preserves contributor
// policy validation while paused and freezes the selected example IDs
//
// The TypeScript runner answered each case's review; the Go fake runner answers none (tool_unavailable), so each
// case is judged unfinished. The case asserts only the frozen examples, the job's completion and the paused
// project, which do not depend on the review.
func TestControlJobsValidateAContributorsPolicyWhilePausedWithFrozenExamples(t *testing.T) {
	t.Parallel()
	c := cjSetup(t, "preserves contributor policy validation while paused and freezes the selected example IDs")
	reviewer, projectID, policyID := c.actor(), c.arg(1), c.arg(3)
	recorded, _ := c.args[5].([]any)
	ids := make([]string, len(recorded))
	for i, value := range recorded {
		ids[i], _ = value.(string)
	}
	frozen := slices.Clone(ids)
	if textAt(c.record("projects", projectID), "status") != "paused" {
		t.Fatal("the seeded project is not paused")
	}
	answer, err := c.jobs.Enqueue(context.Background(), reviewer, projectID, cstore.PolicyValidate, policyID, c.revisionArg(t), ids)
	if err != nil {
		t.Fatal(err)
	}
	// The caller's slice changes after the call; the recorded intent keeps what was asked.
	ids[0] = "unreviewed-mutation"
	ids = append(ids, "unreviewed-mutation")
	job := parsedObject(t, answer)
	if got := asJSON(member(job, "exampleIds")); got != asJSON(stringValues(frozen)) {
		t.Fatalf("the job's examples are %s, want %v", got, frozen)
	}
	c.tick(t)
	id := textAt(job, "id")
	final := c.terminal(t, id)
	cjMatch(t, "the job", final, map[string]any{"state": "completed", "error": nil, "exampleIds": stringValues(frozen)})
	rows, _ := member(c.record("policies", policyID), "validation").([]any)
	var expected []string
	for _, row := range rows {
		expected = append(expected, textAt(row, "expected"))
	}
	if !slices.Equal(expected, []string{"medium", "high"}) {
		t.Fatalf("the validation judged %v, want medium and high", expected)
	}
	if status := textAt(c.record("projects", projectID), "status"); status != "paused" {
		t.Fatalf("the project is %s", status)
	}
}

// tests/control-jobs.test.ts > deferred control admission and current service authority > dispatches ontology
// adoption with its exact reviewed revision
func TestControlJobsAdoptAnOntologyAtItsReviewedRevision(t *testing.T) {
	t.Parallel()
	c := cjSetup(t, "dispatches ontology adoption with its exact reviewed revision")
	ontology := c.arg(3)
	id := c.enqueue(t, c.jobs, c.actor(), c.arg(1), cstore.OntologyAdopt, ontology, c.revisionArg(t), nil)
	c.tick(t)
	final := c.terminal(t, id)
	cjMatch(t, "the job", final, map[string]any{"state": "completed"})
	if textAt(final, "result", "id") != ontology || textAt(final, "result", "status") != "adopted" {
		t.Fatalf("the job's result is %s", asJSON(member(final, "result")))
	}
	if status := textAt(c.record("ontologies", ontology), "status"); status != "adopted" {
		t.Fatalf("the ontology is %s", status)
	}
}

// tests/control-jobs.test.ts > control-job concurrency, uncertainty and recovery > coalesces concurrent ticks and
// uses two local slots without duplicate dispatch
func TestControlJobsCoalesceConcurrentTicksIntoTwoSlots(t *testing.T) {
	t.Parallel()
	c := cjSetup(t, "coalesces concurrent ticks and uses two local slots without duplicate dispatch")
	actor, projectID := c.actor(), c.arg(1)
	gate := newCJGate()
	t.Cleanup(gate.resolve)
	spy := cjSpy(c.jobs)
	spy.poll = func(context.Context) (int, error) {
		<-gate.open
		return 1, nil
	}
	// The first target was created before the first enqueue; the others are created as the test created them.
	jobs := []string{c.enqueue(t, c.jobs, actor, projectID, cstore.EventsPoll, c.arg(3), nil, nil)}
	for _, scope := range []string{"two", "three"} {
		created, err := c.services.Intake.Create(context.Background(), actor, projectID, jsjson.Obj("provider", "github",
			"origin", "https://api.github.com", "scope", scope, "token", "fixture-event-secret"))
		if err != nil {
			t.Fatal(err)
		}
		jobs = append(jobs, c.enqueue(t, c.jobs, actor, projectID, cstore.EventsPoll, textAt(parsedObject(t, created), "id"), nil, nil))
	}
	var group sync.WaitGroup
	for range 3 {
		group.Go(func() {
			if err := c.jobs.Tick(context.Background(), TickOptions{}); err != nil {
				t.Errorf("tick: %v", err)
			}
		})
	}
	group.Wait()
	eventually(t, "two polls", func() bool { return len(spy.polls()) == 2 })
	if running, queued := c.jobsOf("running"), c.jobsOf("queued"); running != 2 || queued != 1 {
		t.Fatalf("%d running and %d queued, want 2 and 1", running, queued)
	}
	if started := c.runner.startedSoFar(); len(started) != 0 {
		t.Fatalf("the runner started %v", started)
	}
	gate.resolve()
	eventually(t, "two completed jobs", func() bool { return c.jobsOf("completed") == 2 })
	c.tick(t)
	for _, id := range jobs {
		if state := textAt(c.terminal(t, id), "state"); state != "completed" {
			t.Fatalf("job %s is %s", id, state)
		}
	}
	polls := spy.polls()
	if distinct := slices.Compact(slices.Sorted(slices.Values(polls))); len(distinct) != 3 || len(polls) != 3 {
		t.Fatalf("polled %v, want each target once", polls)
	}
}

// tests/control-jobs.test.ts > control-job concurrency, uncertainty and recovery > does not automatically retry an
// uncertain publication and permits explicit read reconciliation while paused
func TestControlJobsNeverRetryAnUncertainPublicationAndReconcileWhilePaused(t *testing.T) {
	t.Parallel()
	c := cjSetup(t, "does not automatically retry an uncertain publication and permits explicit read reconciliation while paused")
	c.services.Runs.OnChange = nil
	source := c.source
	actor, projectID, runID := c.actor(), c.arg(1), c.arg(3)
	source.mu.Lock()
	source.losePublishResponse = true
	source.findNothing = true
	source.mu.Unlock()
	first := c.enqueue(t, c.jobs, actor, projectID, cstore.RunPublish, runID, nil, nil)
	c.tick(t)
	cjMatch(t, "the first job", c.terminal(t, first), map[string]any{"state": "unknown", "error": "outcome_unknown"})
	eventually(t, "the job's end", c.jobs.Quiet)
	if err := c.jobs.Recover(context.Background()); err != nil {
		t.Fatal(err)
	}
	c.tick(t)
	if count := source.publishes(); count != 1 {
		t.Fatalf("published %d times, want 1", count)
	}
	project := c.record("projects", projectID)
	revision, _ := project.Number("revision")
	if _, err := c.services.Projects.Change(context.Background(), actor, projectID, jsjson.Obj("revision", revision, "status", "paused")); err != nil {
		t.Fatal(err)
	}
	source.mu.Lock()
	source.findNothing = false
	source.mu.Unlock()
	retry := c.enqueue(t, c.jobs, actor, projectID, cstore.RunPublish, runID, nil, nil)
	c.tick(t)
	if state := textAt(c.terminal(t, retry), "state"); state != "completed" {
		t.Fatalf("the retry is %s: %s after %v", state, asJSON(c.job(retry)), c.world.source.operations())
	}
	if count := source.publishes(); count != 1 {
		t.Fatalf("published %d times, want 1", count)
	}
}

// tests/control-jobs.test.ts > control-job concurrency, uncertainty and recovery > marks interrupted running jobs
// unknown once and never reruns them on restart
func TestControlJobsMarkInterruptedJobsUnknownOnceAndNeverRerunThem(t *testing.T) {
	t.Parallel()
	c := cjSetup(t, "marks interrupted running jobs unknown once and never reruns them on restart")
	id := c.enqueue(t, c.jobs, c.actor(), c.arg(1), cstore.EventsPoll, c.arg(3), nil, nil)
	c.edit("controlJobs", id, func(record *jsjson.Object) { record.Set("state", "running").Set("startedAt", 123) })
	restored := cjJobs(t, c.world)
	spy := cjSpy(restored)
	if err := restored.Recover(context.Background()); err != nil {
		t.Fatal(err)
	}
	recovered := c.job(id)
	cjMatch(t, "the recovered job", recovered, map[string]any{"state": "unknown", "error": "outcome_unknown", "result": nil,
		"completedAt": nil, "startedAt": 123})
	if err := restored.Recover(context.Background()); err != nil {
		t.Fatal(err)
	}
	if err := restored.Tick(context.Background(), TickOptions{}); err != nil {
		t.Fatal(err)
	}
	if got := asJSON(c.job(id)); got != asJSON(recovered) {
		t.Fatalf("the job changed again:\n%s\nwas\n%s", got, asJSON(recovered))
	}
	if polls := spy.polls(); len(polls) != 0 {
		t.Fatalf("polled %v", polls)
	}
}

// tests/control-jobs.test.ts > control-job concurrency, uncertainty and recovery > does not overwrite a result that
// commits after the recovery scan
func TestControlJobsRecoveryKeepsAResultCommittedAfterItsScan(t *testing.T) {
	t.Parallel()
	c := cjSetup(t, "does not overwrite a result that commits after the recovery scan")
	id := c.enqueue(t, c.jobs, c.actor(), c.arg(1), cstore.EventsPoll, c.arg(3), nil, nil)
	c.edit("controlJobs", id, func(record *jsjson.Object) { record.Set("state", "running") })
	changed := false
	c.st.setList(func(kind store.Kind) error {
		if kind == "controlJobs" && !changed {
			changed = true
			c.edit("controlJobs", id, func(record *jsjson.Object) {
				record.Set("state", "completed").Set("result", jsjson.Obj("count", 7)).Set("completedAt", 123)
			})
		}
		return nil
	})
	if err := c.jobs.Recover(context.Background()); err != nil {
		t.Fatal(err)
	}
	c.st.setList(nil)
	cjMatch(t, "the job", c.job(id), map[string]any{"state": "completed", "result": jsjson.Obj("count", 7), "completedAt": 123})
}

// tests/control-jobs.test.ts > control-job concurrency, uncertainty and recovery > observes a fenced result-write
// rejection and exposes it on the next tick without losing running state
func TestControlJobsExposeAFencedResultWriteOnTheNextTick(t *testing.T) {
	t.Parallel()
	c := cjSetup(t, "observes a fenced result-write rejection and exposes it on the next tick without losing running state")
	gate := newCJGate()
	t.Cleanup(gate.resolve)
	spy := cjSpy(c.jobs)
	spy.poll = func(context.Context) (int, error) {
		<-gate.open
		return 1, nil
	}
	id := c.enqueue(t, c.jobs, c.actor(), c.arg(1), cstore.EventsPoll, c.arg(3), nil, nil)
	c.tick(t)
	eventually(t, "the poll", func() bool { return len(spy.polls()) == 1 })
	c.st.setAtomic(func() error { return domain.NewError(domain.NotReady) })
	gate.resolve()
	eventually(t, "the rejected result write", func() bool { return c.jobs.cjFailure() != nil })
	cjFailure(t, "the next tick", c.jobs.Tick(context.Background(), TickOptions{}), domain.NotReady)
	cjMatch(t, "the job", c.job(id), map[string]any{"state": "running", "result": nil, "completedAt": nil})
	cjFailure(t, "the close", c.jobs.Close(context.Background(), 20*time.Millisecond), domain.NotReady)
	c.st.setAtomic(nil)
	if err := cjJobs(t, c.world).Recover(context.Background()); err != nil {
		t.Fatal(err)
	}
	if state := textAt(c.job(id), "state"); state != "unknown" {
		t.Fatalf("the recovered job is %s", state)
	}
	if polls := spy.polls(); len(polls) != 1 {
		t.Fatalf("polled %v, want once", polls)
	}
}

// tests/control-jobs.test.ts > bounded draining and background run failures > lets settled work finish during
// shutdown and rejects further enqueue
func TestControlJobsLetSettledWorkFinishDuringShutdownAndRefuseEnqueue(t *testing.T) {
	t.Parallel()
	c := cjSetup(t, "lets settled work finish during shutdown and rejects further enqueue")
	gate := newCJGate()
	t.Cleanup(gate.resolve)
	spy := cjSpy(c.jobs)
	spy.poll = func(context.Context) (int, error) {
		<-gate.open
		return 2, nil
	}
	actor, projectID, connection := c.actor(), c.arg(1), c.arg(3)
	id := c.enqueue(t, c.jobs, actor, projectID, cstore.EventsPoll, connection, nil, nil)
	c.tick(t)
	eventually(t, "the poll", func() bool { return len(spy.polls()) == 1 })
	closing := make(chan error, 1)
	go func() { closing <- c.jobs.Close(context.Background(), time.Second) }()
	eventually(t, "the close to stop admission", c.jobs.isStopping)
	_, err := c.jobs.Enqueue(context.Background(), actor, projectID, cstore.EventsPoll, connection, nil, nil)
	cjFailure(t, "an enqueue while closing", err, domain.NotReady)
	gate.resolve()
	if err := <-closing; err != nil {
		t.Fatalf("the close answered %v", err)
	}
	cjMatch(t, "the job", c.job(id), map[string]any{"state": "completed", "result": jsjson.Obj("count", 2)})
}

// tests/control-jobs.test.ts > bounded draining and background run failures > times out hung work, records
// uncertainty and ignores its late successful result
func TestControlJobsTimeOutHungWorkAndIgnoreItsLateResult(t *testing.T) {
	t.Parallel()
	c := cjSetup(t, "times out hung work, records uncertainty and ignores its late successful result")
	gate := newCJGate()
	t.Cleanup(gate.resolve)
	spy := cjSpy(c.jobs)
	spy.poll = func(context.Context) (int, error) {
		<-gate.open
		return 99, nil
	}
	id := c.enqueue(t, c.jobs, c.actor(), c.arg(1), cstore.EventsPoll, c.arg(3), nil, nil)
	c.tick(t)
	eventually(t, "the poll", func() bool { return len(spy.polls()) == 1 })
	// The poll answers only once the test opens its gate: the 20 ms close always ends first.
	cjFailure(t, "the close", c.jobs.Close(context.Background(), 20*time.Millisecond), domain.OutcomeUnknown)
	// The drain took the whole 20 ms, so the record of the uncertainty goes on past the close, as it does past the
	// TypeScript close; under fake timers that in-memory write landed before the timer ran.
	eventually(t, "the record of the uncertainty", func() bool { return textAt(c.job(id), "state") == "unknown" })
	uncertain := map[string]any{"state": "unknown", "result": nil, "completedAt": nil}
	cjMatch(t, "the abandoned job", c.job(id), uncertain)
	gate.resolve()
	eventually(t, "the late result", c.jobs.Quiet)
	cjMatch(t, "the job after its late result", c.job(id), uncertain)
	if err := c.jobs.Tick(context.Background(), TickOptions{}); err != nil {
		t.Fatalf("a tick after close answered %v", err)
	}
	if polls := spy.polls(); len(polls) != 1 {
		t.Fatalf("polled %v, want once", polls)
	}
}

// tests/control-jobs.test.ts > bounded draining and background run failures > does not dispatch a queue scan that
// completes after close
func TestControlJobsDoNotDispatchAQueueScanThatEndsAfterClose(t *testing.T) {
	t.Parallel()
	c := cjSetup(t, "does not dispatch a queue scan that completes after close")
	id := c.enqueue(t, c.jobs, c.actor(), c.arg(1), cstore.EventsPoll, c.arg(3), nil, nil)
	gate, scanning := newCJGate(), newCJGate()
	t.Cleanup(gate.resolve)
	c.st.setList(func(kind store.Kind) error {
		if kind == "controlJobs" {
			scanning.resolve()
			<-gate.open
		}
		return nil
	})
	spy := cjSpy(c.jobs)
	ticking := make(chan error, 1)
	go func() { ticking <- c.jobs.Tick(context.Background(), TickOptions{}) }()
	<-scanning.open
	// The scan answers only once the test opens its gate: the 10 ms close always ends first.
	cjFailure(t, "the close", c.jobs.Close(context.Background(), 10*time.Millisecond), domain.OutcomeUnknown)
	gate.resolve()
	if err := <-ticking; err != nil {
		t.Fatalf("the tick answered %v", err)
	}
	c.st.setList(nil)
	if state := textAt(c.job(id), "state"); state != "queued" {
		t.Fatalf("the job is %s", state)
	}
	if polls := spy.polls(); len(polls) != 0 {
		t.Fatalf("polled %v", polls)
	}
}

// tests/control-jobs.test.ts > bounded draining and background run failures > bounds shutdown even when
// uncertainty persistence waits, and handles its later rejection
func TestControlJobsBoundShutdownWhileUncertaintyPersistenceWaits(t *testing.T) {
	t.Parallel()
	c := cjSetup(t, "bounds shutdown even when uncertainty persistence waits, and handles its later rejection")
	service, storage := newCJGate(), newCJGate()
	t.Cleanup(service.resolve)
	t.Cleanup(storage.resolve)
	spy := cjSpy(c.jobs)
	spy.poll = func(context.Context) (int, error) {
		<-service.open
		return 1, nil
	}
	id := c.enqueue(t, c.jobs, c.actor(), c.arg(1), cstore.EventsPoll, c.arg(3), nil, nil)
	c.tick(t)
	eventually(t, "the poll", func() bool { return len(spy.polls()) == 1 })
	var rejected error
	c.st.setAtomic(func() error {
		<-storage.open
		return rejected
	})
	// Neither the poll nor the record of its uncertainty ends before the test opens them: the close's 10 ms end first.
	cjFailure(t, "the close", c.jobs.Close(context.Background(), 10*time.Millisecond), domain.OutcomeUnknown)
	rejected = domain.NewError(domain.NotReady)
	storage.resolve()
	eventually(t, "the rejected record", func() bool { return c.jobs.cjFailure() != nil })
	c.st.setAtomic(nil)
	if state := textAt(c.job(id), "state"); state != "running" {
		t.Fatalf("the job is %s", state)
	}
	cjFailure(t, "the next tick", c.jobs.Tick(context.Background(), TickOptions{}), domain.NotReady)
	service.resolve()
	eventually(t, "the late result", c.jobs.Quiet)
	if err := cjJobs(t, c.world).Recover(context.Background()); err != nil {
		t.Fatal(err)
	}
	if state := textAt(c.job(id), "state"); state != "unknown" {
		t.Fatalf("the recovered job is %s", state)
	}
}

// tests/control-jobs.test.ts > bounded draining and background run failures > observes Runs.execute final-write
// rejection before idle is awaited and preserves recovery evidence
//
// The TypeScript test made no control-plane call before its end, so the case seeds the state setup() builds as
// another case of the file recorded it: a project and its event connection.
func TestRunsExposeARejectedFinalWriteBeforeIdleAndKeepRecoveryEvidence(t *testing.T) {
	t.Parallel()
	c := cjSetup(t, "deduplicates concurrent enqueue requests and completes the actual event polling operation")
	actor, projectID := c.actor(), c.arg(1)
	gate, started := newCJGate(), newCJGate()
	t.Cleanup(gate.resolve)
	c.runner.mu.Lock()
	c.runner.respond = func(_ context.Context, _ any, workID string) (*runtimeplatform.WorkResult, error) {
		// A run executed in one process is not a stepwise execution: the TypeScript runner keeps no execution of
		// it for a restart to follow.
		c.runner.mu.Lock()
		delete(c.runner.executions, workID)
		c.runner.mu.Unlock()
		started.resolve()
		<-gate.open
		return nil, domain.NewError(domain.NotReady)
	}
	c.runner.mu.Unlock()
	runs := c.services.Runs
	answer, err := runs.Enqueue(context.Background(), actor, projectID, cstore.TaskKindBaseline, nil, runshandler.EnqueueOptions{})
	if err != nil {
		t.Fatal(err)
	}
	runID := textAt(parsedObject(t, answer), "id")
	if err := runs.Tick(context.Background()); err != nil {
		t.Fatal(err)
	}
	<-started.open
	var fenced sync.Once
	written := make(chan struct{})
	c.st.setAtomic(func() error {
		fenced.Do(func() { close(written) })
		return domain.NewError(domain.NotReady)
	})
	gate.resolve()
	<-written
	eventually(t, "the rejected final write to stop admission", func() bool {
		return errorCode(runs.Tick(context.Background())) == domain.NotReady
	})
	cjFailure(t, "idle", runs.Idle(context.Background()), domain.NotReady)
	run := c.record("runs", runID)
	if status := textAt(run, "status"); status != "running" {
		t.Fatalf("the run is %s", status)
	}
	if _, ok := member(run, "activeSince").(float64); !ok {
		t.Fatalf("the run's activeSince is %s", asJSON(member(run, "activeSince")))
	}
	c.st.setAtomic(nil)
	recovering := runshandler.NewRuns(c.services.Ctx, c.services.Approvals, reviewhandler.AcceptReview)
	if err := recovering.Recover(context.Background()); err != nil {
		t.Fatal(err)
	}
	if status := textAt(c.record("runs", runID), "status"); status != "awaiting_user" {
		t.Fatalf("the recovered run is %s", status)
	}
}

// cjSourceBase is the fixture source's default branch head (tests/support/fixtures.ts BASE).
var cjSourceBase = cjSHA("base")

// cjSHA is tests/support/fixtures.ts sha: the first 40 hex digits of the text's SHA-256.
func cjSHA(text string) string { return cjDigest(text)[:40] }

func cjDigest(text string) string {
	sum := sha256.Sum256([]byte(text))
	return hex.EncodeToString(sum[:])
}

// cjBaseFiles are the fixture repository's files (tests/support/fixtures.ts baseFiles), in their order.
var cjBaseFiles = [][2]string{
	{"AGENTS.md", "Use node --test. Preserve the approved order lookup contract.\n"},
	{"DESIGN.md", "The order lookup screen uses labelled keyboard controls.\n"},
	{"docs/adr/.mapping.json", `{"categories":{"orders":{"adrs":[{"path":"docs/adr/orders/0001-order.md","status":"Accepted (2026-01-01)","summary":"Authorized order lookup"}],"dependsOn":[]}}}`},
	{"docs/adr/orders/0001-order.md", "# Order lookup\n\n## Status\n\nAccepted (2026-01-01)\n\nOnly authorized users may read orders.\nThe customer requests an order lookup and receives only the permitted order.\n"},
	{"src/order.ts", "export const message = \"broken\"\n"},
	{"docs/guide.md", "Order lookup guide has a spelling eror.\n"},
}

// cjSource is the TypeScript FixtureSource over the world's fake source, for what the control jobs' services ask
// of it: a probe, a snapshot of the base files, pull requests by id and branch, and a publication that records its
// pull request and, with losePublishResponse, then answers outcome_unknown.
type cjSource struct {
	mu                  sync.Mutex
	pulls               map[string]*cstore.RemotePull
	order               []string
	parents             map[string][]string
	snapshots           map[string]*rt.RuntimeSnapshot
	comments            map[string]*sourceport.TierComment
	requested           map[string][]string
	publishCount        int
	losePublishResponse bool
	// findNothing answers no pull request for a branch, as the TypeScript test's mocked findPull does.
	findNothing bool
}

func (s *cjSource) publishes() int {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.publishCount
}

func cjDecoded[T any](value any) (*T, error) {
	raw, err := json.Marshal(value)
	if err != nil {
		return nil, err
	}
	var out T
	if err := json.Unmarshal(raw, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

// cjRemote is tests/support/fixtures.ts remote: a fixture pull request with the overrides.
func cjRemote(id string, overrides map[string]any) (*cstore.RemotePull, error) {
	head := cjSHA("head-" + id)
	pull := map[string]any{
		"remoteId": id, "url": "https://example.test/repository/pull/" + id, "branch": "example-" + id, "baseBranch": "main",
		"headSha": head, "baseSha": cjSourceBase, "state": "open", "draft": false, "title": "Fix spelling",
		"files": []any{map[string]any{"path": "docs/guide.md", "previousPath": nil, "additions": 1, "deletions": 1,
			"patch": "-eror\n+error", "kind": "text"}},
		"complete": true, "labels": []any{},
		"checks": []any{map[string]any{"name": "test", "headSha": head, "baseSha": cjSourceBase, "status": "passed",
			"trusted": true, "enforced": true}},
		"approvalsSatisfied": true, "protectionSatisfied": true, "conflict": false, "mergeQueued": false,
	}
	for key, value := range overrides {
		pull[key] = value
	}
	return cjDecoded[cstore.RemotePull](pull)
}

func cjSnapshot(sha string) (*rt.RuntimeSnapshot, error) { return cjSnapshotOf(cjBaseFiles, sha) }

// cjSnapshotOf is tests/support/fixtures.ts snapshot: the files at the version sha.
func cjSnapshotOf(contents [][2]string, sha string) (*rt.RuntimeSnapshot, error) {
	files := make([]any, len(contents))
	for i, file := range contents {
		files[i] = map[string]any{"path": file[0], "content": file[1], "digest": cjDigest(file[1]), "encoding": "utf8",
			"kind": "text", "reason": nil}
	}
	return cjDecoded[rt.RuntimeSnapshot](map[string]any{"sha": sha, "complete": true, "files": files})
}

func cjClone(pull *cstore.RemotePull) (*cstore.RemotePull, error) {
	return cjDecoded[cstore.RemotePull](pull)
}

// cjFixtureSource answers the world's source calls as the TypeScript FixtureSource does.
func cjFixtureSource(w *world) *cjSource {
	s := &cjSource{pulls: map[string]*cstore.RemotePull{}, parents: map[string][]string{cjSourceBase: {}},
		snapshots: map[string]*rt.RuntimeSnapshot{}, comments: map[string]*sourceport.TierComment{}, requested: map[string][]string{}}
	w.source.on("probe", func(args ...any) (any, error) {
		target, _ := args[0].(sourceport.Target)
		repository := target.Repository
		probe, err := cjDecoded[sourceport.ProbeResult](map[string]any{
			"RepositoryID": string(target.Provider) + ":fixture:" + strings.ToLower(repository), "Repository": strings.ToLower(repository),
			"BranchSHA": cjSourceBase, "CloneURL": "https://example.test/repository.git",
			"Capabilities": map[string]any{"read": true, "publish": true, "checks": true, "review": true, "merge": true,
				"mergeStrategy": "protected-head", "reasons": []any{}},
			"EnforcedChecks": []any{"test"},
		})
		return probe, err
	})
	w.source.on("snapshot", func(args ...any) (any, error) {
		sha, _ := args[1].(string)
		s.mu.Lock()
		kept := s.snapshots[sha]
		s.mu.Unlock()
		if kept != nil {
			return cjDecoded[rt.RuntimeSnapshot](kept)
		}
		return cjSnapshot(sha)
	})
	pullOf := func(args []any) *cstore.RemotePull {
		pull, _ := args[1].(*cstore.RemotePull)
		if pull == nil {
			return nil
		}
		return s.pulls[pull.RemoteID]
	}
	w.source.on("reviewState", func(args ...any) (any, error) {
		miloHeads, _ := args[2].([]string)
		s.mu.Lock()
		defer s.mu.Unlock()
		current := pullOf(args)
		if current == nil {
			return nil, domain.NewError(domain.NotFound)
		}
		commits := []sourceport.PullCommit{}
		for sha := current.HeadSHA; sha != "" && !slices.Contains(miloHeads, sha) && sha != cjSourceBase; {
			parents, known := s.parents[sha]
			commit := sourceport.PullCommit{SHA: sha}
			if known {
				commit.Parents = slices.Clone(parents)
			}
			commits = append(commits, commit)
			sha = ""
			if len(parents) > 0 {
				sha = parents[0]
			}
		}
		return &sourceport.PullReviewState{HeadSHA: current.HeadSHA, Reviews: []sourceport.PullReview{}, Commits: commits,
			Requested: slices.Clone(s.requested[current.RemoteID]), Complete: true}, nil
	})
	w.source.on("tierComment", func(args ...any) (any, error) {
		pull, _ := args[1].(*cstore.RemotePull)
		s.mu.Lock()
		defer s.mu.Unlock()
		if comment := s.comments[pull.RemoteID]; comment != nil {
			copied := *comment
			return &copied, nil
		}
		return nil, nil
	})
	w.source.on("upsertTierComment", func(args ...any) (any, error) {
		pull, _ := args[1].(*cstore.RemotePull)
		commentID, _ := args[2].(*string)
		body, _ := args[3].(string)
		s.mu.Lock()
		defer s.mu.Unlock()
		id := "comment-" + pull.RemoteID
		if commentID != nil {
			id = *commentID
		}
		s.comments[pull.RemoteID] = &sourceport.TierComment{ID: id, Body: body}
		return id, nil
	})
	w.source.on("setTierLabel", func(args ...any) (any, error) {
		s.mu.Lock()
		defer s.mu.Unlock()
		if current := pullOf(args); current == nil || current.HeadSHA != args[1].(*cstore.RemotePull).HeadSHA {
			return nil, domain.NewError(domain.Conflict)
		}
		return nil, nil
	})
	w.source.on("requestReview", func(args ...any) (any, error) {
		pull, _ := args[1].(*cstore.RemotePull)
		request, _ := args[2].(sourceport.ReviewRequest)
		s.mu.Lock()
		defer s.mu.Unlock()
		for _, reviewer := range request.Reviewers {
			if !slices.Contains(s.requested[pull.RemoteID], reviewer.Identity) {
				s.requested[pull.RemoteID] = append(s.requested[pull.RemoteID], reviewer.Identity)
			}
		}
		return nil, nil
	})
	w.source.on("ciFailures", func(...any) (any, error) { return []sourceport.CIFailure{}, nil })
	w.source.on("containsCommit", func(args ...any) (any, error) {
		version, _ := args[1].(string)
		commit, _ := args[2].(string)
		s.mu.Lock()
		defer s.mu.Unlock()
		seen, unknown := map[string]bool{}, false
		for pending := []string{version}; len(pending) > 0; {
			current := pending[len(pending)-1]
			pending = pending[:len(pending)-1]
			if current == commit {
				found := true
				return &found, nil
			}
			if seen[current] {
				continue
			}
			seen[current] = true
			if parents, ok := s.parents[current]; ok {
				pending = append(pending, parents...)
			} else {
				unknown = true
			}
		}
		if unknown {
			return nil, nil
		}
		found := false
		return &found, nil
	})
	w.source.on("pull", func(args ...any) (any, error) {
		id, _ := args[1].(string)
		s.mu.Lock()
		defer s.mu.Unlock()
		if pull := s.pulls[id]; pull != nil {
			return cjClone(pull)
		}
		return nil, domain.NewError(domain.NotFound)
	})
	byBranch := func(branch string) *cstore.RemotePull {
		for _, id := range s.order {
			if s.pulls[id].Branch == branch {
				return s.pulls[id]
			}
		}
		return nil
	}
	w.source.on("findPull", func(args ...any) (any, error) {
		branch, _ := args[1].(string)
		s.mu.Lock()
		defer s.mu.Unlock()
		if pull := byBranch(branch); pull != nil && !s.findNothing {
			return cjClone(pull)
		}
		return nil, nil
	})
	w.source.on("branchPulls", func(args ...any) (any, error) {
		branch, _ := args[1].(string)
		s.mu.Lock()
		defer s.mu.Unlock()
		var out []sourceport.BranchPull
		for _, id := range s.order {
			if s.pulls[id].Branch == branch {
				out = append(out, sourceport.BranchPull{RemoteID: id, Milo: true})
			}
		}
		return out, nil
	})
	w.source.on("readBranch", func(args ...any) (any, error) {
		branch, _ := args[1].(string)
		s.mu.Lock()
		defer s.mu.Unlock()
		if pull := byBranch(branch); pull != nil {
			head := pull.HeadSHA
			return &head, nil
		}
		return nil, nil
	})
	w.source.on("publish", func(args ...any) (any, error) {
		input, _ := args[1].(sourceport.PublishInput)
		s.mu.Lock()
		defer s.mu.Unlock()
		if input.BaseSHA != cjSourceBase {
			return nil, domain.NewError(domain.Conflict)
		}
		var previous *cstore.RemotePull
		if input.ExpectedPull == nil {
			previous = byBranch(input.Branch)
		} else {
			previous = s.pulls[*input.ExpectedPull]
			if previous == nil || previous.Branch != input.Branch {
				return nil, domain.NewError(domain.Conflict)
			}
		}
		if previous != nil && previous.State != "open" {
			return nil, domain.NewError(domain.Conflict)
		}
		var head *string
		if previous != nil {
			head = &previous.HeadSHA
		}
		if (head == nil) != (input.ExpectedHead == nil) || (head != nil && *head != *input.ExpectedHead) {
			return nil, domain.NewError(domain.Conflict)
		}
		s.publishCount++
		id := ""
		if previous != nil {
			id = previous.RemoteID
		} else {
			id = strconv.Itoa(len(s.pulls) + 1)
		}
		changes, _ := json.Marshal(input.Changes)
		newHead := cjSHA(string(changes) + strconv.Itoa(s.publishCount))
		if previous != nil {
			s.parents[newHead] = []string{previous.HeadSHA, input.BaseSHA}
		} else {
			s.parents[newHead] = []string{input.BaseSHA}
		}
		contents := slices.Clone(cjBaseFiles)
		for _, change := range input.Changes {
			at := slices.IndexFunc(contents, func(file [2]string) bool { return file[0] == change.Path })
			switch {
			case change.Content == nil && at >= 0:
				contents = slices.Delete(contents, at, at+1)
			case change.Content != nil && at >= 0:
				contents[at][1] = *change.Content
			case change.Content != nil:
				contents = append(contents, [2]string{change.Path, *change.Content})
			}
		}
		snapshot, err := cjSnapshotOf(contents, newHead)
		if err != nil {
			return nil, err
		}
		s.snapshots[newHead] = snapshot
		files := []any{}
		for _, change := range input.Changes {
			additions := 1
			if change.Content == nil {
				additions = 0
			}
			files = append(files, map[string]any{"path": change.Path, "previousPath": nil, "additions": additions, "deletions": 1,
				"patch": "-old\n+new", "kind": "text"})
		}
		labels := []any{}
		if previous != nil {
			for _, label := range previous.Labels {
				labels = append(labels, label)
			}
		}
		result, err := cjRemote(id, map[string]any{"branch": input.Branch, "headSha": newHead, "title": input.Title,
			"draft": input.Draft, "labels": labels, "files": files,
			"checks": []any{map[string]any{"name": "test", "headSha": newHead, "baseSha": cjSourceBase, "status": "passed",
				"trusted": true, "enforced": true}}})
		if err != nil {
			return nil, err
		}
		if s.pulls[id] == nil {
			s.order = append(s.order, id)
		}
		s.pulls[id] = result
		if s.losePublishResponse {
			return nil, domain.NewError(domain.OutcomeUnknown)
		}
		return cjClone(result)
	})
	return s
}
