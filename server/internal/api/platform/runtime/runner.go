package runtimeplatform

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"errors"
	"math"
	"slices"
	"sync"
	"time"

	"github.com/haandol/milo/server/internal/api/platform/storage"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// MaxActiveMS is the longest allowance one execution may run for: the service's capacity, not an
// administrator's budget. A larger allowance is refused before any work.
const MaxActiveMS = domain.FactoryMaxActiveMinutes * 60 * 1000

// defaultCapacity is the installation's default concurrency, the platform settings' DefaultConcurrency, which
// this package cannot import.
const defaultCapacity = 10

// executions is the record kind of the runner's execution records.
const executions store.Kind = "runtimeExecutions"

// ExecutionStore is the part of the canonical store the runner keeps its execution records in.
type ExecutionStore interface {
	Get(ctx context.Context, kind store.Kind, id string) (json.RawMessage, error)
	Require(ctx context.Context, kind store.Kind, id string) (json.RawMessage, error)
	List(ctx context.Context, kind store.Kind, projectID *string) ([]json.RawMessage, error)
	Put(ctx context.Context, kind store.Kind, value json.RawMessage, expected int64) (json.RawMessage, error)
	Atomic(ctx context.Context, operation func(ctx context.Context) error) error
}

// JobArtifacts are the job objects the runner prepares an execution's input in and reads its output from
// (storage.Artifacts).
type JobArtifacts interface {
	Prepare(ctx context.Context, workID string, input []byte) (*storage.Prepared, error)
	Result(ctx context.Context, key string) ([]byte, error)
}

var _ JobArtifacts = (*storage.Artifacts)(nil)

// Authorize checks that the scope still allows its work: the actor, project, run and request. A public failure
// other than provider_unavailable is a refusal; any other failure means authority could not be read now.
type Authorize func(ctx context.Context, scope Scope) error

// RunnerOptions are the runner's clock, capacity and identities.
type RunnerOptions struct {
	// Now is the clock in milliseconds since the epoch; the system clock when nil.
	Now func() int64
	// Capacity is how many runtime sessions may run at once: the installation's concurrency, so every admitted
	// run can execute. 0 is the default concurrency.
	Capacity int
	// NewID answers a new execution or probe identity (a version 4 UUID); the platform's kernel-entropy UUID is
	// meant here. Nil uses the standard generator.
	NewID func() (string, error)
}

// InfrastructureFailure is a failure of the runtime's own readiness, grants or start, or an execution that was
// never sent or lost its session without a result: the work starts again from the same point. It is the core
// error of that name, which no Go domain package holds yet.
type InfrastructureFailure struct {
	Code domain.Code
}

func (f *InfrastructureFailure) Error() string { return f.Code.Message() }

// Unwrap returns the public failure of the code, so errors.As finds a *domain.Error.
func (f *InfrastructureFailure) Unwrap() error { return domain.NewError(f.Code) }

func infrastructure(code domain.Code) error { return &InfrastructureFailure{Code: code} }

// IsInfrastructureFailure reports whether err is an infrastructure failure of one of its categories.
func IsInfrastructureFailure(err error) bool {
	var failure *InfrastructureFailure
	return errors.As(err, &failure) && slices.Contains(Infrastructure, failure.Code)
}

// WorkResult is a code work round's result with the execution that produced it.
type WorkResult struct {
	rt.RuntimeWorkResult
	// WorkID is the execution that produced the result.
	WorkID string
}

// answered is what one call's execution answered: exactly one of its fields is set.
type answered struct {
	work   *WorkResult
	review *rt.RuntimeReviewResult
	check  *rt.RuntimeCheckResult
}

// recovery is one recovery under way, which every Recover call meanwhile shares.
type recovery struct {
	done   chan struct{}
	result Recovery
	err    error
}

