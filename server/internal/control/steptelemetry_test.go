package control

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"

	observabilityhandler "github.com/haandol/milo/server/internal/api/features/observability/handler"
	runshandler "github.com/haandol/milo/server/internal/api/features/runs/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/api/platform/ports"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	"github.com/haandol/milo/server/internal/api/platform/telemetry"
	"github.com/haandol/milo/server/internal/api/services"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// The cases of tests/control-step-telemetry.test.ts, against the Go port. Each case seeds the records its
// TypeScript test had built when it made the named control-plane call, and the world's runner and source answer
// as the TypeScript ports answered in that test (stReplay): the runner's plan, build and evaluation answers in
// the order the test received them, the source's probe, snapshot and publication. The TypeScript tests of runs
// that conductor steps advance ran on the system clock, as these do; the cancelled-work cases move the world's
// clock as the TypeScript tests moved theirs.

// stRunner is the world's fake runner, which counts the builds it started (the TypeScript FixtureRunner's
// started, which leaves plan and evaluation phases out), can ignore its cancellation (outlives), and reads a run's
// executions again as observe answers (runner.observe; absent while observe is nil).
type stRunner struct {
	*fakeRunner
	outlives bool

	stMu    sync.Mutex
	builds  int
	observe func() runtimeplatform.Observation
}

var (
	_ runtimeplatform.Runner   = (*stRunner)(nil)
	_ runtimeplatform.Observer = (*stRunner)(nil)
)

func (r *stRunner) Perform(ctx context.Context, input any, lifecycle *runtimeplatform.Lifecycle) (*runtimeplatform.WorkResult, error) {
	if phase := phaseOf(input); lifecycle != nil && lifecycle.Attach == "" && lifecycle.Started != nil && phase != "plan" && phase != "evaluate" {
		counted := *lifecycle
		started := lifecycle.Started
		counted.Started = func(ctx context.Context, workID string) (float64, error) {
			remaining, err := started(ctx, workID)
			r.stMu.Lock()
			r.builds++
			r.stMu.Unlock()
			return remaining, err
		}
		lifecycle = &counted
	}
	if r.outlives {
		// The execution does not end when it is asked to (a new signal of its own in the TypeScript test).
		ctx = context.WithoutCancel(ctx)
	}
	return r.fakeRunner.Perform(ctx, input, lifecycle)
}

func (r *stRunner) Observe(context.Context, string, runtimeplatform.CollectedRounds) (runtimeplatform.Observation, error) {
	r.stMu.Lock()
	observe := r.observe
	r.stMu.Unlock()
	if observe == nil {
		return "", errors.ErrUnsupported
	}
	return observe(), nil
}

func (r *stRunner) setObserve(observe func() runtimeplatform.Observation) {
	r.stMu.Lock()
	defer r.stMu.Unlock()
	r.observe = observe
}

func (r *stRunner) buildsSoFar() int {
	r.stMu.Lock()
	defer r.stMu.Unlock()
	return r.builds
}

// stReplay answers runner and source calls with the recorded answers of a TypeScript test: per runner phase and
// per source operation in the order they were given, the last one again once they ran out.
type stReplay struct {
	mu     sync.Mutex
	work   map[string][]json.RawMessage
	source map[string][]json.RawMessage
	served map[string]int
	// answered observes each runner answer by phase before it is given.
	answered func(phase string)
}

func stReplayOf(t *testing.T, test *recordedTestCase) *stReplay {
	t.Helper()
	r := &stReplay{work: map[string][]json.RawMessage{}, source: map[string][]json.RawMessage{}, served: map[string]int{}}
	for _, call := range test.Calls {
		for _, port := range call.Ports {
			if port.Failure != nil || port.Pending || len(port.Answer) == 0 || string(port.Answer) == "null" {
				continue
			}
			switch port.Port {
			case "runner":
				var args []json.RawMessage
				var input struct {
					Phase string `json:"phase"`
				}
				if err := json.Unmarshal(port.Args, &args); err != nil || len(args) == 0 || json.Unmarshal(args[0], &input) != nil {
					t.Fatalf("a recorded runner call's input: %s", port.Args)
				}
				phase := input.Phase
				if phase != "plan" && phase != "evaluate" {
					phase = "build"
				}
				r.work[phase] = append(r.work[phase], port.Answer)
			case "source":
				r.source[port.Operation] = append(r.source[port.Operation], port.Answer)
			}
		}
	}
	return r
}

func (r *stReplay) next(answers map[string][]json.RawMessage, key, prefix string) (json.RawMessage, bool) {
	r.mu.Lock()
	defer r.mu.Unlock()
	recorded := answers[key]
	if len(recorded) == 0 {
		return nil, false
	}
	n := r.served[prefix+key]
	r.served[prefix+key]++
	return recorded[min(n, len(recorded)-1)], true
}

// install makes the world's runner and source answer as recorded.
func (r *stReplay) install(t *testing.T, w *world) {
	t.Helper()
	w.runner.mu.Lock()
	w.runner.respond = func(_ context.Context, input any, workID string) (*runtimeplatform.WorkResult, error) {
		phase := phaseOf(input)
		if phase != "plan" && phase != "evaluate" {
			phase = "build"
		}
		r.mu.Lock()
		answered := r.answered
		r.mu.Unlock()
		if answered != nil {
			answered(phase)
		}
		raw, ok := r.next(r.work, phase, "runner ")
		if !ok {
			return nil, &runtimeplatform.InfrastructureFailure{Code: "tool_unavailable"}
		}
		return stWorkResult(raw, workID)
	}
	w.runner.mu.Unlock()
	decode := func(operation string, out func(raw json.RawMessage) (any, error)) {
		w.source.on(operation, func(...any) (any, error) {
			raw, ok := r.next(r.source, operation, "source ")
			if !ok {
				return nil, errors.New("no recorded answer")
			}
			return out(raw)
		})
	}
	decode("probe", func(raw json.RawMessage) (any, error) { return stDecoded[sourceport.ProbeResult](raw) })
	decode("snapshot", func(raw json.RawMessage) (any, error) { return stDecoded[rt.RuntimeSnapshot](raw) })
	decode("publish", func(raw json.RawMessage) (any, error) { return stDecoded[cstore.RemotePull](raw) })
}

