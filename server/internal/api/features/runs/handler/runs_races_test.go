package runshandler

import (
	"context"
	"encoding/json"
	"errors"
	"slices"
	"sync"
	"testing"
	"time"

	projectshandler "github.com/haandol/milo/server/internal/api/features/projects/handler"
	"github.com/haandol/milo/server/internal/api/features/projects/handler/replaytest"
	requestshandler "github.com/haandol/milo/server/internal/api/features/requests/handler"
	reviewhandler "github.com/haandol/milo/server/internal/api/features/review/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/api/platform/ports"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// The tests in this file make the races, restarts and uncertain outcomes a recording cannot hold: two steps of
// one conductor at once, a superseded conductor's late result, a cancellation while the model runs, a stop noticed
// after its grace, a restart while a round still runs and two admissions of the same work at once. Each starts
// from the records a recorded TypeScript call started from and drives the Go service with ports of its own.

// raceSource answers every probe and snapshot as the recorded call's source answered its first of each.
type raceSource struct {
	sourceport.Port
	probe    *sourceport.ProbeResult
	snapshot *rt.RuntimeSnapshot
	// refusal, when set, is what every snapshot read answers instead.
	refusal error
}

func (s *raceSource) Probe(context.Context, sourceport.Target, sourceport.Credential) (*sourceport.ProbeResult, error) {
	if s.probe == nil {
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	copied := *s.probe
	return &copied, nil
}

func (s *raceSource) Snapshot(context.Context, cstore.SourceConnection, sourceport.Credential, string) (*rt.RuntimeSnapshot, error) {
	if s.refusal != nil {
		return nil, s.refusal
	}
	if s.snapshot == nil {
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	raw, _ := json.Marshal(s.snapshot)
	var copied rt.RuntimeSnapshot
	_ = json.Unmarshal(raw, &copied)
	return &copied, nil
}

// gatedRunner starts each new execution once, as `work-<n>`, and answers every call that started or follows an
// execution with the recorded result once release is called; until then a call ends with its step (detached) or
// its cancellation. Executions it never started are infrastructure failures to follow.
type gatedRunner struct {
	result json.RawMessage
	// results, when set, are what each execution it starts answers, in the order started; result answers any other.
	results []json.RawMessage
	release chan struct{}
	once    sync.Once

	mu       sync.Mutex
	started  []string
	attached []string
	known    map[string]bool
	running  chan struct{}
	recovers []map[string]bool
	followed []string
	// inputs are the inputs of the executions it started, in order.
	inputs []any
}

func newGatedRunner(result json.RawMessage) *gatedRunner {
	return &gatedRunner{result: result, release: make(chan struct{}), known: map[string]bool{}, running: make(chan struct{}, 16)}
}

func (r *gatedRunner) open() { r.once.Do(func() { close(r.release) }) }

func (r *gatedRunner) Readiness(context.Context) (runtimeplatform.ToolReadiness, error) {
	return runtimeplatform.ToolReadiness{}, nil
}

func (r *gatedRunner) Perform(ctx context.Context, input any, lifecycle *runtimeplatform.Lifecycle) (*runtimeplatform.WorkResult, error) {
	id := lifecycle.Attach
	if id != "" {
		r.mu.Lock()
		known := r.known[id]
		if known {
			r.attached = append(r.attached, id)
		}
		r.mu.Unlock()
		if !known {
			return nil, &runtimeplatform.InfrastructureFailure{Code: domain.NotReady}
		}
	} else {
		if ctx.Err() != nil {
			return nil, domain.NewError(domain.Cancelled)
		}
		if lifecycle.Waiting != nil {
			if err := lifecycle.Waiting(ctx); err != nil {
				return nil, err
			}
		}
		r.mu.Lock()
		id = "work-" + jsjson.FormatNumber(float64(len(r.started)+1))
		r.mu.Unlock()
		if lifecycle.Started != nil {
			if _, err := lifecycle.Started(ctx, id); err != nil {
				return nil, err
			}
		}
		r.mu.Lock()
		r.started = append(r.started, id)
		r.inputs = append(r.inputs, input)
		r.known[id] = true
		r.mu.Unlock()
		r.running <- struct{}{}
	}
	var detach <-chan struct{}
	if lifecycle.Detach != nil {
		detach = lifecycle.Detach.Done()
	}
	select {
	case <-r.release:
	case <-detach:
		return nil, runtimeplatform.ErrWorkDetached
	case <-ctx.Done():
		return nil, domain.NewError(domain.Cancelled)
	}
	answer := r.result
	r.mu.Lock()
	if at := slices.Index(r.started, id); at >= 0 && at < len(r.results) {
		answer = r.results[at]
	}
	r.mu.Unlock()
	result, _, err := decodeWork(answer)
	if err != nil {
		return nil, err
	}
	result.WorkID = id
	return result, nil
}

func (r *gatedRunner) Assess(context.Context, *jsjson.Object, *runtimeplatform.Lifecycle) (*rt.RuntimeReviewResult, error) {
	return nil, errors.New("unexpected")
}

func (r *gatedRunner) Check(context.Context, *jsjson.Object, *runtimeplatform.Lifecycle) (*rt.RuntimeCheckResult, error) {
	return nil, errors.New("unexpected")
}

// Recover leaves the named executions it started running for their runs to follow; every other one ended.
func (r *gatedRunner) Recover(_ context.Context, followed map[string]bool, _ runtimeplatform.CollectedRounds) (runtimeplatform.Recovery, error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.recovers = append(r.recovers, followed)
	live := []string{}
	for id := range followed {
		if r.known[id] {
			live = append(live, id)
		}
	}
	slices.Sort(live)
	r.followed = append(r.followed, live...)
	return runtimeplatform.Recovery{Terminated: true, Followed: live}, nil
}

func (r *gatedRunner) counts() (started, attached int) {
	r.mu.Lock()
	defer r.mu.Unlock()
	return len(r.started), len(r.attached)
}

// waitStarted waits until the runner started an execution.
func (r *gatedRunner) waitStarted(t *testing.T) {
	t.Helper()
	select {
	case <-r.running:
	case <-time.After(10 * time.Second):
		t.Fatal("the runner started no execution")
	}
}

// raceWorld is a store holding the records a recorded call started from, a context over it whose clock stands at
// the call's time, a gated runner answering the recorded result, and the runs service.
type raceWorld struct {
	t      *testing.T
	w      *replaytest.World
	source *raceSource
	runner *gatedRunner
	runs   *Runs
	runID  string
	actor  *cstore.User
}

// newRaceWorld starts from the first recorded execution whose run is a baseline that completes with one runner
// call and no hook but its observation: the records it started from, edited by edit (nil for none).
func newRaceWorld(t *testing.T, edit func(run *jsjson.Object)) *raceWorld {
	t.Helper()
	f := replaytest.Load(t, "testdata/typescript-runs.json.gz")
	for _, c := range f.Cases {
		if c.Call != "execute" || c.Failure != nil || len(c.Source) == 0 {
			continue
		}
		var args runsArgs
		if err := json.Unmarshal(c.Args, &args); err != nil {
			t.Fatal(err)
		}
		runner := args.Replay.Runner
		if len(runner) != 1 || runner[0].Operation != "perform" || runner[0].Failure != nil || args.Step.Resuming {
			continue
		}
		hooks := true
		for _, hook := range args.Replay.Hooks {
			hooks = hooks && hook.Hook == "onEnded"
		}
		before := replaytest.StateRecords(t, f, c.Before)
		after := replaytest.StateRecords(t, f, c.After)
		var run, ended cstore.RunsClass
		if json.Unmarshal([]byte(before["runs"][args.RunID]), &run) != nil || json.Unmarshal([]byte(after["runs"][args.RunID]), &ended) != nil {
			continue
		}
		if !hooks || run.Kind != cstore.RunKindBaseline || run.Status != cstore.RunStatusRunning || ended.Status != cstore.RunStatusCompleted ||
			outsideRunsContract(t, f, c.Before) != "" {
			continue
		}
		return startRaceWorld(t, f, c, args, edit)
	}
	t.Fatal("no recorded baseline execution")
	return nil
}

func startRaceWorld(t *testing.T, f *replaytest.Fixture, c replaytest.Case, args runsArgs, edit func(run *jsjson.Object)) *raceWorld {
	source := &raceSource{}
	for _, call := range c.Source {
		switch {
		case call.Operation == "probe" && source.probe == nil && call.Failure == nil:
			var answer struct {
				RepositoryID   string              `json:"repositoryId"`
				Repository     string              `json:"repository"`
				BranchSHA      string              `json:"branchSha"`
				CloneURL       string              `json:"cloneUrl"`
				Capabilities   cstore.Capabilities `json:"capabilities"`
				EnforcedChecks []string            `json:"enforcedChecks"`
			}
			if err := json.Unmarshal(call.Answer, &answer); err != nil {
				t.Fatal(err)
			}
			source.probe = &sourceport.ProbeResult{RepositoryID: answer.RepositoryID, Repository: answer.Repository, BranchSHA: answer.BranchSHA,
				CloneURL: answer.CloneURL, Capabilities: answer.Capabilities, EnforcedChecks: answer.EnforcedChecks}
		case call.Operation == "snapshot" && source.snapshot == nil && call.Failure == nil:
			source.snapshot = &rt.RuntimeSnapshot{}
			if err := json.Unmarshal(call.Answer, source.snapshot); err != nil {
				t.Fatal(err)
			}
		}
	}
	var answer json.RawMessage
	if len(args.Replay.Runner) > 0 {
		answer = args.Replay.Runner[0].Answer
	}
	runner := newGatedRunner(answer)
	w := replaytest.Start(t, f, c, nil, func(d *platform.Dependencies) {
		d.Source = source
		d.Runner = runner
		d.Events = &replayTrackers{declared: declaredCapabilities(t, jsonOf(args.Replay.Capabilities)), m: &mismatches{}}
		d.DecisionBasis = requestshandler.RelevantDecisionBasis
	})
	world := &raceWorld{t: t, w: w, source: source, runner: runner, runID: args.RunID}
	if edit != nil {
		world.edit(edit)
	}
	world.runs = world.service()
	if args.RunID == "" {
		return world
	}
	run := world.run()
	user, err := w.Ctx.User(t.Context(), run.ActorID)
	if err != nil {
		t.Fatal(err)
	}
	world.actor = user
	return world
}

// service is a runs service of its own over the world's context, as another process holds one.
func (w *raceWorld) service() *Runs {
	return NewRuns(w.w.Ctx, projectshandler.NewApprovals(w.w.Ctx, requestshandler.DecisionScope{Ctx: w.w.Ctx}), reviewhandler.AcceptReview)
}

// edit changes the run's record as it is stored, outside any service.
func (w *raceWorld) edit(change func(run *jsjson.Object)) *cstore.RunsClass {
	w.t.Helper()
	var stored *cstore.RunsClass
	err := w.w.Store.Atomic(context.Background(), func(ctx context.Context) error {
		raw, err := w.w.Store.Require(ctx, "runs", w.runID)
		if err != nil {
			return err
		}
		object := replaytest.Object(w.t, raw)
		revision, _ := object.Number("revision")
		change(object)
		written, err := w.w.Store.Put(ctx, "runs", jsjson.MustStringify(object), int64(revision))
		if err != nil {
			return err
		}
		stored, err = decode[cstore.RunsClass]("runs", written)
		return err
	})
	if err != nil {
		w.t.Fatal(err)
	}
	return stored
}

func (w *raceWorld) run() *cstore.RunsClass {
	w.t.Helper()
	raw, err := w.w.Store.Require(context.Background(), "runs", w.runID)
	if err != nil {
		w.t.Fatal(err)
	}
	run, err := decode[cstore.RunsClass]("runs", raw)
	if err != nil {
		w.t.Fatal(err)
	}
	return run
}

// conducted gives the run the confirmed conductor id.
func conducted(id string) func(run *jsjson.Object) {
	return func(run *jsjson.Object) {
		since, _ := run.Number("updatedAt")
		run.Set("conductor", jsjson.Obj("id", id, "since", since, "confirmed", true, "step", nil))
	}
}

// accepted is how many times the run's result was recorded.
func (w *raceWorld) accepted() int {
	w.t.Helper()
	entries, err := w.w.Store.History(context.Background(), w.run().ProjectID, 0, store.PageSize)
	if err != nil {
		w.t.Fatal(err)
	}
	count := 0
	for _, entry := range entries {
		if entry.Action == "run.result_recorded" && entry.TargetID == w.runID {
			count++
		}
	}
	return count
}

// A superseded conductor's step neither accepts its round nor records any other outcome over the run, and the
// new conductor follows the same execution and accepts its result exactly once.
func TestASupersededConductorsLateResultIsRefusedAndTheNewOneAcceptsItOnce(t *testing.T) {
	w := newRaceWorld(t, conducted("old"))
	late := make(chan error, 1)
	go func() {
		_, err := w.runs.Advance(context.Background(), w.runID, "old", 60_000)
		late <- err
	}()
	w.runner.waitStarted(t)
	replaced := w.edit(conducted("replacement"))
	w.runner.open()
	select {
	case <-late:
	case <-time.After(30 * time.Second):
		t.Fatal("the superseded step never ended")
	}
	run := w.run()
	if run.Revision != replaced.Revision || run.Status != cstore.RunStatusRunning || w.accepted() != 0 {
		t.Fatalf("the superseded step wrote: revision %v (replaced at %v), status %s, accepted %d", run.Revision,
			replaced.Revision, run.Status, w.accepted())
	}
	if outcome, err := w.runs.Advance(context.Background(), w.runID, "old", 50); err != nil || outcome.Next != ports.End {
		t.Fatalf("a later step of the old conductor answered %+v, %v", outcome, err)
	}
	if outcome, err := w.runs.Advance(context.Background(), w.runID, "replacement", 5_000); err != nil || outcome.Next != ports.End {
		t.Fatalf("the new conductor answered %+v, %v", outcome, err)
	}
	started, attached := w.runner.counts()
	if run := w.run(); run.Status != cstore.RunStatusCompleted || w.accepted() != 1 || started != 1 || attached != 1 {
		t.Fatalf("status %s, accepted %d times, started %d, followed %d", run.Status, w.accepted(), started, attached)
	}
}

// Two invocations of the same step at once — a retried state machine task while the first still runs elsewhere —
// both answer without failing the work, and the round is started and accepted once.
func TestARetriedStepRunTwiceAtOnceAcceptsTheRoundOnce(t *testing.T) {
	w := newRaceWorld(t, conducted("conductor"))
	if outcome, err := w.runs.Advance(context.Background(), w.runID, "conductor", 50); err != nil || outcome.Next != ports.Continue {
		t.Fatalf("the first step answered %+v, %v", outcome, err)
	}
	other := w.service()
	var group sync.WaitGroup
	answers := make([]error, 2)
	for i, runs := range []*Runs{w.runs, other} {
		group.Add(1)
		go func() {
			defer group.Done()
			_, answers[i] = runs.Advance(context.Background(), w.runID, "conductor", 5_000)
		}()
	}
	time.Sleep(30 * time.Millisecond)
	w.runner.open()
	group.Wait()
	for _, err := range answers {
		if err != nil {
			t.Fatalf("an invocation failed: %v", err)
		}
	}
	started, _ := w.runner.counts()
	if run := w.run(); run.Status != cstore.RunStatusCompleted || w.accepted() != 1 || started != 1 {
		t.Fatalf("status %s, accepted %d times, started %d", run.Status, w.accepted(), started)
	}
}

// Work cancelled while its model runs stops: it ends cancelled, and the result the execution would have answered
// later is never accepted.
func TestCancellingRunningWorkEndsItAndRefusesItsLateResult(t *testing.T) {
	w := newRaceWorld(t, nil)
	w.runs.Spawn(w.runID, ExecutionStep{})
	w.runner.waitStarted(t)
	run := w.run()
	if _, err := w.runs.Cancel(context.Background(), w.actor, run.ProjectID, w.runID, run.Revision); err != nil {
		t.Fatal(err)
	}
	if err := w.runs.Idle(context.Background()); err != nil {
		t.Fatal(err)
	}
	w.runner.open()
	if run := w.run(); run.Status != cstore.RunStatusCancelled || run.Stage != "cancelled" || w.accepted() != 0 || run.ActiveSince != nil {
		t.Fatalf("status %s stage %s, accepted %d, active since %v", run.Status, run.Stage, w.accepted(), run.ActiveSince)
	}
}

// Work whose repository snapshot is past its limit with text alone ends failed with that stage and why, at once:
// no execution starts, and it is neither retried as an infrastructure failure nor left preparing.
func TestWorkWhoseSnapshotIsPastItsLimitFailsWithWhyAndIsNotRetried(t *testing.T) {
	w := newRaceWorld(t, nil)
	w.source.refusal = &domain.SnapshotTooLarge{}
	w.runs.Spawn(w.runID, ExecutionStep{})
	if err := w.runs.Idle(context.Background()); err != nil {
		t.Fatal(err)
	}
	run := w.run()
	if run.Status != cstore.RunStatusFailed || run.Stage != domain.SnapshotTooLargeStage || run.Reason == nil ||
		*run.Reason != domain.SnapshotTooLargeReason || run.ActiveSince != nil {
		t.Fatalf("status %s stage %s reason %v, active since %v", run.Status, run.Stage, run.Reason, run.ActiveSince)
	}
	if _, retried := run.Retry.Get(); retried {
		t.Fatalf("the work waits for a retry: %+v", run.Retry)
	}
	if started, _ := w.runner.counts(); started != 0 || w.accepted() != 0 {
		t.Fatalf("started %d executions, accepted %d", started, w.accepted())
	}
}

// A step that notices a cancellation whose termination grace already ended does not wait for the work again: it
// records the end as unconfirmed, keeping the work's place, and the execution's late result changes nothing.
func TestAStopNoticedAfterItsGraceEndsTheWorkUnconfirmed(t *testing.T) {
	w := newRaceWorld(t, conducted("conductor"))
	if outcome, err := w.runs.Advance(context.Background(), w.runID, "conductor", 50); err != nil || outcome.Next != ports.Continue {
		t.Fatalf("the first step answered %+v, %v", outcome, err)
	}
	now := float64(w.w.Now())
	w.edit(func(run *jsjson.Object) {
		run.Set("cancelRequested", true).Set("cancelRequestedAt", now-50_000).Set("stage", "stopping")
	})
	if _, err := w.runs.Advance(context.Background(), w.runID, "conductor", 5_000); err != nil {
		t.Fatal(err)
	}
	ended := w.run()
	if ended.Status != cstore.RunStatusUnknown || ended.Stage != "termination_unknown" || !OccupiesSlot(ended) {
		t.Fatalf("status %s stage %s", ended.Status, ended.Stage)
	}
	w.runner.open()
	time.Sleep(50 * time.Millisecond)
	if run := w.run(); run.Revision != ended.Revision || w.accepted() != 0 {
		t.Fatalf("the late result wrote: revision %v, accepted %d", run.Revision, w.accepted())
	}
}

// After a restart, a round whose execution still runs on the runtime is followed to its result and accepted once,
// neither ended nor counted again; recovering again changes nothing more.
func TestARestartFollowsALiveRoundAndAcceptsItOnce(t *testing.T) {
	w := newRaceWorld(t, conducted("conductor"))
	// The step ends while the round runs, and the process stops: the execution is left running on the runtime,
	// the run still running with it.
	if outcome, err := w.runs.Advance(context.Background(), w.runID, "conductor", 50); err != nil || outcome.Next != ports.Continue {
		t.Fatalf("the step answered %+v, %v", outcome, err)
	}
	restarted := w.service()
	if err := restarted.Recover(context.Background()); err != nil {
		t.Fatal(err)
	}
	followed := w.run()
	if followed.Status != cstore.RunStatusRunning || len(w.runner.followed) != 1 {
		t.Fatalf("status %s after recovery, followed %v", followed.Status, w.runner.followed)
	}
	w.runner.open()
	if err := restarted.Idle(context.Background()); err != nil {
		t.Fatal(err)
	}
	started, attached := w.runner.counts()
	if run := w.run(); run.Status != cstore.RunStatusCompleted || w.accepted() != 1 || started != 1 || attached != 1 || run.Rounds != followed.Rounds {
		t.Fatalf("status %s, accepted %d, started %d, followed %d, rounds %v (were %v)", run.Status, w.accepted(), started, attached,
			run.Rounds, followed.Rounds)
	}
	completed := w.run()
	if err := w.service().Recover(context.Background()); err != nil {
		t.Fatal(err)
	}
	if run := w.run(); run.Revision != completed.Revision {
		t.Fatalf("a second recovery wrote revision %v over %v", run.Revision, completed.Revision)
	}
}

// After a restart that cannot follow a round — its execution is gone — the work waits for its owner with the
// active time it used, and keeps its rounds.
func TestARestartLeavesARoundWhoseExecutionIsGoneToItsOwner(t *testing.T) {
	w := newRaceWorld(t, nil)
	before := w.run()
	if err := w.runs.Recover(context.Background()); err != nil {
		t.Fatal(err)
	}
	run := w.run()
	if run.Status != cstore.AwaitingUser || run.Stage != "interrupted" || run.ActiveSince != nil || run.Rounds != before.Rounds {
		t.Fatalf("status %s stage %s, active since %v, rounds %v", run.Status, run.Stage, run.ActiveSince, run.Rounds)
	}
	if started, _ := w.runner.counts(); started != 0 {
		t.Fatalf("started %d executions", started)
	}
}

// Two admissions of the same work at once, as two requests to queue the same analysis race, admit one run: both
// are answered that run, and exactly one run record is written.
func TestConcurrentAdmissionsOfTheSameWorkAdmitOneRun(t *testing.T) {
	f := replaytest.Load(t, "testdata/typescript-runs.json.gz")
	for _, c := range f.Cases {
		var args runsArgs
		if c.Call != "enqueue" || c.Failure != nil || json.Unmarshal(c.Args, &args) != nil || args.Kind != "analysis" ||
			outsideRunsContract(t, f, c.Before) != "" {
			continue
		}
		before, after := replaytest.StateRecords(t, f, c.Before)["runs"], replaytest.StateRecords(t, f, c.After)["runs"]
		if len(after) != len(before)+1 {
			continue
		}
		w := startRaceWorld(t, f, c, args, nil)
		actor := replaytest.Actor(t, jsonOf(args.Actor))
		answers := make([]json.RawMessage, 2)
		failures := make([]error, 2)
		var group sync.WaitGroup
		for i, runs := range []*Runs{w.runs, w.service()} {
			group.Add(1)
			go func() {
				defer group.Done()
				answers[i], failures[i] = runs.Enqueue(context.Background(), actor, args.ProjectID, cstore.TaskKind(args.Kind), args.RequestID, EnqueueOptions{})
			}()
		}
		group.Wait()
		ids := map[string]bool{}
		for i, answer := range answers {
			if failures[i] != nil {
				t.Fatalf("an admission failed: %v", failures[i])
			}
			id, _ := replaytest.Object(t, answer).String("id")
			ids[id] = true
		}
		runs, err := w.w.Store.List(context.Background(), "runs", nil)
		if err != nil {
			t.Fatal(err)
		}
		if len(ids) != 1 || len(runs) != len(before)+1 {
			t.Fatalf("answered %d runs, %d runs stored (were %d)", len(ids), len(runs), len(before))
		}
		return
	}
	t.Fatal("no recorded admission of an analysis")
}