// AgentCoreRunner is the Runner over the AgentCore Code Runtime: it starts each execution once with fixed
// grants, follows it by its exact identity, records it in the canonical store and never guesses an outcome it
// cannot establish. One permit pool covers every kind of work; an execution whose end is unresolved keeps its
// place until its end is confirmed.
type AgentCoreRunner struct {
	store     ExecutionStore
	artifacts JobArtifacts
	transport Transport
	authorize Authorize
	now       func() int64
	capacity  int
	newID     func() (string, error)
	// poll is the pause between reads and termination the cleanup deadline; tests shorten them.
	poll        time.Duration
	termination time.Duration

	shutdown context.Context
	cancel   context.CancelFunc
	jobs     sync.WaitGroup

	mu         sync.Mutex
	active     int
	stopping   bool
	liveIDs    map[string]bool
	unresolved map[string]bool
	confirmed  map[string]bool
	recovery   *recovery
	// recorded is the readiness this runner last recorded, so an unchanged report is not written again.
	recorded *CheckedReadiness
}

var (
	_ Runner             = (*AgentCoreRunner)(nil)
	_ Sweeper            = (*AgentCoreRunner)(nil)
	_ Observer           = (*AgentCoreRunner)(nil)
	_ WorkspaceDiscarder = (*AgentCoreRunner)(nil)
	_ ReadinessRecords   = (*AgentCoreRunner)(nil)
)

// NewAgentCoreRunner returns the runner of the store's execution records, the job artifacts and the transport's
// runtime, checking each execution's scope with authorize.
func NewAgentCoreRunner(executionStore ExecutionStore, artifacts JobArtifacts, transport Transport, authorize Authorize,
	options RunnerOptions) *AgentCoreRunner {
	shutdown, cancel := context.WithCancel(context.Background())
	r := &AgentCoreRunner{
		store: executionStore, artifacts: artifacts, transport: transport, authorize: authorize,
		now: options.Now, capacity: options.Capacity, newID: options.NewID,
		poll: PollMS * time.Millisecond, termination: TerminationMS * time.Millisecond,
		shutdown: shutdown, cancel: cancel,
		liveIDs: map[string]bool{}, unresolved: map[string]bool{}, confirmed: map[string]bool{},
	}
	if r.now == nil {
		r.now = func() int64 { return time.Now().UnixMilli() }
	}
	if r.capacity == 0 {
		r.capacity = defaultCapacity
	}
	if r.newID == nil {
		r.newID = randomUUID
	}
	return r
}

func randomUUID() (string, error) {
	bytes := make([]byte, 16)
	if _, err := rand.Read(bytes); err != nil {
		return "", err
	}
	bytes[6] = bytes[6]&0x0f | 0x40
	bytes[8] = bytes[8]&0x3f | 0x80
	text := hex.EncodeToString(bytes)
	return text[0:8] + "-" + text[8:12] + "-" + text[12:16] + "-" + text[16:20] + "-" + text[20:], nil
}

func fail(code domain.Code) error { return domain.NewError(code) }

func check(condition bool, code domain.Code) error {
	if condition {
		return nil
	}
	return fail(code)
}

// codeOf is the category of a public failure, empty for any other error.
func codeOf(err error) domain.Code {
	var public *domain.Error
	if errors.As(err, &public) {
		return public.Code
	}
	return ""
}

// lasting is ctx without its cancellation: the canonical writes that record what happened go through even once
// the call that caused them ended.
func lasting(ctx context.Context) context.Context { return context.WithoutCancel(ctx) }

// bounded is a context of ctx's values that ends after d, independent of ctx's own end.
func bounded(ctx context.Context, d time.Duration) (context.Context, context.CancelFunc) {
	return context.WithTimeout(lasting(ctx), d)
}

func detached(detach context.Context) bool { return detach != nil && detach.Err() != nil }

// track runs one call as a tracked job that Close waits for, under ctx and the runner's shutdown. A call that
// follows an execution already sent (sent) runs even when its caller already stopped, so that execution is
// cancelled rather than left running unwatched.
func track[T any](r *AgentCoreRunner, ctx context.Context, sent bool, operation func(ctx context.Context) (T, error)) (T, error) {
	var zero T
	r.mu.Lock()
	if r.stopping {
		r.mu.Unlock()
		return zero, fail(domain.NotReady)
	}
	r.jobs.Add(1)
	r.mu.Unlock()
	defer r.jobs.Done()
	combined, cancel := context.WithCancel(ctx)
	defer cancel()
	stop := context.AfterFunc(r.shutdown, cancel)
	defer stop()
	if !sent {
		if err := live(combined); err != nil {
			return zero, err
		}
	}
	return operation(combined)
}