func stDecoded[T any](raw json.RawMessage) (*T, error) {
	var out T
	if err := json.Unmarshal(raw, &out); err != nil {
		return nil, err
	}
	return &out, nil
}

// stWorkResult is a recorded work result as the runtime contract reads it, from the execution workID.
func stWorkResult(raw json.RawMessage, workID string) (*runtimeplatform.WorkResult, error) {
	value, err := jsjson.ParseBytes(raw)
	if err != nil {
		return nil, err
	}
	object, ok := value.(*jsjson.Object)
	if !ok {
		return nil, errors.New("a recorded work result is not an object")
	}
	contract := object.Clone()
	contract.Delete("workId")
	var result rt.RuntimeWorkResult
	if err := rt.Decode("runtimeWorkResult", jsjson.MustStringify(contract), &result); err != nil {
		return nil, err
	}
	return &runtimeplatform.WorkResult{RuntimeWorkResult: result, WorkID: workID}, nil
}

// stLookKey marks the context of a step whose looks at its run a case follows.
type stLookKey struct{}

// stLookStore reports each read of a run made under a context stLookKey marks: a step's look at its run.
type stLookStore struct {
	platform.StateStore
	looks chan string
}

func (s *stLookStore) Get(ctx context.Context, kind store.Kind, id string) (json.RawMessage, error) {
	raw, err := s.StateStore.Get(ctx, kind, id)
	if kind == "runs" && ctx.Value(stLookKey{}) != nil {
		select {
		case s.looks <- id:
		default:
		}
	}
	return raw, err
}

// nextLook waits for the next look of the followed step after those already made.
func (c *stCase) nextLook(t *testing.T) {
	t.Helper()
	for drained := false; !drained; {
		select {
		case <-c.looks.looks:
		default:
			drained = true
		}
	}
	select {
	case <-c.looks.looks:
	case <-time.After(4 * runshandler.StepCheckMS * time.Millisecond):
		t.Fatal("the step did not look at its run")
	}
	// The look goes on reading what admits the work for a few milliseconds more; the next one is StepCheckMS away.
	time.Sleep(250 * time.Millisecond)
}

// stPromptEnd lets a step's next look at work marked at its grace end find a second of the grace left by the
// clock. The TypeScript step looked at the grace end itself: its execution, cancelled at once, ended through an
// in-memory store's microtasks before the grace timer of 0 ms ran, so the step ended the work cancelled. In Go a
// 0 ms grace timer and the execution's PostgreSQL writes race, so the step's look comes a second earlier by the
// clock and the execution's prompt end lands within the grace, as it did in the TypeScript test.
func stPromptEnd(c *stCase, graceEnd float64) { c.clock.Set(int64(graceEnd) - 1_000) }

// stOptions tune a case's world.
type stOptions struct {
	// port is the installation's telemetry; a recording port when nil.
	port telemetry.Port
	// systemClock runs the services on the system clock, as the TypeScript fixture's default clock.
	systemClock bool
	outlives    bool
}

// stCase is a case's world, seeded from a recorded call.
type stCase struct {
	*world
	test   *recordedTestCase
	call   *recordedCall
	st     *stRunner
	replay *stReplay
	looks  *stLookStore
}

func stSystemNow() int64 { return time.Now().UnixMilli() }

// stSetup seeds a world with the records the TypeScript test named test began its n-th call of the name with.
func stSetup(t *testing.T, test, name string, n int, options stOptions) *stCase {
	t.Helper()
	recorded := recordedTest(t, test)
	call := recorded.call(t, name, n)
	c := &stCase{test: recorded, call: call}
	w := newWorld(t, worldOptions{Now: call.Now, Telemetry: options.port == nil, Configure: func(d *platform.Dependencies) {
		c.st = &stRunner{fakeRunner: d.Runner.(*fakeRunner), outlives: options.outlives}
		d.Runner = c.st
		c.looks = &stLookStore{StateStore: d.Store, looks: make(chan string, 64)}
		d.Store = c.looks
		if options.port != nil {
			d.Telemetry = options.port
		}
		if options.systemClock {
			d.Now = stSystemNow
		}
	}})
	c.world = w
	seedState(t, w.store, recordedFixture(t), call)
	c.replay = stReplayOf(t, recorded)
	c.replay.install(t, w)
	return c
}

// pass runs a dispatcher pass on the services' clock, waiting for its telemetry as given (TelemetryWait when nil).
func (c *stCase) pass(t *testing.T, options PassOptions) {
	t.Helper()
	options.Now = c.services.Ctx.Now
	if _, err := DispatchPass(context.Background(), c.app(), c.conductors, options); err != nil {
		t.Fatalf("the pass failed: %v", err)
	}
}

// queuedChange is the change run the seeded state holds.
func (c *stCase) queuedChange(t *testing.T) string {
	t.Helper()
	for _, run := range c.list("runs") {
		if textAt(run, "kind") == "change" {
			return textAt(run, "id")
		}
	}
	t.Fatal("the seeded state holds no change run")
	return ""
}

func (c *stCase) conductorOf(t *testing.T, runID string) string {
	t.Helper()
	conductor := textAt(c.record("runs", runID), "conductor", "id")
	if conductor == "" {
		t.Fatalf("run %s has no conductor", runID)
	}
	return conductor
}

