package runshandler

import (
	"context"
	"encoding/json"
	"fmt"
	"slices"
	"sort"
	"strings"
	"sync"
	"testing"

	projectshandler "github.com/haandol/milo/server/internal/api/features/projects/handler"
	"github.com/haandol/milo/server/internal/api/features/projects/handler/replaytest"
	requestshandler "github.com/haandol/milo/server/internal/api/features/requests/handler"
	reviewhandler "github.com/haandol/milo/server/internal/api/features/review/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/api/platform/ports"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// runsKinds are the kinds testdata/typescript-runs.json.gz lists before and after each call.
var runsKinds = []string{"users", "memberships", "reviewers", "projects", "profiles", "baselines", "ontologies",
	"requests", "decisions", "runs", "pulls", "examples", "policies", "operations", "feedback", "reviews", "evolutions",
	"evaluationCases", "benchmarks", "factoryDefinitions", "factoryLoopDefinitions", "factoryDrafts",
	"runtimeExecutions", "ticketReviews", "ticketStatuses", "eventConnections", "screens", "patternPeriods"}

// runsArgs are a recorded call's arguments, with what its ports and hooks did.
type runsArgs struct {
	Actor     json.RawMessage `json:"actor"`
	ProjectID string          `json:"projectId"`
	Kind      string          `json:"kind"`
	RequestID *string         `json:"requestId"`
	Options   struct {
		ReviewID       string  `json:"reviewId"`
		ReviewRevision float64 `json:"reviewRevision"`
	} `json:"options"`
	Task     json.RawMessage `json:"task"`
	RunID    string          `json:"runId"`
	Revision float64         `json:"revision"`
	Input    struct {
		Revision float64 `json:"revision"`
		Reason   string  `json:"reason"`
	} `json:"input"`
	AdmittedBefore json.RawMessage `json:"admittedBefore"`
	Picks          bool            `json:"picks"`
	Horizon        *float64        `json:"horizon"`
	Conductor      string          `json:"conductor"`
	SliceMS        int64           `json:"sliceMs"`
	Ended          []string        `json:"ended"`
	Step           struct {
		Resuming bool    `json:"resuming"`
		Attach   *string `json:"attach"`
	} `json:"step"`
	Replay replayed `json:"replay"`
}

// Every call the TypeScript tests made on the runs service — queueing, pull tasks, cancellation, resumption,
// settlement, end confirmation, restart recovery, ticks, dispatcher passes, stop judgements, conductor steps and
// handovers, and the executions a spawn started — is made again on the Go service from the same records, project
// secrets and clock, with ports and hooks that answer as the TypeScript ones did. It answers the same failure and
// answer, writes the same records byte for byte (ids of new records and conductors mapped), records the same audit
// entries and operational log entries, and calls the runner, the conductors, the source provider and the hooks as
// the TypeScript service did. The test files are those testdata/typescript-runs.json.gz records.
func TestRunsAsTypeScript(t *testing.T) {
	f := replaytest.Load(t, "testdata/typescript-runs.json.gz")
	if len(f.Cases) == 0 {
		t.Fatal("no recorded calls")
	}
	for i, c := range f.Cases {
		t.Run(fmt.Sprintf("%s/%d %s", c.Call, i, c.Test), func(t *testing.T) {
			t.Parallel()
			replayRuns(t, f, c)
		})
	}
}

// outsideRunsContract names a kind of which the call started from a record the canonical-record contract refuses (a
// partial fixture value a TypeScript test stored): the Go store's readers refuse it, so the call says nothing of
// the service.
func outsideRunsContract(t *testing.T, f *replaytest.Fixture, index int) string {
	for kind, items := range f.States[index] {
		if _, err := cstore.Empty(kind); err != nil {
			continue
		}
		for _, item := range items {
			if err := refused(kind, f.Records[item]); err != nil {
				return kind + ": " + err.Error()
			}
		}
	}
	return ""
}

// refusals are, by kind and record text, what the canonical-record contract refused of the recorded records
// checked so far (a nil error for none): each is checked once per test process.
var refusals sync.Map // [2]string{kind, text} → refusal

type refusal struct{ err error }

func refused(kind, text string) error {
	key := [2]string{kind, text}
	if known, ok := refusals.Load(key); ok {
		return known.(refusal).err
	}
	err := cstore.Validate(kind, []byte(text))
	refusals.Store(key, refusal{err})
	return err
}

// replayHooks answers the composed hooks as the TypeScript hooks answered, and writes what a TypeScript hook wrote.
type replayHooks struct {
	t       *testing.T
	f       *replaytest.Fixture
	c       replaytest.Case
	w       *replaytest.World
	mu      sync.Mutex
	calls   []hookEntry
	next    int
	clock   *replayClock
	m       *mismatches
	called  []string
	mapping map[string]string
	// outcomes are the recorded pull task answers the executor gave, by the outcome it answered.
	outcomes map[*PullTaskOutcome]*jsjson.Object
}

func (h *replayHooks) take(hook, id string) *hookEntry {
	h.mu.Lock()
	defer h.mu.Unlock()
	h.called = append(h.called, hook+" "+id)
	if h.next >= len(h.calls) {
		h.m.add("an extra hook %s %s", hook, id)
		return nil
	}
	call := &h.calls[h.next]
	h.next++
	if call.Hook != hook {
		h.m.add("hook %d: %s, TypeScript called %s", h.next, hook, call.Hook)
		return nil
	}
	return call
}

// compare compares the records with those the TypeScript hook started from, once, when the hook begins.
func (h *replayHooks) compare(call *hookEntry) {
	if call == nil || call.Before == nil || call.compared {
		return
	}
	call.compared = true
	mapping := compareRecords(h.t, h.f, h.c.Before, *call.Before, storeState(h.t, h.w.Store), fmt.Sprintf("before hook %s", call.Hook))
	call.inverse = map[string]string{}
	for goID, tsID := range mapping {
		call.inverse[tsID] = goID
	}
}

// wrote writes what the TypeScript hook wrote, its ids mapped to those the Go call gave the records, and its
// audit entries.
func (h *replayHooks) wrote(call *hookEntry) {
	if call.Before == nil {
		return
	}
	h.compare(call)
	ctx := context.Background()
	writeRecords(h.t, h.w, h.m, call.Writes, call.inverse)
	for _, audit := range call.Audits {
		if err := h.w.Store.Atomic(ctx, func(ctx context.Context) error {
			return h.w.Store.Audit(ctx, audit.ProjectID, audit.ActorID, audit.Action, replaceAll(audit.TargetID, call.inverse), int64(audit.At))
		}); err != nil {
			h.m.add("hook audit: %v", err)
		}
	}
}

// recordWrite is a record a TypeScript port or hook wrote, as it left it.
type recordWrite struct {
	Kind   string          `json:"kind"`
	Record json.RawMessage `json:"record"`
}

// writeRecords writes records as a TypeScript port or hook wrote them, the TypeScript ids mapped to the Go call's.
func writeRecords(t *testing.T, w *replaytest.World, m *mismatches, writes []recordWrite, inverse map[string]string) {
	ctx := context.Background()
	for _, write := range writes {
		object := replaytest.Object(t, []byte(replaceAll(string(write.Record), inverse)))
		id, _ := object.String("id")
		project, _ := object.String("projectId")
		revision, _ := object.Number("revision")
		body := string(jsjson.MustStringify(object))
		if _, err := w.Pool.Exec(ctx, "INSERT INTO documents(kind,id,project_id,revision,body) VALUES($1,$2,$3,$4,$5) "+
			"ON CONFLICT (kind,id) DO UPDATE SET project_id=EXCLUDED.project_id, revision=EXCLUDED.revision, body=EXCLUDED.body",
			write.Kind, id, project, int64(revision), body); err != nil {
			m.add("port write: %v", err)
		}
		if _, err := w.Pool.Exec(ctx, "INSERT INTO revisions(kind,id,revision,project_id,body) VALUES($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING",
			write.Kind, id, int64(revision), project, body); err != nil {
			m.add("port write: %v", err)
		}
	}
}

// answer is a hook call's recorded answer: the clock moves to when it came, and what the hook wrote is written.
func (h *replayHooks) answer(call *hookEntry) error {
	if call == nil {
		return nil
	}
	if call.Now != nil {
		h.clock.set(*call.Now)
	}
	h.wrote(call)
	return call.err()
}

func (h *replayHooks) runHook(name string) func(ctx context.Context, run *cstore.RunsClass) error {
	return func(_ context.Context, run *cstore.RunsClass) error {
		return h.answer(h.take(name, run.ID))
	}
}

// install composes the fake hooks the TypeScript service had when the call began.
func (h *replayHooks) install(runs *Runs, present []string) {
	has := func(name string) bool { return slices.Contains(present, name) }
	if has("onChange") {
		runs.OnChange = h.runHook("onChange")
	}
	if has("onPullTask") {
		runs.OnPullTask = h.runHook("onPullTask")
	}
	if has("onBenchmark") {
		runs.OnBenchmark = h.runHook("onBenchmark")
	}
	if has("onImprovementEvaluation") {
		runs.OnImprovementEvaluation = func(_ context.Context, runID string) error {
			return h.answer(h.take("onImprovementEvaluation", runID))
		}
	}
	if has("beforeRetry") {
		runs.BeforeRetry = func(_ context.Context, run *cstore.RunsClass) (bool, error) {
			call := h.take("beforeRetry", run.ID)
			if err := h.answer(call); err != nil || call == nil {
				return false, err
			}
			var answer bool
			_ = json.Unmarshal(call.Answer, &answer)
			return answer, nil
		}
	}
	if has("onRound") {
		runs.OnRound = func(_ context.Context, run *cstore.RunsClass, round runtimeplatform.ModelCallRound) error {
			call := h.take("onRound", run.ID)
			if call != nil {
				var args struct {
					Round struct {
						WorkID string            `json:"workId"`
						Calls  []json.RawMessage `json:"calls"`
					} `json:"round"`
				}
				_ = json.Unmarshal(call.Args, &args)
				if args.Round.WorkID != round.WorkID || len(args.Round.Calls) != len(round.Calls) {
					h.m.add("onRound with round %s (%d calls), TypeScript %s (%d calls)", round.WorkID, len(round.Calls),
						args.Round.WorkID, len(args.Round.Calls))
				}
			}
			return h.answer(call)
		}
	}
	if has("onReviewCollected") {
		runs.OnReviewCollected = func(_ context.Context, round runtimeplatform.ModelCallRound) error {
			return h.answer(h.take("onReviewCollected", round.WorkID))
		}
	}
	if has("onEnded") {
		runs.OnEnded = func(run *cstore.RunsClass, started *float64, earlierRounds float64, ended, firstEnd bool) {
			call := h.take("onEnded", run.ID)
			if call == nil {
				return
			}
			var args struct {
				Started       *float64 `json:"started"`
				EarlierRounds float64  `json:"earlierRounds"`
				Ended         bool     `json:"ended"`
				FirstEnd      bool     `json:"firstEnd"`
			}
			_ = json.Unmarshal(call.Args, &args)
			same := (started == nil) == (args.Started == nil) && (started == nil || *started == *args.Started)
			if !same || earlierRounds != args.EarlierRounds || ended != args.Ended || firstEnd != args.FirstEnd {
				h.m.add("onEnded %s (%v, %v, %v, %v), TypeScript (%v, %v, %v, %v)", run.ID, optionalNumber(started), earlierRounds, ended,
					firstEnd, optionalNumber(args.Started), args.EarlierRounds, args.Ended, args.FirstEnd)
			}
		}
	}
	if has("pullTasks") {
		runs.PullTasks = replayTasks{h}
	}
}

func optionalNumber(value *float64) any {
	if value == nil {
		return nil
	}
	return *value
}

// replayTasks is the pull task executor answering as the TypeScript one answered, its lifecycle callbacks invoked
// as the TypeScript executor invoked them.
type replayTasks struct{ h *replayHooks }

func (p replayTasks) Run(ctx context.Context, run *cstore.RunsClass, lifecycle *runtimeplatform.Lifecycle) (*PullTaskOutcome, error) {
	call := p.h.take("pullTasks", run.ID)
	if call == nil {
		return nil, fmt.Errorf("an unexpected pull task")
	}
	// The TypeScript records before the executor ran are the records before its lifecycle callbacks wrote.
	p.h.compare(call)
	if err := replayLifecycle(ctx, "pull task", call.Events, lifecycle, p.h.m); err != nil {
		_ = p.h.answer(call)
		return nil, err
	}
	if err := p.h.answer(call); err != nil {
		return nil, err
	}
	outcome, err := pullOutcome(call.Answer)
	if err != nil {
		p.h.m.add("pull task answer: %v", err)
		return nil, err
	}
	p.h.mu.Lock()
	if p.h.outcomes == nil {
		p.h.outcomes = map[*PullTaskOutcome]*jsjson.Object{}
	}
	p.h.outcomes[outcome] = replaytest.Object(p.h.t, call.Answer)
	p.h.mu.Unlock()
	return outcome, nil
}

// pullOutcome reads a recorded pull task result.
func pullOutcome(raw json.RawMessage) (*PullTaskOutcome, error) {
	var answer struct {
		Checks      []cstore.CheckResult   `json:"checks"`
		PullReview  *cstore.RunPullReview  `json:"pullReview"`
		Model       *string                `json:"model"`
		ToolVersion *string                `json:"toolVersion"`
		Usage       *cstore.Usage          `json:"usage"`
		Changes     []cstore.FileChange    `json:"changes"`
		Rounds      *float64               `json:"rounds"`
		Improvement *cstore.RunImprovement `json:"improvement"`
		Attempts    []cstore.RunAttempt    `json:"attempts"`
	}
	if err := json.Unmarshal(raw, &answer); err != nil {
		return nil, err
	}
	return &PullTaskOutcome{Checks: answer.Checks, PullReview: answer.PullReview, Model: answer.Model, ToolVersion: answer.ToolVersion,
		Usage: answer.Usage, Changes: answer.Changes, Rounds: answer.Rounds, Improvement: answer.Improvement, Attempts: answer.Attempts}, nil
}

func replayRuns(t *testing.T, f *replaytest.Fixture, c replaytest.Case) {
	if kind := outsideRunsContract(t, f, c.Before); kind != "" {
		t.Skipf("the TypeScript test stored a record outside the contract (%s)", kind)
	}
	var args runsArgs
	if err := json.Unmarshal(c.Args, &args); err != nil {
		t.Fatal(err)
	}
	if reason := graceOverBeforeTheStep(t, f, c, args); reason != "" {
		t.Skip(reason)
	}
	replay := args.Replay
	for _, call := range replay.Runner {
		if call.Operation == "perform" && call.Failure == nil {
			if _, _, err := decodeWork(call.Answer); err != nil {
				t.Skipf("the TypeScript runner answered a result outside the runtime contract: %v", err)
			}
		}
	}
	m := &mismatches{}
	clock := &replayClock{value: int64(c.Now), lastSource: int64(c.Now)}
	runner := &fakeRunner{calls: replay.Runner, clock: clock, m: m, answers: map[*runtimeplatform.WorkResult]*jsjson.Object{}}
	var port runtimeplatform.Runner = runner
	if replay.Observes {
		port = observingRunner{runner}
	}
	trackers := &replayTrackers{declared: declaredCapabilities(t, jsonOf(replay.Capabilities)), m: m}
	var logMu sync.Mutex
	var logged []string
	traced := &tracedSource{clock: clock}
	w := replaytest.Start(t, f, c, c.Source, func(d *platform.Dependencies) {
		traced.Port = d.Source
		d.Source = traced
		d.Runner = port
		d.Events = trackers
		d.Now = clock.now
		d.DecisionBasis = requestshandler.RelevantDecisionBasis
		d.OperationsLog = func(entry platform.OperationsLogEntry) {
			logMu.Lock()
			defer logMu.Unlock()
			logged = append(logged, string(jsjson.MustStringify(entry.Object())))
		}
	})
	clock.mu.Lock()
	clock.world = w.Now
	clock.mu.Unlock()
	runner.write = func(writes []recordWrite) { writeRecords(t, w, m, writes, nil) }
	earlierRevisions(t, w, replay.Revisions)
	runs := NewRuns(w.Ctx, projectshandler.NewApprovals(w.Ctx, requestshandler.DecisionScope{Ctx: w.Ctx}), reviewhandler.AcceptReview)
	runs.resultObject = runner.resultObject
	var spawned []string
	var spawnMu sync.Mutex
	runs.spawner = func(id string, step ExecutionStep) {
		spawnMu.Lock()
		defer spawnMu.Unlock()
		spawned = append(spawned, fmt.Sprintf("%s %v %s", id, step.Resuming, step.Attach))
	}
	hooks := &replayHooks{t: t, f: f, c: c, w: w, calls: replay.Hooks, clock: clock, m: m}
	hooks.install(runs, replay.Present)
	runs.pullTaskObject = func(outcome *PullTaskOutcome) *jsjson.Object {
		hooks.mu.Lock()
		defer hooks.mu.Unlock()
		if object, ok := hooks.outcomes[outcome]; ok {
			return object.Clone()
		}
		m.add("a pull task outcome the executor did not answer")
		return jsjson.Obj()
	}
	conductors := &fakeConductors{calls: replay.Conductors, clock: clock, m: m}
	var conductorPort ports.ConductorPort = conductors
	if replay.FirstStepMS != nil {
		conductorPort = timedConductors{fakeConductors: conductors, firstStep: int64(*replay.FirstStepMS)}
	}

	result, failure := callRuns(t, runs, c, args, conductorPort, &fakePicks{calls: replay.Picks, clock: clock, m: m})

	if got, want := codeText(failure), recordedText(c.Failure); got != want {
		t.Errorf("failure %q (%v), want %q", got, failure, want)
	}
	mapping := compareRecords(t, f, c.Before, c.After, storeState(t, w.Store), "records")
	if c.Failure == nil {
		got, want := replaceAll(string(jsjson.MustStringify(result)), mapping), string(jsjson.MustStringify(jsonOf(c.Result)))
		if want == "null" && rejudgesHandover(t, f, c, result) {
			want = got
		}
		if got != want {
			t.Errorf("answer:\n got %s\nwant %s", got, want)
		}
	}
	compareAudits(t, f, c, w, mapping)
	for _, problem := range m.all() {
		t.Error(replaceAll(problem, mapping))
	}
	for _, problem := range m.compared(mapping) {
		t.Error(problem)
	}
	if runner.next != len(runner.calls) {
		t.Errorf("runner calls: %d made, TypeScript made %d", runner.next, len(runner.calls))
	}
	if conductors.next != len(conductors.calls) {
		t.Errorf("conductor calls: %d made, TypeScript made %d", conductors.next, len(conductors.calls))
	}
	var wantStarts []string
	for _, call := range replay.Conductors {
		if call.Operation == "start" {
			wantStarts = append(wantStarts, call.RunID+" "+call.Conductor)
		}
	}
	if got := mappedAll(conductors.started, mapping); !slices.Equal(got, wantStarts) {
		t.Errorf("conductor starts %q, want %q", got, wantStarts)
	}
	if w.Source.Calls() != len(c.Source) || slices.ContainsFunc(traced.operations, func(operation string) bool { return strings.Contains(operation, "an unexpected source call") }) {
		var want []string
		for _, call := range c.Source {
			operation := call.Operation
			if operation == "snapshot" {
				var inputs []string
				_ = json.Unmarshal(call.Input, &inputs)
				operation += " " + strings.Join(inputs, " ")
			}
			want = append(want, operation)
		}
		t.Errorf("source calls: %d made %q, TypeScript made %d %q", w.Source.Calls(), traced.operations, len(c.Source), want)
	}
	var wantHooks []string
	for _, hook := range c.Hooks {
		id, _ := replaytest.Object(t, hook.Args).String("id")
		wantHooks = append(wantHooks, hook.Hook+" "+id)
	}
	if got := mappedAll(hooks.called, mapping); !slices.Equal(got, wantHooks) {
		t.Errorf("hooks %q, want %q", got, wantHooks)
	}
	var wantLogs []string
	for _, entry := range replay.Logs {
		wantLogs = append(wantLogs, string(jsjson.MustStringify(jsonOf(entry))))
	}
	if got := mappedAll(logged, mapping); !slices.Equal(got, wantLogs) {
		t.Errorf("operational log:\n got %q\nwant %q", got, wantLogs)
	}
	var wantSpawns []string
	for _, spawn := range replay.Spawned {
		wantSpawns = append(wantSpawns, fmt.Sprintf("%s %v %s", spawn.ID, spawn.Step.Resuming, recordedText(spawn.Step.Attach)))
	}
	if got := mappedAll(spawned, mapping); !slices.Equal(got, wantSpawns) {
		t.Errorf("spawns %q, want %q", got, wantSpawns)
	}
}

// callRuns makes the recorded call on the Go service and answers what it answered as JSON.
func callRuns(t *testing.T, runs *Runs, c replaytest.Case, args runsArgs, conductors ports.ConductorPort, picks *fakePicks) (any, error) {
	ctx := t.Context()
	actor := func() *cstore.User { return replaytest.Actor(t, jsonOf(args.Actor)) }
	stored := func(raw json.RawMessage, err error) (any, error) {
		if err != nil || raw == nil {
			return nil, err
		}
		return jsonOf(raw), nil
	}
	instant := func(at *float64, err error) (any, error) {
		if err != nil || at == nil {
			return nil, err
		}
		return *at, nil
	}
	switch c.Call {
	case "enqueue":
		return stored(runs.Enqueue(ctx, actor(), args.ProjectID, cstore.TaskKind(args.Kind), args.RequestID,
			EnqueueOptions{ReviewID: args.Options.ReviewID, ReviewRevision: args.Options.ReviewRevision}))
	case "enqueuePullTask":
		var task struct {
			PullID      string            `json:"pullId"`
			Kind        cstore.RunKind    `json:"kind"`
			HeadSHA     string            `json:"headSha"`
			BaseSHA     string            `json:"baseSha"`
			Fingerprint string            `json:"fingerprint"`
			Failures    []json.RawMessage `json:"failures"`
		}
		if err := json.Unmarshal(args.Task, &task); err != nil {
			t.Fatal(err)
		}
		var failures []any
		for _, failure := range task.Failures {
			failures = append(failures, jsonOf(failure))
		}
		return stored(runs.EnqueuePullTask(ctx, actor(), args.ProjectID, PullTask{PullID: task.PullID, Kind: task.Kind,
			HeadSHA: task.HeadSHA, BaseSHA: task.BaseSHA, Fingerprint: task.Fingerprint, Failures: failures}))
	case "cancel":
		return stored(runs.Cancel(ctx, actor(), args.ProjectID, args.RunID, args.Revision))
	case "resume":
		return stored(runs.Resume(ctx, actor(), args.ProjectID, args.RunID, args.Revision))
	case "resumeHeld":
		return stored(runs.ResumeHeld(ctx, args.RunID))
	case "settleEnd":
		return stored(runs.SettleEnd(ctx, actor(), args.ProjectID, args.RunID, Settlement{Revision: args.Input.Revision, Reason: args.Input.Reason}))
	case "confirmEnds":
		return nil, runs.ConfirmEnds(ctx)
	case "recover":
		return nil, runs.Recover(ctx)
	case "recoverPublications":
		return nil, runs.RecoverPublications(ctx, infinite(args.AdmittedBefore))
	case "tick":
		return nil, runs.Tick(ctx)
	case "dispatch":
		options := DispatchOptions{}
		if args.Picks {
			options.Picks = picks.pick
		}
		return instant(runs.Dispatch(ctx, conductors, options))
	case "judgeStops":
		return instant(runs.JudgeStops(ctx, conductors, args.Horizon))
	case "advance":
		outcome, err := runs.Advance(ctx, args.RunID, args.Conductor, args.SliceMS)
		if err != nil {
			return nil, err
		}
		answer := jsjson.Obj("next", string(outcome.Next))
		if outcome.Next == ports.Wait {
			answer.Set("until", float64(outcome.Until))
		}
		return answer, nil
	case "handover":
		return runs.Handover(ctx, args.RunID, args.Conductor, conductors)
	case "conductorsEnded":
		return nil, runs.ConductorsEnded(ctx, args.Ended)
	case "unconfirmedEnd":
		runs.UnconfirmedEnd(ctx, args.RunID)
		return nil, nil
	case "execute":
		work := newExecution(context.Background())
		runs.mu.Lock()
		runs.running[args.RunID] = work
		runs.mu.Unlock()
		err := runs.execute(ctx, args.RunID, work, ExecutionStep{Resuming: args.Step.Resuming, Attach: recordedText(args.Step.Attach)})
		runs.mu.Lock()
		delete(runs.running, args.RunID)
		runs.mu.Unlock()
		close(work.done)
		return nil, err
	}
	t.Fatalf("an unknown call %s", c.Call)
	return nil, nil
}

// storeState is every record of the store of the recorded kinds, by kind and id, each as its JSON.
func storeState(t *testing.T, s *store.Store) map[string]map[string]string {
	out := map[string]map[string]string{}
	for _, kind := range runsKinds {
		raws, err := s.List(context.Background(), store.Kind(kind), nil)
		if err != nil {
			t.Error(err)
			continue
		}
		for _, raw := range raws {
			id, text := replaytest.RecordText(t, raw)
			if out[kind] == nil {
				out[kind] = map[string]string{}
			}
			out[kind][id] = text
		}
	}
	return out
}

// compareRecords compares the store's records with the recorded set want, the records the Go call created and the
// conductors it named mapped to the TypeScript call's, and answers that mapping (Go id to TypeScript id).
func compareRecords(t *testing.T, f *replaytest.Fixture, beforeIndex, wantIndex int, goAfter map[string]map[string]string, label string) map[string]string {
	t.Helper()
	before := replaytest.StateRecords(t, f, beforeIndex)
	wanted := replaytest.StateRecords(t, f, wantIndex)
	mapping := freshRunIDs(t, before, goAfter, wanted)
	conductorIDs(t, before, goAfter, wanted, mapping)
	for _, kind := range runsKinds {
		records := wanted[kind]
		for id, text := range records {
			found := false
			for goID, goText := range goAfter[kind] {
				if goID == id || mapping[goID] == id {
					found = true
					if got := replaceAll(goText, mapping); got != text {
						t.Errorf("%s: %s %s:\n got %s\nwant %s", label, kind, id, got, text)
					}
				}
			}
			if !found {
				t.Errorf("%s: %s %s was not written", label, kind, id)
			}
		}
		for goID, goText := range goAfter[kind] {
			if _, ok := records[goID]; !ok && mapping[goID] == "" {
				t.Errorf("%s: %s %s was written, TypeScript wrote no such record: %s", label, kind, goID, goText)
			}
		}
	}
	return mapping
}

// conductorIDs maps the conductors and step invocations the Go call recorded on runs to those the TypeScript call
// recorded on the same runs: each is a fresh UUID.
func conductorIDs(t *testing.T, before, goAfter, tsAfter map[string]map[string]string, mapping map[string]string) {
	for goID, goText := range goAfter["runs"] {
		tsID := goID
		if mapped := mapping[goID]; mapped != "" {
			tsID = mapped
		}
		tsText, ok := tsAfter["runs"][tsID]
		if !ok {
			continue
		}
		mine, theirs := replaytest.Object(t, []byte(goText)), replaytest.Object(t, []byte(tsText))
		pair := func(a, b any) {
			x, _ := a.(string)
			y, _ := b.(string)
			if x != "" && y != "" && x != y && !strings.Contains(before["runs"][goID], x) {
				mapping[x] = y
			}
		}
		x, _ := mine.Object("conductor")
		y, _ := theirs.Object("conductor")
		if x != nil && y != nil {
			pair(field(x, "id"), field(y, "id"))
			pair(field(x, "step"), field(y, "step"))
		}
		pair(field(mine, "segmentSpanned"), field(theirs, "segmentSpanned"))
	}
}

// runSignature is a record with its id and connection credential set aside, the ids mapped so far replaced.
func runSignature(t *testing.T, text string, mapping map[string]string) string {
	object := replaytest.Object(t, []byte(replaceAll(text, mapping))).Clone().Set("id", "")
	if connection, ok := object.Object("connection"); ok {
		object.Set("connection", connection.Clone().Set("credentialId", ""))
	}
	return string(jsjson.MustStringify(object))
}

// freshRunIDs maps the ids of the records the Go call created to those the TypeScript call created: a new record
// is the TypeScript one that reads the same once both ids are set aside and the ids mapped so far are replaced,
// matched again until nothing more matches; when nothing matches, a last one of a kind left on each side is
// mapped, and matching goes on (as replaytest does).
func freshRunIDs(t *testing.T, before, goAfter, tsAfter map[string]map[string]string) map[string]string {
	mapping := map[string]string{}
	fresh := func(kind string, mine, theirs map[string]string, mapped func(string) bool) []string {
		var ids []string
		for id := range mine {
			if _, old := before[kind][id]; !old && !mapped(id) {
				if _, both := theirs[id]; !both {
					ids = append(ids, id)
				}
			}
		}
		sort.Strings(ids)
		return ids
	}
	sides := func(kind string) ([]string, []string) {
		taken := map[string]bool{}
		for _, id := range mapping {
			taken[id] = true
		}
		goNew := fresh(kind, goAfter[kind], tsAfter[kind], func(id string) bool { _, ok := mapping[id]; return ok })
		tsNew := fresh(kind, tsAfter[kind], goAfter[kind], func(id string) bool { return taken[id] })
		return goNew, tsNew
	}
	for {
		changed := false
		for _, kind := range runsKinds {
			goNew, tsNew := sides(kind)
			bySignature := map[string][]string{}
			for _, id := range tsNew {
				key := runSignature(t, tsAfter[kind][id], nil)
				bySignature[key] = append(bySignature[key], id)
			}
			for _, id := range goNew {
				if found := bySignature[runSignature(t, goAfter[kind][id], mapping)]; len(found) == 1 {
					mapping[id] = found[0]
					changed = true
				}
			}
		}
		if changed {
			continue
		}
		for _, kind := range runsKinds {
			if goNew, tsNew := sides(kind); len(goNew) == 1 && len(tsNew) == 1 {
				mapping[goNew[0]] = tsNew[0]
				changed = true
				break
			}
		}
		if !changed {
			return mapping
		}
	}
}

// compareAudits compares the store's audit entries with those of the TypeScript call, as multisets.
func compareAudits(t *testing.T, f *replaytest.Fixture, c replaytest.Case, w *replaytest.World, mapping map[string]string) {
	if c.Audits == nil {
		return
	}
	projects := []string{"installation"}
	for id := range replaytest.StateRecords(t, f, c.After)["projects"] {
		projects = append(projects, id)
	}
	for id := range storeState(t, w.Store)["projects"] {
		if !slices.Contains(projects, id) {
			projects = append(projects, id)
		}
	}
	before := map[string]int{}
	var audits, wantAudits []string
	for _, id := range projects {
		entries, err := w.Store.History(t.Context(), id, 0, store.PageSize)
		if err != nil {
			t.Fatal(err)
		}
		for _, entry := range entries {
			audits = append(audits, replaceAll(strings.Join([]string{id, entry.ActorID, entry.Action, entry.TargetID,
				jsjson.FormatNumber(float64(entry.At))}, " "), mapping))
		}
	}
	_ = before
	for _, entry := range *c.Audits {
		wantAudits = append(wantAudits, strings.Join([]string{entry.ProjectID, entry.ActorID, entry.Action, entry.TargetID,
			jsjson.FormatNumber(entry.At)}, " "))
	}
	slices.Sort(audits)
	slices.Sort(wantAudits)
	if !slices.Equal(audits, wantAudits) {
		t.Errorf("audit entries:\n got %q\nwant %q", audits, wantAudits)
	}
}

func replaceAll(text string, mapping map[string]string) string {
	for from, to := range mapping {
		text = strings.ReplaceAll(text, from, to)
	}
	return text
}

func mappedAll(values []string, mapping map[string]string) []string {
	out := make([]string, len(values))
	for i, value := range values {
		out[i] = replaceAll(value, mapping)
	}
	return out
}

// graceOverBeforeTheStep is why a step or an execution of work whose recorded cancellation's termination grace
// ended before the call began says nothing the Go service can make again, or "". Both services ask the work to stop
// with its grace counted from the recorded cancellation, so the grace timer is due at once (max(0, cancelled + 30 s -
// now)), and both race it against the execution's own answer to the stop: the end is recorded as cancelled (held for
// a hold) when the answer comes first and as unconfirmed (termination_unknown) when the timer does. On the
// TypeScript tests' in-memory store every read before the runner's answer is a microtask, so the answer always beats
// the timer; with that store deferring each read and write by one macrotask the same TypeScript tests record
// termination_unknown, as the Go service does on PostgreSQL. The operations decision lets either stand: work asked to
// stop ends, or is marked as having an unconfirmed end, within 30 seconds of the judgement that first found the stop.
// The TypeScript tests that pin the in-memory outcome are ticket-steps.test.ts "cancels the work once the ticket
// reaches a terminal state, never starting it again" and dispatch-ticks.test.ts "stop at the next tick when a person
// moves one out of the work states right after a tick read it" (200 ms and 1000 ms).
// TestAStopNoticedAfterItsGraceEndsTheWorkUnconfirmed covers the Go outcome.
func graceOverBeforeTheStep(t *testing.T, f *replaytest.Fixture, c replaytest.Case, args runsArgs) string {
	if c.Call != "advance" && c.Call != "execute" {
		return ""
	}
	before := replaytest.StateRecords(t, f, c.Before)["runs"][args.RunID]
	after := replaytest.StateRecords(t, f, c.After)["runs"][args.RunID]
	if before == "" || after == "" {
		return ""
	}
	var run, ended struct {
		Status            string   `json:"status"`
		CancelRequested   bool     `json:"cancelRequested"`
		CancelRequestedAt *float64 `json:"cancelRequestedAt"`
	}
	_ = json.Unmarshal([]byte(before), &run)
	_ = json.Unmarshal([]byte(after), &ended)
	if run.Status != "running" || !run.CancelRequested || run.CancelRequestedAt == nil ||
		*run.CancelRequestedAt+domain.TerminationGraceMS > c.Now || ended.Status == "unknown" {
		return ""
	}
	return "the cancellation's termination grace ended before the call: whether its end is cancelled or unconfirmed rests " +
		"on whether the execution's answer beats a grace timer due at once, which the TypeScript in-memory store's timing decides"
}

// rejudgesHandover reports whether a judgement (judgeStops, or dispatch's own) the TypeScript server answered with
// no next judgement answers, in Go, the re-judgement specs/run-machine finding 2 adds: the call handed running work
// that has to stop to a conductor it started again and confirmed, or put in place of one that ended, and a
// judgement that hands work to a conductor it started now judges that work
// again within ports.ListedRejudgeMS (at its deadline, if sooner), as it does work a listed conductor follows. The
// TypeScript answer pinned the defect: that conductor's execution could end before its first step, its end's
// notice lost, leaving the stop unjudged until the next scheduled pass. Any other difference still fails.
func rejudgesHandover(t *testing.T, f *replaytest.Fixture, c replaytest.Case, result any) bool {
	t.Helper()
	next, ok := result.(float64)
	if (c.Call != "dispatch" && c.Call != "judgeStops") || !ok || next <= c.Now || next > c.Now+ports.ListedRejudgeMS {
		return false
	}
	before, after := replaytest.StateRecords(t, f, c.Before)["runs"], replaytest.StateRecords(t, f, c.After)["runs"]
	for id, raw := range before {
		var run, judged cstore.RunsClass
		if json.Unmarshal([]byte(raw), &run) != nil || json.Unmarshal([]byte(after[id]), &judged) != nil {
			continue
		}
		was, had := run.Conductor.Get()
		now, has := judged.Conductor.Get()
		restarted := had && !was.Confirmed && now.ID == was.ID
		replaced := had && now.ID != was.ID
		if run.Status == cstore.RunStatusRunning && judged.Status == cstore.RunStatusRunning && has && now.Confirmed &&
			(restarted || replaced) {
			return true
		}
	}
	return false
}

// earlierRevisions keeps the earlier revisions of records the TypeScript store held, as the history a read by
// revision finds; the records' current revisions stay as they are.
func earlierRevisions(t *testing.T, w *replaytest.World, revisions []recordWrite) {
	for _, write := range revisions {
		object := replaytest.Object(t, write.Record)
		id, _ := object.String("id")
		project, _ := object.String("projectId")
		revision, _ := object.Number("revision")
		if _, err := w.Pool.Exec(context.Background(), "INSERT INTO revisions(kind,id,revision,project_id,body) VALUES($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING",
			write.Kind, id, int64(revision), project, string(jsjson.MustStringify(object))); err != nil {
			t.Fatal(err)
		}
	}
}