func live(ctx context.Context) error {
	if ctx.Err() != nil {
		return fail(domain.Cancelled)
	}
	return nil
}

// budget is an allowance the runtime can run: finite and positive (budget_exhausted otherwise) and at most
// MaxActiveMS (not_ready otherwise).
func budget(value float64) (float64, error) {
	if math.IsNaN(value) || math.IsInf(value, 0) || value <= 0 {
		return 0, fail(domain.BudgetExhausted)
	}
	if value > MaxActiveMS {
		return 0, fail(domain.NotReady)
	}
	return value, nil
}

// records reads every execution record.
func (r *AgentCoreRunner) records(ctx context.Context, projectID *string) ([]cstore.RuntimeExecution, error) {
	raws, err := r.store.List(ctx, executions, projectID)
	if err != nil {
		return nil, err
	}
	records := make([]cstore.RuntimeExecution, len(raws))
	for i, raw := range raws {
		if err := cstore.Decode(string(executions), raw, &records[i]); err != nil {
			return nil, err
		}
	}
	return records, nil
}

// permit is a place for one runtime session, waited for while the installation has none free. With wait false
// it answers nil instead of waiting.
func (r *AgentCoreRunner) permit(ctx, detach context.Context, wait bool) (func(), error) {
	for {
		if err := live(ctx); err != nil {
			return nil, err
		}
		if detached(detach) {
			return nil, ErrWorkDetached
		}
		records, err := Abortable(ctx, func(ctx context.Context) ([]cstore.RuntimeExecution, error) { return r.records(ctx, nil) })
		if err != nil {
			return nil, err
		}
		if err := live(ctx); err != nil {
			return nil, err
		}
		if release := r.take(records); release != nil {
			return release, nil
		}
		if !wait {
			return nil, nil
		}
		if err := r.pause(ctx, detach, func(error) error { return fail(domain.Cancelled) }); err != nil {
			return nil, err
		}
	}
}

// take takes a place when one is free: an unresolved execution whose record another process closed since, by
// its confirmed or settled end, no longer holds one.
func (r *AgentCoreRunner) take(records []cstore.RuntimeExecution) func() {
	r.mu.Lock()
	defer r.mu.Unlock()
	closed := map[string]bool{}
	for _, record := range records {
		if record.Terminated {
			closed[record.ID] = true
		}
	}
	pending := map[string]bool{}
	for id := range r.unresolved {
		if !closed[id] {
			pending[id] = true
		}
	}
	for _, record := range records {
		if !record.Terminated && record.State != cstore.Prepared && !r.liveIDs[record.ID] && !r.confirmed[record.ID] {
			pending[record.ID] = true
		}
	}
	if r.active+len(pending) >= r.capacity {
		return nil
	}
	r.active++
	var once sync.Once
	return func() {
		once.Do(func() {
			r.mu.Lock()
			r.active--
			r.mu.Unlock()
		})
	}
}

// hold is a permit for an execution that already holds its session: following it takes no further place.
func (r *AgentCoreRunner) hold(id string) func() {
	r.mu.Lock()
	r.liveIDs[id] = true
	r.active++
	r.mu.Unlock()
	return func() {
		r.mu.Lock()
		r.active--
		delete(r.liveIDs, id)
		r.mu.Unlock()
	}
}

func (r *AgentCoreRunner) setLive(id string, on bool) {
	r.mu.Lock()
	defer r.mu.Unlock()
	if on {
		r.liveIDs[id] = true
	} else {
		delete(r.liveIDs, id)
	}
}

func (r *AgentCoreRunner) isLive(id string) bool {
	r.mu.Lock()
	defer r.mu.Unlock()
	return r.liveIDs[id]
}