func (c *stCase) step(t *testing.T, runID, conductor string, loop int64, sliceMS int64, wait time.Duration) StepAnswer {
	t.Helper()
	event, _ := json.Marshal(map[string]any{"runId": runID, "conductor": conductor, "loop": loop})
	answer, err := ConductorStep(context.Background(), c.services, event, c.conductors, sliceMS, wait)
	if err != nil {
		t.Fatalf("the step failed: %v", err)
	}
	return answer
}

func (c *stCase) status(runID string) string { return textAt(c.record("runs", runID), "status") }

// stSpans are the recorded spans whose name starts with prefix, in order.
func stSpans(r *recordingTelemetry, prefix string) []telemetry.Span {
	r.mu.Lock()
	defer r.mu.Unlock()
	var spans []telemetry.Span
	for _, batch := range r.batches {
		for _, span := range batch.Spans {
			if strings.HasPrefix(span.Name, prefix) {
				spans = append(spans, span)
			}
		}
	}
	return spans
}

func stClear(r *recordingTelemetry) {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.batches = nil
}

// stEnds are the outcomes of the runs.finished points, in order.
func stEnds(r *recordingTelemetry) []string {
	ends := []string{}
	for _, point := range r.points("milo.runs.finished") {
		ends = append(ends, point.Attributes["milo.outcome"])
	}
	return ends
}

// stRoots are the recorded root spans of runs (`milo.run`), in order: each write that ends a run sends its run's
// root once (platform/observability ADR, 2026-12-08: one root span per run).
func stRoots(r *recordingTelemetry) []telemetry.Span {
	var roots []telemetry.Span
	for _, span := range stSpans(r, "milo.run") {
		if span.Name == "milo.run" {
			roots = append(roots, span)
		}
	}
	return roots
}

func stSpansExported(r *recordingTelemetry) float64 {
	sum := 0.0
	for _, point := range r.points("milo.spans.exported") {
		sum += point.Value
	}
	return sum
}

func stFlushes(r *recordingTelemetry) int {
	r.mu.Lock()
	defer r.mu.Unlock()
	return r.flushes
}

// stDoer is the CloudWatch exporter's HTTP client: it keeps each request's URL and answers 200, so nothing leaves
// the process.
type stDoer struct {
	mu   sync.Mutex
	urls []string
}

func (d *stDoer) Do(request *http.Request) (*http.Response, error) {
	d.mu.Lock()
	d.urls = append(d.urls, request.URL.String())
	d.mu.Unlock()
	if request.Body != nil {
		_, _ = io.Copy(io.Discard, request.Body)
	}
	return &http.Response{StatusCode: 200, Body: io.NopCloser(bytes.NewBufferString("{}")), Header: http.Header{}, Request: request}, nil
}

func (d *stDoer) sent(suffix string) bool {
	d.mu.Lock()
	defer d.mu.Unlock()
	for _, url := range d.urls {
		if strings.HasSuffix(url, suffix) {
			return true
		}
	}
	return false
}

func (d *stDoer) clear() {
	d.mu.Lock()
	defer d.mu.Unlock()
	d.urls = nil
}

// tests/control-step-telemetry.test.ts > telemetry of runs that conductor steps advance > sends the end of a run
// from the conductor step that observed it, before the step returns
func TestStepTelemetrySendsTheEndOfARunBeforeTheStepReturns(t *testing.T) {
	t.Parallel()
	doer := &stDoer{}
	// A stub client and fake credentials: nothing leaves the process.
	port := telemetry.NewCloudWatch("ap-northeast-1", aws.CredentialsProviderFunc(func(context.Context) (aws.Credentials, error) {
		return aws.Credentials{AccessKeyID: "AKIDEXAMPLE", SecretAccessKey: "fake-secret", SessionToken: "fake"}, nil
	}), telemetry.Resource{Source: telemetry.Source{Namespace: "milo", Environment: "production"}, Component: telemetry.ConductorStep}, doer, nil)
	c := stSetup(t, "sends the end of a run from the conductor step that observed it, before the step returns", "dispatchPass", 0,
		stOptions{port: port, systemClock: true})
	runID := c.queuedChange(t)
	c.pass(t, PassOptions{BudgetMS: MS(0), HandoffBy: MS(0)})
	doer.clear()
	answer := c.step(t, runID, c.conductorOf(t, runID), 0, 10_000, observabilityhandler.TelemetryWait)
	if answer.Next != ports.End {
		t.Fatalf("the step answered %s", answer.Next)
	}
	if status := c.status(runID); status != "completed" {
		t.Fatalf("the run is %s", status)
	}
	if !doer.sent("/v1/metrics") || !doer.sent("/v1/traces") {
		t.Fatal("the step sent no metrics or no traces")
	}
}

// stTimedSender times the telemetry sends of a step.
type stTimedSender struct {
	sender sender
	count  int
	took   time.Duration
}

func (s *stTimedSender) Send(wait time.Duration) {
	started := time.Now()
	s.sender.Send(wait)
	s.count++
	s.took = time.Since(started)
}

// tests/control-step-telemetry.test.ts > telemetry of runs that conductor steps advance > answers the same and
// waits a bounded time when the export fails or hangs
//
// The TypeScript test bounds the whole step by 3 s; here the step's send is bounded by it, since the step's own
// work takes seconds under the race detector.
func TestStepTelemetryAnswersTheSameWhenTheExportFailsOrHangs(t *testing.T) {
	t.Parallel()
	for i, flush := range []func(){
		func() { time.Sleep(4 * time.Second) },
		func() { panic(errors.New("throttled: arn:aws:iam::123456789012:role/milo")) },
	} {
		c := stSetup(t, "answers the same and waits a bounded time when the export fails or hangs", "dispatchPass", i,
			stOptions{systemClock: true})
		c.telemetry.mu.Lock()
		c.telemetry.flush = flush
		c.telemetry.mu.Unlock()
		runID := c.queuedChange(t)
		c.pass(t, PassOptions{BudgetMS: MS(0), HandoffBy: MS(0), TelemetryWait: Wait(100 * time.Millisecond)})
		conductor := c.conductorOf(t, runID)
		// The step's own work takes seconds under the race detector, so the wait is timed where the step sends.
		sends := &stTimedSender{sender: c.services.FactoryTelemetry}
		event, _ := json.Marshal(map[string]any{"runId": runID, "conductor": conductor, "loop": 0})
		answer, err := conductorStep(context.Background(), c.services.Runs, sends, event, c.conductors, 10_000, 200*time.Millisecond)
		if err != nil {
			t.Fatalf("export %d: the step failed: %v", i, err)
		}
		if sends.count != 1 || sends.took >= 3*time.Second {
			t.Fatalf("export %d: the step sent %d times, the last for %v", i, sends.count, sends.took)
		}
		if answer.Next != ports.End {
			t.Fatalf("export %d: the step answered %s", i, answer.Next)
		}
		if status := c.status(runID); status != "completed" {
			t.Fatalf("export %d: the run is %s", i, status)
		}
	}
}

// tests/control-step-telemetry.test.ts > telemetry of runs that conductor steps advance > counts the first round of
// a two-round change once, as failed, when the rounds fall in different steps
func TestStepTelemetryCountsAFailedFirstRoundOnceAcrossSteps(t *testing.T) {
	t.Parallel()
	c := stSetup(t, "counts the first round of a two-round change once, as failed, when the rounds fall in different steps",
		"dispatchPass", 0, stOptions{systemClock: true})
	// Round 1 fails its checks (its recorded build answer); round 2 is held, so it is still running when the first
	// step's slice ends.
	builds := 0
	c.replay.answered = func(phase string) {
		if phase == "build" {
			builds++
			if builds == 1 {
				c.runner.hold()
			}
		}
	}
	runID := c.queuedChange(t)
	c.pass(t, PassOptions{BudgetMS: MS(0), HandoffBy: MS(0)})
	claimed := c.record("runs", runID)
	conductor := textAt(claimed, "conductor", "id")
	claimedAt, _ := member(claimed, "activeSince").(float64)
	projectID := textAt(claimed, "projectId")

	// The TypeScript step's 1.5 s slice outlasted the first round; the Go step's slice does so under the race
	// detector too.
	first := c.step(t, runID, conductor, 0, 5_000, observabilityhandler.TelemetryWait)
	if first.Next != ports.Continue {
		t.Fatalf("the first step answered %s", first.Next)
	}
	if attempts, _ := member(c.record("runs", runID), "attempts").([]any); len(attempts) != 1 {
		t.Fatalf("%d attempts after the first step, want 1", len(attempts))
	}
	// The step that recorded the first round counts it, although it detached from the second.
	if rounds := c.telemetry.points("milo.runs.first_round"); len(rounds) != 1 {
		t.Fatalf("%d first rounds after the first step, want 1", len(rounds))
	}

	secondStart := float64(time.Now().UnixMilli())
	c.runner.release()
	second := c.step(t, runID, conductor, 1, 10_000, observabilityhandler.TelemetryWait)
	done := c.record("runs", runID)
	if second.Next != ports.End || textAt(done, "status") != "completed" {
		t.Fatalf("the second step answered %s with the run %s", second.Next, textAt(done, "status"))
	}
	if attempts, _ := member(done, "attempts").([]any); len(attempts) != 2 {
		t.Fatalf("%d attempts, want 2", len(attempts))
	}
	rounds := c.telemetry.points("milo.runs.first_round")
	if len(rounds) != 1 || len(rounds[0].Attributes) != 2 || rounds[0].Attributes["milo.project.id"] != projectID ||
		rounds[0].Attributes["milo.outcome"] != "failed" {
		t.Fatalf("first rounds %+v, want one failed of the project", rounds)
	}
	// The run's span covers its execution from the claim, not only the last step's slice; the run's root, which
	// its end sends, covers it as well.
	var spans []telemetry.Span
	for _, span := range stSpans(c.telemetry, "milo.run.") {
		if span.Attributes["milo.run.kind"] == "change" {
			spans = append(spans, span)
		}
	}
	if len(spans) != 1 || spans[0].Start > claimedAt || spans[0].Start >= secondStart {
		t.Fatalf("change spans %+v, want one from the claim at %v", spans, claimedAt)
	}
	var roots []telemetry.Span
	for _, root := range stRoots(c.telemetry) {
		if root.Attributes["milo.run.kind"] == "change" {
			roots = append(roots, root)
		}
	}
	if len(roots) != 1 || spans[0].ParentSpanID != roots[0].SpanID || roots[0].Start > spans[0].Start || roots[0].End < spans[0].End {
		t.Fatalf("change roots %+v, want the one root over the span %+v", roots, spans[0])
	}
	finished := 0
	for _, point := range c.telemetry.points("milo.runs.finished") {
		if point.Attributes["milo.run.kind"] == "change" {
			finished++
		}
	}
	if finished != 1 {
		t.Fatalf("%d change ends counted, want 1", finished)
	}
}