// ended records that an execution's end is confirmed.
func (r *AgentCoreRunner) ended(id string) {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.confirmed[id] = true
	delete(r.unresolved, id)
}

func (r *AgentCoreRunner) confirm(id string) {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.confirmed[id] = true
}

func (r *AgentCoreRunner) unresolve(id string) {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.unresolved[id] = true
}

func (r *AgentCoreRunner) isStopping() bool {
	r.mu.Lock()
	defer r.mu.Unlock()
	return r.stopping
}

// pause waits one poll, as Pause does.
func (r *AgentCoreRunner) pause(ctx, detach context.Context, stopped func(error) error) error {
	return pauseFor(r.poll, ctx, detach, stopped)
}

// ready is the runtime's probe once it answers for the target's revision, without an error and with every
// pinned tool ready; with input, the work's pinned model and tool version must be the runtime's too.
func (r *AgentCoreRunner) ready(reply Reply, input *rt.RuntimeInput) (*rt.RuntimeProbe, error) {
	result := reply.Probe
	if result == nil {
		return nil, fail(domain.ProviderUnavailable)
	}
	if result.Revision != r.transport.Target().Revision {
		return nil, fail(domain.NotReady)
	}
	if result.Error != nil {
		return nil, fail(domain.Code(*result.Error))
	}
	readiness := result.Readiness
	if jsjson.Trim(result.Model) == "" || !readiness.Runtime || !readiness.ModelConfigured ||
		!equals(readiness.Codex, rt.CodexVersion) || !equals(readiness.AdrWriter, rt.ToolVersion) ||
		!equals(readiness.OntologyWriter, rt.ToolVersion) {
		return nil, fail(domain.ToolUnavailable)
	}
	if input != nil {
		if err := pinned(result, *input); err != nil {
			return nil, err
		}
	}
	return result, nil
}

func equals(value *string, want string) bool { return value != nil && *value == want }

// pinned refuses work pinned to a model or tool version the runtime no longer has (not_ready).
func pinned(result *rt.RuntimeProbe, input rt.RuntimeInput) error {
	if input.Kind != rt.Perform || input.Work == nil {
		return nil
	}
	run := input.Work.Run
	if run.Model != nil && *run.Model != result.Model {
		return fail(domain.NotReady)
	}
	if run.ToolVersion != nil && (result.Readiness.Codex == nil || *run.ToolVersion != *result.Readiness.Codex) {
		return fail(domain.NotReady)
	}
	return nil
}

func (r *AgentCoreRunner) probeControl() rt.RuntimeControl {
	return rt.RuntimeControl{Version: 1, Operation: rt.Probe, ExpectedRevision: r.transport.Target().Revision}
}

// invoke sends one control, ending when ctx does even if the transport does not.
func (r *AgentCoreRunner) invoke(ctx context.Context, sessionID string, control rt.RuntimeControl) (Reply, error) {
	return Abortable(ctx, func(ctx context.Context) (Reply, error) { return r.transport.Invoke(ctx, sessionID, control) })
}

// stopSession asks for the stop of the session that id, an execution or another single use of it, used, within
// ctx; a failed stop changes nothing.
func (r *AgentCoreRunner) stopSession(ctx context.Context, sessionID, id string) {
	_, _ = Abortable(ctx, func(ctx context.Context) (struct{}, error) {
		return struct{}{}, r.transport.Stop(ctx, sessionID, stopUse(sessionID, id))
	})
}

// Readiness is what the runtime's probe reports about its tools, which it records as each execution's probe
// is; nothing is ready when it cannot be reached or is not ready. A health probe executes no repository work and
// takes no place, so a full work queue never blocks it.
func (r *AgentCoreRunner) Readiness(ctx context.Context) (ToolReadiness, error) {
	if r.isStopping() {
		return Unavailable(), nil
	}
	probeCtx, cancel := context.WithTimeout(ctx, ProbeTimeoutMS*time.Millisecond)
	defer cancel()
	readiness, err := track(r, probeCtx, false, func(ctx context.Context) (ToolReadiness, error) {
		id, err := r.newID()
		if err != nil {
			return ToolReadiness{}, err
		}
		sessionID := "milo-probe-" + id
		defer func() {
			cleanup, cancel := bounded(ctx, r.termination)
			defer cancel()
			r.stopSession(cleanup, sessionID, id)
		}()
		reply, err := r.invoke(ctx, sessionID, r.probeControl())
		if err != nil {
			return ToolReadiness{}, err
		}
		r.observeProbe(ctx, reply)
		result, err := r.ready(reply, nil)
		if err != nil {
			return ToolReadiness{}, err
		}
		return result.Readiness, nil
	})
	if err != nil {
		return Unavailable(), nil
	}
	return readiness, nil
}