// tests/control-step-telemetry.test.ts > telemetry of runs that conductor steps advance > counts a first round once
// when it ends in the step that recorded it
func TestStepTelemetryCountsAFirstRoundOnceWhenItEndsInItsStep(t *testing.T) {
	t.Parallel()
	c := stSetup(t, "counts a first round once when it ends in the step that recorded it", "dispatchPass", 0, stOptions{systemClock: true})
	runID := c.queuedChange(t)
	c.pass(t, PassOptions{BudgetMS: MS(0), HandoffBy: MS(0)})
	projectID := textAt(c.record("runs", runID), "projectId")
	c.step(t, runID, c.conductorOf(t, runID), 0, 10_000, observabilityhandler.TelemetryWait)
	rounds := c.telemetry.points("milo.runs.first_round")
	if len(rounds) != 1 || len(rounds[0].Attributes) != 2 || rounds[0].Attributes["milo.project.id"] != projectID ||
		rounds[0].Attributes["milo.outcome"] != "passed" {
		t.Fatalf("first rounds %+v, want one passed of the project", rounds)
	}
}

// stWork is running code work of a seeded case: its run, conductor, project, actor and claim.
type stWork struct {
	runID, conductor, projectID string
	actor                       *cstore.User
	claimedAt                   float64
}

// stClaimed is the work the recorded runs.advance call stepped, as the dispatch left it: its conductor runs.
func stClaimed(t *testing.T, c *stCase) stWork {
	t.Helper()
	var args []any
	if err := json.Unmarshal(c.call.Args, &args); err != nil || len(args) < 2 {
		t.Fatalf("the recorded step's arguments: %v", err)
	}
	runID, _ := args[0].(string)
	conductor, _ := args[1].(string)
	run := c.record("runs", runID)
	if textAt(run, "conductor", "id") != conductor {
		t.Fatalf("the seeded run's conductor is not %s", conductor)
	}
	claimedAt, _ := member(run, "activeSince").(float64)
	if err := c.conductors.Start(context.Background(), runID, conductor); err != nil {
		t.Fatal(err)
	}
	return stWork{runID: runID, conductor: conductor, projectID: textAt(run, "projectId"), actor: c.user(textAt(run, "actorId")),
		claimedAt: claimedAt}
}

// cancel cancels the work through the runs of s and answers when the cancellation was asked.
func (c *stCase) cancel(t *testing.T, runs *runshandler.Runs, work stWork) float64 {
	t.Helper()
	revision, _ := c.record("runs", work.runID).Number("revision")
	answer, err := runs.Cancel(context.Background(), work.actor, work.projectID, work.runID, revision)
	if err != nil {
		t.Fatalf("the cancellation failed: %v", err)
	}
	stop, ok := member(parsedObject(t, answer), "cancelRequestedAt").(float64)
	if !ok {
		t.Fatalf("the cancellation answered %s", answer)
	}
	return stop
}

func (c *stCase) judge(t *testing.T) {
	t.Helper()
	if _, err := c.services.Runs.JudgeStops(context.Background(), c.conductors, nil); err != nil {
		t.Fatalf("the judgement failed: %v", err)
	}
}

// stUnlisted makes the running executions unreadable.
func stUnlisted(c *stCase) {
	c.conductors.mu.Lock()
	defer c.conductors.mu.Unlock()
	c.conductors.liveHook = func() (map[string]struct{}, bool, error) {
		return nil, false, errors.New("The running executions could not be listed.")
	}
}

// elsewhere are the services of another process over the same store, ports and clock: it holds no controller of
// the executions this process's steps follow.
func (c *stCase) elsewhere(t *testing.T) *services.Services {
	t.Helper()
	d := platform.Dependencies{Store: c.looks, Source: c.source, Events: c.tracker, Runner: c.st,
		Origins: []string{"https://api.github.com", "https://codecommit.ap-northeast-1.amazonaws.com"}, Concurrency: 2,
		Now: c.clock.Now, Telemetry: c.telemetry}
	ctx, err := services.NewContext(d)
	if err != nil {
		t.Fatal(err)
	}
	s, err := services.New(ctx)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		_ = s.Close(context.Background())
		forget(s)
	})
	return s
}

// stMarked fails unless the run is unknown in termination_unknown under the conductor.
func stMarked(t *testing.T, c *stCase, work stWork) {
	t.Helper()
	run := c.record("runs", work.runID)
	if textAt(run, "status") != "unknown" || textAt(run, "stage") != "termination_unknown" || textAt(run, "conductor", "id") != work.conductor {
		t.Fatalf("the run is %s in %s under %s, want unknown in termination_unknown under %s", textAt(run, "status"),
			textAt(run, "stage"), textAt(run, "conductor", "id"), work.conductor)
	}
}

// stSegmentSpan fails unless spans hold the one span of the segment from the claim to its grace end, with the
// unknown outcome.
func stSegmentSpan(t *testing.T, spans []telemetry.Span, work stWork, end float64) {
	t.Helper()
	if len(spans) != 1 {
		t.Fatalf("%d run spans %+v, want 1", len(spans), spans)
	}
	span := spans[0]
	if span.Name != "milo.run.change" || span.Start != work.claimedAt || span.End != end || span.Attributes["milo.outcome"] != "unknown" {
		t.Fatalf("the span %+v, want milo.run.change from %v to %v with the unknown outcome", span, work.claimedAt, end)
	}
}

// tests/control-step-telemetry.test.ts > telemetry of cancelled work the dispatcher marks as having an unconfirmed
// end > sends one span for its execution segment when %s, and counts its confirmed end once without a second span
// (the running executions list its ended conductor until its deadline; cannot be read once its conductor ended)
func TestStepTelemetryOfWorkMarkedUnconfirmedSendsOneSpanAndCountsItsEndOnce(t *testing.T) {
	t.Parallel()
	for _, c := range []struct{ name, test, list string }{
		{"listed", "the running executions list its ended conductor until its deadline", "listed"},
		{"unreadable", "the running executions cannot be read once its conductor ended", "unreadable"},
	} {
		t.Run(c.name, func(t *testing.T) {
			k := stSetup(t, "sends one span for its execution segment when "+c.test, "runs.advance", 0, stOptions{})
			// Running code work whose conductor's step started its round, which keeps running, cancelled five seconds
			// later; the recording port holds only what came after the cancellation.
			k.runner.hold()
			work := stClaimed(t, k)
			// The TypeScript step's 50 ms slice ended after it started the build; the Go step's slice is long enough
			// for that under the race detector too.
			outcome, err := k.services.Runs.Advance(context.Background(), work.runID, work.conductor, 5_000)
			if err != nil || outcome.Next != ports.Continue {
				t.Fatalf("the step answered %+v, %v", outcome, err)
			}
			if builds := k.st.buildsSoFar(); builds != 1 {
				t.Fatalf("the step started %d builds, want 1", builds)
			}
			k.clock.Add(5_000)
			stop := k.cancel(t, k.services.Runs, work)
			stClear(k.telemetry)
			if c.list == "unreadable" {
				stUnlisted(k)
			}
			// Judged within its grace while the list names its conductor, or cannot be read: left to that conductor.
			for _, at := range []float64{1_000, 11_000, 21_000} {
				k.clock.Set(int64(stop + at))
				k.judge(t)
				if status := k.status(work.runID); status != "running" {
					t.Fatalf("at %v the run is %s", at, status)
				}
			}
			// At its deadline the execution is gone from the list, or still unreadable: the work is marked.
			k.conductors.end(work.conductor)
			end := stop + TerminationGraceMS
			k.clock.Set(int64(end))
			k.judge(t)
			stMarked(t, k, work)
			if ends := stEnds(k.telemetry); len(ends) != 0 {
				t.Fatalf("ends counted %v", ends)
			}
			spans := stSpans(k.telemetry, "milo.run.")
			stSegmentSpan(t, spans, work, end)
			if !spans[0].Failed || spans[0].Attributes["milo.run.kind"] != "change" {
				t.Fatalf("the span %+v, want a failed change span", spans[0])
			}
			// A later read confirms its end, twice: the end counts once, and the segment keeps its one span.
			k.st.setObserve(func() runtimeplatform.Observation { return runtimeplatform.Ended })
			k.clock.Add(60_000)
			for range 2 {
				if err := k.services.Runs.ConfirmEnds(context.Background()); err != nil {
					t.Fatal(err)
				}
			}
			if status := k.status(work.runID); status != "cancelled" {
				t.Fatalf("the confirmed run is %s", status)
			}
			k.judge(t)
			if ends := stEnds(k.telemetry); len(ends) != 1 || ends[0] != "cancelled" {
				t.Fatalf("ends counted %v, want one cancelled", ends)
			}
			if spans := stSpans(k.telemetry, "milo.run."); len(spans) != 1 {
				t.Fatalf("%d run spans, want 1", len(spans))
			}
		})
	}
}

// followedWork is running code work a step still follows, inside its execution for a long slice, while the running
// executions cannot be read; cancelled through the services of another process, so the step learns of it at its
// next look. With outlives, the execution does not end when asked to, and the step marks the end unconfirmed
// itself.
type followedWork struct {
	stWork
	stop     float64
	stepping chan ports.StepOutcome
	other    *services.Services
}

func stFollowed(t *testing.T, c *stCase) followedWork {
	t.Helper()
	c.runner.hold()
	work := stClaimed(t, c)
	stepping := make(chan ports.StepOutcome, 1)
	looking := context.WithValue(context.Background(), stLookKey{}, true)
	go func() {
		outcome, err := c.services.Runs.Advance(looking, work.runID, work.conductor, 120_000)
		if err != nil {
			t.Errorf("the step failed: %v", err)
		}
		stepping <- outcome
	}()
	eventually(t, "the build's start", func() bool { return c.st.buildsSoFar() > 0 })
	if builds := c.st.buildsSoFar(); builds != 1 {
		t.Fatalf("%d builds started, want 1", builds)
	}
	// The cancellation's process holds no controller of the step's execution.
	other := c.elsewhere(t)
	// The step looks at its run every StepCheckMS of real time; the cancellation, the judgement at the grace end
	// (and a confirming read) come right after one of its looks, so they reach the store before its next one, as
	// they did in the TypeScript test.
	c.nextLook(t)
	c.clock.Add(5_000)
	stUnlisted(c)
	stop := c.cancel(t, other.Runs, work)
	stClear(c.telemetry)
	return followedWork{stWork: work, stop: stop, stepping: stepping, other: other}
}

// stEnded waits for the step's outcome, which comes at its next look at the run (every StepCheckMS).
func stEnded(t *testing.T, stepping chan ports.StepOutcome) ports.StepOutcome {
	t.Helper()
	select {
	case outcome := <-stepping:
		return outcome
	case <-time.After(4 * runshandler.StepCheckMS * time.Millisecond):
		t.Fatal("the step did not end")
		return ports.StepOutcome{}
	}
}