// Perform runs one code work round (a work input JSON value, as the runtime contract defines it) and answers its
// result with the execution that produced it. With lifecycle.Attach it follows that execution, which an
// earlier step started, instead of starting new work.
func (r *AgentCoreRunner) Perform(ctx context.Context, input any, lifecycle *Lifecycle) (*WorkResult, error) {
	work, _ := input.(*jsjson.Object)
	runInput := jsjson.Obj("kind", string(rt.Perform), "work", input)
	run, _ := work.Object("run")
	projectID, _ := run.String("projectId")
	actorID, _ := run.String("actorId")
	runID, _ := run.String("id")
	result, err := r.run(ctx, runInput, Scope{ProjectID: projectID, ActorID: actorID, RunID: &runID}, lifecycle)
	if err != nil {
		return nil, err
	}
	if result.work == nil {
		return nil, fail(domain.ProviderUnavailable)
	}
	return result.work, nil
}

// task is a review or check task's runtime input of kind and its scope, which the task names last.
func task(kind rt.Kind, input *jsjson.Object) (*jsjson.Object, Scope) {
	runInput := jsjson.Obj("kind", string(kind))
	var scope Scope
	for _, key := range input.Keys() {
		value, _ := input.Get(key)
		if key != "scope" {
			runInput.Set(key, value)
			continue
		}
		object, _ := value.(*jsjson.Object)
		scope.ProjectID, _ = object.String("projectId")
		scope.ActorID, _ = object.String("actorId")
		if id, ok := object.String("runId"); ok {
			scope.RunID = &id
		}
	}
	return runInput, scope
}

// Assess runs the isolated review of one pull request; it shares the permit pool with code work, and its scope
// is checked before each transmission.
func (r *AgentCoreRunner) Assess(ctx context.Context, input *jsjson.Object, lifecycle *Lifecycle) (*rt.RuntimeReviewResult, error) {
	runInput, scope := task(rt.Assess, input)
	result, err := r.run(ctx, runInput, scope, lifecycle)
	if err != nil {
		return nil, err
	}
	if result.review == nil {
		return nil, fail(domain.ProviderUnavailable)
	}
	return result.review, nil
}

// Check runs the registered checks for a fixed head; the result is the runtime's own execution, never a
// candidate's claim.
func (r *AgentCoreRunner) Check(ctx context.Context, input *jsjson.Object, lifecycle *Lifecycle) (*rt.RuntimeCheckResult, error) {
	runInput, scope := task(rt.KindCheck, input)
	result, err := r.run(ctx, runInput, scope, lifecycle)
	if err != nil {
		return nil, err
	}
	if result.check == nil {
		return nil, fail(domain.ProviderUnavailable)
	}
	return result.check, nil
}

// sameTarget reports whether the record's execution ran on the transport's runtime and image.
func (r *AgentCoreRunner) sameTarget(record *cstore.RuntimeExecution) bool {
	target := r.transport.Target()
	return record.RuntimeArn == target.ARN && record.Qualifier == target.Qualifier && record.ImageRevision == target.Revision
}

// Close stops admitting work, aborts queued admission and live calls, and waits until their bounded cleanup and
// any recovery under way have finished.
func (r *AgentCoreRunner) Close() error {
	r.mu.Lock()
	r.stopping = true
	running := r.recovery
	r.mu.Unlock()
	r.cancel()
	r.jobs.Wait()
	if running != nil {
		<-running.done
	}
	return nil
}