// tests/control-step-telemetry.test.ts > telemetry of cancelled work the dispatcher marks as having an unconfirmed
// end > sends one span for a segment the dispatcher marked while a step still followed it, when %s (the step then
// stops the execution and ends the work cancelled; the execution outlives the grace and the step marks its end
// unconfirmed itself; a read confirms the end before the step ends the work)
func TestStepTelemetryOfWorkMarkedWhileAStepFollowedItSendsOneSpan(t *testing.T) {
	t.Parallel()
	for _, c := range []struct {
		name, test          string
		outlives, confirmed bool
	}{
		{"stopped", "the step then stops the execution and ends the work cancelled", false, false},
		{"outlives", "the execution outlives the grace and the step marks its end unconfirmed itself", true, false},
		{"confirmed", "a read confirms the end before the step ends the work", false, true},
	} {
		t.Run(c.name, func(t *testing.T) {
			k := stSetup(t, "sends one span for a segment the dispatcher marked while a step still followed it, when "+c.test,
				"runs.advance", 0, stOptions{outlives: c.outlives})
			work := stFollowed(t, k)
			// The judgement at the grace end reaches the store before the step's next look at the run.
			end := work.stop + TerminationGraceMS
			k.clock.Set(int64(end))
			k.judge(t)
			stMarked(t, k, work.stWork)
			if spans := stSpans(k.telemetry, "milo.run."); len(spans) != 1 {
				t.Fatalf("%d run spans after the mark, want 1", len(spans))
			}
			if c.confirmed {
				k.st.setObserve(func() runtimeplatform.Observation { return runtimeplatform.Ended })
				if err := work.other.Runs.ConfirmEnds(context.Background()); err != nil {
					t.Fatal(err)
				}
				k.st.setObserve(nil)
				if status := k.status(work.runID); status != "cancelled" {
					t.Fatalf("the confirmed run is %s", status)
				}
			}
			if !c.outlives {
				stPromptEnd(k, end)
			}
			if outcome := stEnded(t, work.stepping); outcome.Next != ports.End {
				t.Fatalf("the step answered %s", outcome.Next)
			}
			final := k.record("runs", work.runID)
			if c.outlives {
				if textAt(final, "status") != "unknown" || textAt(final, "stage") != "termination_unknown" {
					t.Fatalf("the run ended %s in %s", textAt(final, "status"), textAt(final, "stage"))
				}
			} else if rounds, _ := final.Number("rounds"); textAt(final, "status") != "cancelled" || rounds != 1 {
				t.Fatalf("the run ended %s after %v rounds, want cancelled after 1", textAt(final, "status"), rounds)
			}
			stSegmentSpan(t, stSpans(k.telemetry, "milo.run."), work.stWork, end)
			ends := stEnds(k.telemetry)
			// The segment's span, and the run's root once for the end that was counted.
			if roots := stRoots(k.telemetry); len(roots) != len(ends) {
				t.Fatalf("%d roots for the ends %v", len(roots), ends)
			}
			if exported, want := stSpansExported(k.telemetry), 1+float64(len(ends)); exported != want {
				t.Fatalf("%v spans counted exported, want %v", exported, want)
			}
			if want := []string{"cancelled"}; c.outlives && len(ends) != 0 || !c.outlives && strings.Join(ends, ",") != strings.Join(want, ",") {
				t.Fatalf("ends counted %v", ends)
			}
			for _, operation := range k.source.operations() {
				if operation == "publish" {
					t.Fatal("the work was published")
				}
			}
		})
	}
}

// tests/control-step-telemetry.test.ts > telemetry of cancelled work the dispatcher marks as having an unconfirmed
// end > sends a span for the next segment of work the dispatcher marked, once it is resumed and claimed again
func TestStepTelemetryOfTheNextSegmentOfMarkedWorkSendsItsOwnSpan(t *testing.T) {
	t.Parallel()
	k := stSetup(t, "sends a span for the next segment of work the dispatcher marked, once it is resumed and claimed again",
		"runs.advance", 0, stOptions{})
	work := stFollowed(t, k)
	// The first segment: marked at its grace end while its step followed it, then ended by that step.
	k.clock.Set(int64(work.stop + TerminationGraceMS))
	k.judge(t)
	stPromptEnd(k, work.stop+TerminationGraceMS)
	if outcome := stEnded(t, work.stepping); outcome.Next != ports.End {
		t.Fatalf("the step answered %s", outcome.Next)
	}
	ended := k.record("runs", work.runID)
	if textAt(ended, "status") != "cancelled" || textAt(ended, "segmentSpanned") != work.conductor {
		t.Fatalf("the first segment ended %s, spanned %q", textAt(ended, "status"), textAt(ended, "segmentSpanned"))
	}
	if spans := stSpans(k.telemetry, "milo.run."); len(spans) != 1 {
		t.Fatalf("%d run spans after the first segment, want 1", len(spans))
	}
	// The next segment: resumed, claimed under a new conductor whose step follows it, then cancelled here.
	k.conductors.mu.Lock()
	k.conductors.liveHook = nil
	k.conductors.mu.Unlock()
	k.clock.Add(60_000)
	revision, _ := ended.Number("revision")
	resumedRaw, err := k.services.Runs.Resume(context.Background(), work.actor, work.projectID, work.runID, revision)
	if err != nil {
		t.Fatal(err)
	}
	if resumed := parsedObject(t, resumedRaw); textAt(resumed, "status") != "queued" || member(resumed, "conductor") != nil {
		t.Fatalf("the resumed run %s", resumedRaw)
	}
	if _, err := k.services.Runs.Dispatch(context.Background(), k.conductors, runshandler.DispatchOptions{}); err != nil {
		t.Fatal(err)
	}
	again := k.record("runs", work.runID)
	next := textAt(again, "conductor", "id")
	if next == "" || next == work.conductor {
		t.Fatalf("the run was claimed again under %q", next)
	}
	// The earlier segment's mark stays on the run; it names only the conductor it was made under.
	if textAt(again, "segmentSpanned") != work.conductor {
		t.Fatalf("the run's segment mark is %q", textAt(again, "segmentSpanned"))
	}
	againSince, _ := member(again, "activeSince").(float64)
	started := k.st.buildsSoFar()
	second := make(chan ports.StepOutcome, 1)
	go func() {
		outcome, err := k.services.Runs.Advance(context.Background(), work.runID, next, 120_000)
		if err != nil {
			t.Errorf("the second step failed: %v", err)
		}
		second <- outcome
	}()
	eventually(t, "the second build's start", func() bool { return k.st.buildsSoFar() > started })
	if builds := k.st.buildsSoFar(); builds != started+1 {
		t.Fatalf("%d builds, want %d", builds, started+1)
	}
	k.clock.Add(5_000)
	k.cancel(t, k.services.Runs, work.stWork)
	if outcome := stEnded(t, second); outcome.Next != ports.End {
		t.Fatalf("the second step answered %s", outcome.Next)
	}
	if status := k.status(work.runID); status != "cancelled" {
		t.Fatalf("the run is %s", status)
	}
	// Each segment has its one span, the second from its own claim, and each end counts once.
	spans := stSpans(k.telemetry, "milo.run.")
	if len(spans) != 2 || spans[0].Name != "milo.run.change" || spans[1].Name != "milo.run.change" {
		t.Fatalf("run spans %+v, want two change spans", spans)
	}
	if spans[0].Start != work.claimedAt || spans[1].Start != againSince || spans[1].Start <= spans[0].End {
		t.Fatalf("the spans run %v–%v and %v–%v; claims at %v and %v", spans[0].Start, spans[0].End, spans[1].Start, spans[1].End,
			work.claimedAt, againSince)
	}
	// Each end also sends the run's same root, to that end: two segments and the root twice.
	roots := stRoots(k.telemetry)
	if len(roots) != 2 || roots[0].SpanID != roots[1].SpanID || roots[1].End < spans[1].End ||
		spans[0].ParentSpanID != roots[0].SpanID || spans[1].ParentSpanID != roots[0].SpanID {
		t.Fatalf("roots %+v of the spans %+v, want the run's one root sent at each end", roots, spans)
	}
	if exported := stSpansExported(k.telemetry); exported != 4 {
		t.Fatalf("%v spans counted exported, want 4", exported)
	}
	if ends := stEnds(k.telemetry); strings.Join(ends, ",") != "cancelled,cancelled" {
		t.Fatalf("ends counted %v", ends)
	}
}

// tests/control-step-telemetry.test.ts > telemetry of the dispatcher pass > sends what the pass queued and ends
// within its short telemetry wait when the export is slow
func TestStepTelemetryOfAPassEndsWithinItsWaitWhenTheExportIsSlow(t *testing.T) {
	const test = "sends what the pass queued and ends within its short telemetry wait when the export is slow"
	fast := stSetup(t, test, "dispatchPass", 0, stOptions{systemClock: true})
	started := time.Now()
	fast.pass(t, PassOptions{BudgetMS: MS(3_000), HandoffBy: MS(0)})
	fastElapsed := time.Since(started)
	if stFlushes(fast.telemetry) == 0 {
		t.Fatal("the pass sent nothing")
	}

	slow := stSetup(t, test, "dispatchPass", 1, stOptions{systemClock: true})
	slow.telemetry.mu.Lock()
	slow.telemetry.flush = func() { time.Sleep(4 * time.Second) }
	slow.telemetry.mu.Unlock()
	started = time.Now()
	slow.pass(t, PassOptions{BudgetMS: MS(3_000), HandoffBy: MS(0), TelemetryWait: Wait(300 * time.Millisecond)})
	slowElapsed := time.Since(started)
	if stFlushes(slow.telemetry) == 0 {
		t.Fatal("the slow pass sent nothing")
	}
	// The pass waits for the export only for its telemetry wait, not for the export or its own budget.
	if slowElapsed >= fastElapsed+300*time.Millisecond+time.Second {
		t.Fatalf("the slow pass took %v, the fast one %v", slowElapsed, fastElapsed)
	}
	if observabilityhandler.TelemetryWait >= 4*time.Second {
		t.Fatalf("the telemetry wait is %v", observabilityhandler.TelemetryWait)
	}
}

// stFailingRuns are the runs of a conductor step whose Advance fails with a raw provider error.
type stFailingRuns struct{ *runshandler.Runs }

func (stFailingRuns) Advance(context.Context, string, string, int64) (ports.StepOutcome, error) {
	return ports.StepOutcome{}, errors.New(providerFailure)
}

// tests/control-step-telemetry.test.ts > errors leaving the control-step Lambda entries > keeps a domain failure's
// code and passes a step's answer through unchanged: the step whose runs' advance fails with a raw provider error
// answers internal_error and logs no ARN. (The rest of the case is TestAControlEntryKeepsADomainCodeAndPassesAnswersThrough.)
func TestStepTelemetryEntryOfAStepWhoseAdvanceFailsRawlyAnswersInternalError(t *testing.T) {
	t.Parallel()
	c := stSetup(t, "keeps a domain failure's code and passes a step's answer through unchanged", "conductorStep", 0, stOptions{systemClock: true})
	var lines []loggedFailure
	advance := ControlEntry("advance", func(ctx context.Context, event json.RawMessage) (StepAnswer, error) {
		return conductorStep(ctx, stFailingRuns{c.services.Runs}, c.services.FactoryTelemetry, event, c.conductors, StepSliceMS, TelemetryWait)
	}, logInto(&lines))
	_, err := advance(context.Background(), json.RawMessage(`{"runId":"run-1","conductor":"conductor-1"}`))
	if err == nil || err.Error() != "internal_error" {
		t.Fatalf("the step failed with %v, want internal_error", err)
	}
	logged, _ := json.Marshal(lines)
	if strings.Contains(string(logged), "arn:aws") || strings.Contains(err.Error(), "arn:aws") {
		t.Fatalf("the failure leaks the provider error: %s / %v", logged, err)
	}
	if len(lines) != 1 || lines[0].Code != "internal_error" {
		t.Fatalf("logged %v", lines)
	}
}
