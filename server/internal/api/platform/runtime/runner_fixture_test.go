package runtimeplatform

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/haandol/milo/server/internal/api/apitest"
	"github.com/haandol/milo/server/internal/api/platform/storage"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// These stand-ins prove the runner's decisions, not S3 or AgentCore acceptance or native isolation. They mirror
// the TypeScript tests' agentcore-client fixture.

func parseJSON(t testing.TB, text string) *jsjson.Object {
	t.Helper()
	value, err := jsjson.Parse(text)
	object, ok := value.(*jsjson.Object)
	if err != nil || !ok {
		t.Fatalf("fixture JSON: %v", err)
	}
	return object
}

func mustObject(text string) *jsjson.Object {
	value, err := jsjson.Parse(text)
	if err != nil {
		panic(err)
	}
	return value.(*jsjson.Object)
}

// fixtureWork is the TypeScript fixture's code work input of a run of kind with remainingMS.
func fixtureWork(kind string, remainingMS float64) *jsjson.Object {
	remaining := jsjson.FormatNumber(remainingMS)
	return mustObject(strings.NewReplacer("KIND", kind, "REMAINING", remaining, "REVISION", imageRevision).Replace(`{
	"run": {"id": "run", "projectId": "project", "revision": 1, "createdAt": 1, "updatedAt": 1, "kind": "KIND",
		"requestId": null, "logicalKey": "fixture", "actorId": "actor", "originalActorId": "actor", "resumedBy": [],
		"status": "running", "stage": "KIND", "reason": null, "sourceSha": "REVISION", "baselineId": null,
		"ontologyId": null,
		"profile": {"id": "run", "projectId": "project", "revision": 1, "createdAt": 1, "updatedAt": 1, "name": "Fixture",
			"checks": [], "requiredCi": [], "limits": {"activeMs": REMAINING, "rounds": 3}, "stages": ["KIND"],
			"harnessInstructions": "", "extensions": [], "compatible": true, "validated": true, "parentId": null},
		"decisionIds": [], "decisionRevisions": [], "basis": "fixture", "activeMs": 0, "rounds": 1, "activeSince": 1,
		"cancelRequested": false, "predecessorId": null, "changes": [], "checks": [], "attempts": [], "model": null,
		"toolVersion": null, "usage": null, "resultId": null},
	"remainingMs": REMAINING,
	"project": {"id": "project", "projectId": "project", "revision": 1, "createdAt": 1, "updatedAt": 1, "name": "Fixture",
		"status": "active", "profileId": "run", "baselineId": null, "ontologyEnabled": false, "authorityEpoch": 1},
	"snapshot": {"sha": "REVISION", "complete": true, "files": []},
	"request": {"title": "Fixture", "body": "Fixed request"},
	"decisions": [], "ontology": null, "previousFailure": null
}`))
}

func workRun(work *jsjson.Object) *jsjson.Object {
	run, _ := work.Object("run")
	return run
}

// withRequest is the work as a round of request requestID.
func withRequest(work *jsjson.Object, requestID string) *jsjson.Object {
	workRun(work).Set("requestId", requestID)
	return work
}

func pinnedStall(work *jsjson.Object, stallMS float64) *jsjson.Object {
	workRun(work).Set("execution", jsjson.Obj("stallMs", stallMS, "readTimeoutMs", 5_000, "maxTurns", 1))
	return work
}

const fixturePull = `{"remoteId": "1", "url": "https://example.test/1", "branch": "topic", "baseBranch": "main",
	"headSha": "REVISION", "baseSha": "REVISION", "state": "open", "draft": false, "title": "Fixture", "files": [],
	"complete": true, "labels": [], "checks": [], "approvalsSatisfied": null, "protectionSatisfied": null,
	"conflict": null, "mergeQueued": false}`

// fixtureReview is the TypeScript tests' pull request review task of run runID (nil for none).
func fixtureReview(runID *string) *jsjson.Object {
	review := mustObject(`{"snapshot": {"sha": "` + imageRevision + `", "complete": true, "files": []}, "rubric": null,
		"ontology": null, "request": null, "behaviors": [], "remainingMs": 60000}`)
	pull := mustObject(strings.ReplaceAll(fixturePull, "REVISION", imageRevision))
	task := jsjson.Obj("snapshot", member(review, "snapshot"), "pull", pull)
	for _, key := range []string{"rubric", "ontology", "request", "behaviors", "remainingMs"} {
		task.Set(key, member(review, key))
	}
	var run any
	if runID != nil {
		run = *runID
	}
	return task.Set("scope", jsjson.Obj("projectId", "project", "actorId", "actor", "runId", run))
}

func member(object *jsjson.Object, key string) any {
	value, _ := object.Get(key)
	return value
}

const assessmentJSON = `{"review": {"perspectives": [], "similar": [], "fixedCategories": [], "newStructure": null,
	"newIntegration": null, "newDependency": null, "weakening": {"weakens": null, "reasons": [], "evidence": []},
	"defects": [], "importance": "unknown", "importanceEvidence": [], "effects": [], "fastLane": null,
	"uncertainties": []}, "model": "fixture-model", "toolVersion": "` + rt.CodexVersion + `",
	"usage": {"inputTokens": 1, "outputTokens": 2}}`

// candidateFor is the TypeScript fixture's result of a runtime input.
func candidateFor(input *jsjson.Object) *jsjson.Object {
	kind, _ := input.String("kind")
	switch kind {
	case "assess":
		return mustObject(assessmentJSON)
	case "check":
		return jsjson.Obj("checks", []any{})
	}
	base := func() *jsjson.Object {
		return jsjson.Obj("model", "fixture-model", "toolVersion", rt.CodexVersion,
			"usage", jsjson.Obj("inputTokens", 1, "outputTokens", 2))
	}
	work, _ := input.Object("work")
	runKind := runKindOf(input)
	if runKind == "baseline" {
		return base().Set("candidate", jsjson.Obj("kind", "baseline", "summary", "Partial coverage", "coverage", []any{},
			"changes", []any{}, "conflicts", []any{}, "toolVersion", rt.ToolVersion))
	}
	if phase, _ := work.String("phase"); runKind == "change" && phase == "plan" {
		return base().Set("candidate", jsjson.Obj("kind", "change", "changes", []any{}, "checks", []any{},
			"summary", "Fixture plan", "scopeChanged", false)).
			Set("plan", jsjson.Obj("scenarios", []any{}, "notes", "", "scenarioProblems", []any{}))
	}
	return base().Set("candidate", jsjson.Obj("kind", "change", "changes", []any{}, "checks", []any{},
		"summary", "Fixture changes", "scopeChanged", false))
}

// fixtureArtifacts keeps job inputs and outputs in memory.
type fixtureArtifacts struct {
	mu       sync.Mutex
	inputs   map[string]*jsjson.Object
	order    []string
	outputs  map[string][]byte
	prepares int
	results  int
	// prepare and result replace the stand-in's own behavior when set.
	prepare func(ctx context.Context, id string, body []byte) (*storage.Prepared, error)
	result  func(ctx context.Context, key string) ([]byte, error)
}

func newFixtureArtifacts() *fixtureArtifacts {
	return &fixtureArtifacts{inputs: map[string]*jsjson.Object{}, outputs: map[string][]byte{}}
}

func (a *fixtureArtifacts) Prepare(ctx context.Context, id string, body []byte) (*storage.Prepared, error) {
	a.mu.Lock()
	a.prepares++
	override := a.prepare
	a.mu.Unlock()
	if override != nil {
		return override(ctx, id, body)
	}
	return a.prepareNormally(id, body)
}

func (a *fixtureArtifacts) prepareNormally(id string, body []byte) (*storage.Prepared, error) {
	value, err := jsjson.ParseBytes(body)
	if err != nil {
		return nil, err
	}
	a.mu.Lock()
	a.inputs[id] = value.(*jsjson.Object)
	a.order = append(a.order, id)
	a.mu.Unlock()
	expiresAt := time.Now().UnixMilli() + 9*60*60*1000
	inputKey, outputKey := objectKey(id, "input"), objectKey(id, "output")
	return &storage.Prepared{
		Input: rt.RuntimeStartInput{URL: "https://private.s3.us-east-1.amazonaws.com/" + inputKey + "?signed=secret-input-grant",
			Sha256: digestOf(body), Bytes: int64(len(body)), ExpiresAt: expiresAt},
		Output: rt.RuntimeStartOutput{URL: "https://private.s3.us-east-1.amazonaws.com/",
			Fields:    rt.Record[string]{{Key: "key", Value: outputKey}, {Key: "Policy", Value: "secret-output-policy"}},
			ExpiresAt: expiresAt, MaxBytes: 1_000_000},
		InputKey: inputKey, OutputKey: outputKey,
	}, nil
}

func (a *fixtureArtifacts) Result(ctx context.Context, key string) ([]byte, error) {
	a.mu.Lock()
	a.results++
	override := a.result
	a.mu.Unlock()
	if override != nil {
		return override(ctx, key)
	}
	return a.output(key), nil
}

func (a *fixtureArtifacts) output(key string) []byte {
	a.mu.Lock()
	defer a.mu.Unlock()
	return a.outputs[key]
}

func (a *fixtureArtifacts) setOutput(key string, body []byte) {
	a.mu.Lock()
	defer a.mu.Unlock()
	if body == nil {
		delete(a.outputs, key)
		return
	}
	a.outputs[key] = body
}

func (a *fixtureArtifacts) prepared() int {
	a.mu.Lock()
	defer a.mu.Unlock()
	return a.prepares
}

func (a *fixtureArtifacts) received() []*jsjson.Object {
	a.mu.Lock()
	defer a.mu.Unlock()
	inputs := make([]*jsjson.Object, len(a.order))
	for i, id := range a.order {
		inputs[i] = a.inputs[id]
	}
	return inputs
}

// invocation is one control the runner sent.
type invocation struct {
	ctx       context.Context
	sessionID string
	control   rt.RuntimeControl
}

func (c invocation) workID() string {
	if c.control.WorkID == nil {
		return ""
	}
	return *c.control.WorkID
}

type started struct {
	sessionID string
	control   rt.RuntimeControl
}

// fixtureProtocol is a runtime that starts each execution as running and, with autoComplete, completes it at
// once.
type fixtureProtocol struct {
	artifacts *fixtureArtifacts

	mu           sync.Mutex
	calls        []invocation
	starts       map[string]started
	startOrder   []string
	states       map[string]rt.RuntimeObservation
	stalls       []string
	stops        []string
	stopUses     []string
	autoComplete bool
	handler      func(call invocation) (Reply, error)
	// onStop is told each stop, under the protocol's lock.
	onStop      func(sessionID, use string)
	stopFailure error
}

func newFixtureProtocol(artifacts *fixtureArtifacts) *fixtureProtocol {
	return &fixtureProtocol{artifacts: artifacts, starts: map[string]started{}, states: map[string]rt.RuntimeObservation{},
		autoComplete: true}
}

func (p *fixtureProtocol) Target() Target {
	return Target{ARN: "local:fixture-runtime", Qualifier: "local", Revision: imageRevision}
}

func (p *fixtureProtocol) Invoke(ctx context.Context, sessionID string, control rt.RuntimeControl) (Reply, error) {
	call := invocation{ctx: ctx, sessionID: sessionID, control: control}
	p.mu.Lock()
	p.calls = append(p.calls, call)
	handler := p.handler
	p.mu.Unlock()
	if handler != nil {
		return handler(call)
	}
	return p.normal(call)
}

func (p *fixtureProtocol) Stop(_ context.Context, sessionID, use string) error {
	p.mu.Lock()
	defer p.mu.Unlock()
	p.stops = append(p.stops, sessionID)
	p.stopUses = append(p.stopUses, use)
	if p.onStop != nil {
		p.onStop(sessionID, use)
	}
	return p.stopFailure
}

func (p *fixtureProtocol) setHandler(handler func(call invocation) (Reply, error)) {
	p.mu.Lock()
	defer p.mu.Unlock()
	p.handler = handler
}

func fixtureProbe() *rt.RuntimeProbe {
	codex, tool := rt.CodexVersion, rt.ToolVersion
	adr, ontology := tool, tool
	return &rt.RuntimeProbe{Version: 1, Revision: imageRevision, Model: "fixture-model", Readiness: rt.RuntimeProbeReadiness{
		Runtime: true, Codex: &codex, AdrWriter: &adr, OntologyWriter: &ontology, ModelConfigured: true}}
}

func (p *fixtureProtocol) normal(call invocation) (Reply, error) {
	control := call.control
	id := call.workID()
	switch control.Operation {
	case rt.Probe:
		return Reply{Probe: fixtureProbe()}, nil
	case rt.PurpleStart:
		p.mu.Lock()
		p.starts[id] = started{sessionID: call.sessionID, control: control}
		p.startOrder = append(p.startOrder, id)
		started := int64(10)
		p.states[id] = rt.RuntimeObservation{Version: 1, SessionID: call.sessionID, WorkID: id, InputDigest: control.Input.Sha256,
			Revision: imageRevision, State: rt.RuntimeObservationStateRunning, StartedAt: &started, ActiveMS: 1}
		auto := p.autoComplete
		p.mu.Unlock()
		if auto {
			if _, err := p.complete(id, nil, true); err != nil {
				return Reply{}, err
			}
		}
	case rt.Cancel:
		if _, err := p.complete(id, jsjson.Obj("error", "cancelled"), true); err != nil {
			return Reply{}, err
		}
	case rt.Stall:
		p.mu.Lock()
		p.stalls = append(p.stalls, id)
		p.mu.Unlock()
	case rt.Discard:
		return Reply{}, domain.NewError(domain.NotFound)
	}
	state, ok := p.state(id)
	if !ok {
		return Reply{}, domain.NewError(domain.NotFound)
	}
	return Reply{Observation: &state}, nil
}

func (p *fixtureProtocol) state(id string) (rt.RuntimeObservation, bool) {
	p.mu.Lock()
	defer p.mu.Unlock()
	state, ok := p.states[id]
	return state, ok
}

func (p *fixtureProtocol) setState(id string, change func(state *rt.RuntimeObservation)) {
	p.mu.Lock()
	defer p.mu.Unlock()
	state := p.states[id]
	change(&state)
	p.states[id] = state
}

// complete uploads the execution's output, the stand-in's result with changes spread over it, and reports its
// termination, with a confirmed upload when confirm is set.
func (p *fixtureProtocol) complete(id string, changes *jsjson.Object, confirm bool) ([]byte, error) {
	p.mu.Lock()
	start, ok := p.starts[id]
	p.mu.Unlock()
	if !ok {
		return nil, domain.NewError(domain.NotFound)
	}
	p.artifacts.mu.Lock()
	input := p.artifacts.inputs[id]
	p.artifacts.mu.Unlock()
	output := jsjson.Obj("version", 1, "workId", id, "inputDigest", start.control.Input.Sha256, "revision", imageRevision,
		"activeMs", 25, "terminated", true, "result", candidateFor(input), "error", nil)
	for _, key := range changes.Keys() {
		output.Set(key, member(changes, key))
	}
	body := jsjson.MustStringify(output)
	p.artifacts.setOutput(objectKey(id, "output"), body)
	reported, _ := output.String("error")
	activeMS, _ := output.Number("activeMs")
	p.setState(id, func(state *rt.RuntimeObservation) {
		completed := int64(35)
		state.ActiveMS, state.Terminated, state.QuietMS, state.CompletedAt = int64(activeMS), true, nil, &completed
		state.Error = nil
		if reported != "" {
			code := rt.RuntimeError(reported)
			state.Error = &code
		}
		state.State, state.Upload = rt.RuntimeObservationStateRunning, nil
		if confirm {
			switch {
			case reported == "cancelled":
				state.State = rt.RuntimeObservationStateCancelled
			case reported != "":
				state.State = rt.RuntimeObservationStateFailed
			default:
				state.State = rt.Succeeded
			}
			state.Upload = &rt.RuntimeObservationUpload{Confirmed: true, Sha256: digestOf(body), Bytes: int64(len(body))}
		}
	})
	return body, nil
}

func (p *fixtureProtocol) operations() []string {
	p.mu.Lock()
	defer p.mu.Unlock()
	operations := make([]string, len(p.calls))
	for i, call := range p.calls {
		operations[i] = string(call.control.Operation)
	}
	return operations
}

func (p *fixtureProtocol) count(operation rt.RuntimeControlOperation) int {
	n := 0
	for _, seen := range p.operations() {
		if seen == string(operation) {
			n++
		}
	}
	return n
}

func (p *fixtureProtocol) startCount() int {
	p.mu.Lock()
	defer p.mu.Unlock()
	return len(p.starts)
}

func (p *fixtureProtocol) startIDs() []string {
	p.mu.Lock()
	defer p.mu.Unlock()
	return append([]string(nil), p.startOrder...)
}

func (p *fixtureProtocol) startOf(id string) started {
	p.mu.Lock()
	defer p.mu.Unlock()
	return p.starts[id]
}

func (p *fixtureProtocol) stopped() []string {
	p.mu.Lock()
	defer p.mu.Unlock()
	return append([]string(nil), p.stops...)
}

func (p *fixtureProtocol) resetCalls() {
	p.mu.Lock()
	defer p.mu.Unlock()
	p.calls = nil
}

func (p *fixtureProtocol) setAutoComplete(on bool) {
	p.mu.Lock()
	defer p.mu.Unlock()
	p.autoComplete = on
}

// authority is the scope check, by default allowing everything.
type authority struct {
	mu    sync.Mutex
	calls int
	check func(ctx context.Context, scope Scope) error
}

func (a *authority) authorize(ctx context.Context, scope Scope) error {
	a.mu.Lock()
	a.calls++
	check := a.check
	a.mu.Unlock()
	if check != nil {
		return check(ctx, scope)
	}
	return nil
}

func (a *authority) set(check func(ctx context.Context, scope Scope) error) {
	a.mu.Lock()
	defer a.mu.Unlock()
	a.check = check
}

func (a *authority) count() int {
	a.mu.Lock()
	defer a.mu.Unlock()
	return a.calls
}

// clock is a manual clock in milliseconds.
type clock struct{ now atomic.Int64 }

func (c *clock) read() int64            { return c.now.Load() }
func (c *clock) advance(ms int64) int64 { return c.now.Add(ms) }

// testPoll is the pause between reads in these tests, so a follow loop takes milliseconds instead of seconds.
const testPoll = 2 * time.Millisecond

type runnerFixture struct {
	t         *testing.T
	db        *apitest.Database
	store     *store.Store
	artifacts *fixtureArtifacts
	protocol  *fixtureProtocol
	authority *authority
	runner    *AgentCoreRunner
}

// newRunnerFixture is the runner on a canonical store of the test's own with two sessions, which keep the
// shared-permit mechanics observable; the product default is the installation's.
func newRunnerFixture(t *testing.T) *runnerFixture {
	t.Helper()
	db := apitest.NewDatabase(t)
	f := &runnerFixture{t: t, db: db, store: db.Store(), artifacts: newFixtureArtifacts(), authority: &authority{}}
	f.protocol = newFixtureProtocol(f.artifacts)
	f.runner = f.newRunner(nil)
	return f
}

// newRunner is another runner on the fixture's store, runtime and job objects, with now as its clock (the
// system clock when nil): another process's runner shares them, not memory.
func (f *runnerFixture) newRunner(now func() int64) *AgentCoreRunner {
	runner := NewAgentCoreRunner(f.store, f.artifacts, f.protocol, f.authority.authorize, RunnerOptions{Now: now, Capacity: 2})
	runner.poll = testPoll
	f.t.Cleanup(func() { _ = runner.Close() })
	return runner
}

func (f *runnerFixture) records() []cstore.RuntimeExecution {
	f.t.Helper()
	records, err := f.runner.records(context.Background(), nil)
	if err != nil {
		f.t.Fatal(err)
	}
	return records
}

// rawRecords are the stored execution records as JSON objects in their stored key order.
func (f *runnerFixture) rawRecords() []*jsjson.Object {
	f.t.Helper()
	raws, err := f.store.List(context.Background(), executions, nil)
	if err != nil {
		f.t.Fatal(err)
	}
	objects := make([]*jsjson.Object, len(raws))
	for i, raw := range raws {
		value, err := jsjson.ParseBytes(raw)
		if err != nil {
			f.t.Fatal(err)
		}
		objects[i] = value.(*jsjson.Object)
	}
	return objects
}

func (f *runnerFixture) record() cstore.RuntimeExecution {
	f.t.Helper()
	records := f.records()
	if len(records) == 0 {
		f.t.Fatal("no execution record")
	}
	return records[0]
}

// put stores an execution record as an earlier process left it.
func (f *runnerFixture) put(record *jsjson.Object) {
	f.t.Helper()
	err := f.store.Atomic(context.Background(), func(ctx context.Context) error {
		_, err := f.store.Put(ctx, executions, jsjson.MustStringify(record), 0)
		return err
	})
	if err != nil {
		f.t.Fatal(err)
	}
}

// savedExecution is the TypeScript fixture's execution record id, with changes spread over it.
func savedExecution(id string, changes ...any) *jsjson.Object {
	record := jsjson.Obj("id", id, "projectId", "project", "actorId", "actor", "runId", "run", "revision", 0,
		"createdAt", 1, "updatedAt", 1, "kind", "perform", "runtimeArn", "local:fixture-runtime", "qualifier", "local",
		"imageRevision", imageRevision, "sessionId", "milo-work-"+id, "inputKey", objectKey(id, "input"),
		"inputDigest", strings.Repeat("d", 64), "outputKey", objectKey(id, "output"), "stallMs", 300_000, "process", nil,
		"state", "unknown", "terminated", false, "activeMs", nil, "startedAt", nil, "completedAt", nil)
	for i := 0; i < len(changes); i += 2 {
		record.Set(changes[i].(string), changes[i+1])
	}
	return record
}

// outputOf is a terminated output of the record's execution with the stand-in's change result.
func outputOf(record *jsjson.Object, changes ...any) []byte {
	id, _ := record.String("id")
	digest, _ := record.String("inputDigest")
	revision, _ := record.String("imageRevision")
	output := jsjson.Obj("version", 1, "workId", id, "inputDigest", digest, "revision", revision, "activeMs", 80,
		"terminated", true, "result", candidateFor(jsjson.Obj("kind", "perform", "work", fixtureWork("change", 60_000))), "error", nil)
	for i := 0; i < len(changes); i += 2 {
		output.Set(changes[i].(string), changes[i+1])
	}
	return jsjson.MustStringify(output)
}

func (f *runnerFixture) setOutputOf(record *jsjson.Object, changes ...any) {
	key, _ := record.String("outputKey")
	f.artifacts.setOutput(key, outputOf(record, changes...))
}

// observing is a running observation of the record's execution.
func observing(record *jsjson.Object) rt.RuntimeObservation {
	id, _ := record.String("id")
	session, _ := record.String("sessionId")
	digest, _ := record.String("inputDigest")
	started := int64(5)
	return rt.RuntimeObservation{Version: 1, SessionID: session, WorkID: id, InputDigest: digest, Revision: imageRevision,
		State: rt.RuntimeObservationStateRunning, StartedAt: &started, ActiveMS: 1}
}

// lifecycle is a step's lifecycle that allows allowance once started, recording the executions it started.
type lifecycle struct {
	mu       sync.Mutex
	waited   int
	started  []string
	modelled []ModelCallRound
	value    *Lifecycle
}

func newLifecycle(allowance float64, detach context.Context) *lifecycle {
	l := &lifecycle{}
	l.value = &Lifecycle{
		Waiting: func(context.Context) error {
			l.mu.Lock()
			defer l.mu.Unlock()
			l.waited++
			return nil
		},
		Started: func(_ context.Context, id string) (float64, error) {
			l.mu.Lock()
			defer l.mu.Unlock()
			l.started = append(l.started, id)
			return allowance, nil
		},
		Detach: detach,
		ModelCalls: func(round ModelCallRound) {
			l.mu.Lock()
			defer l.mu.Unlock()
			l.modelled = append(l.modelled, round)
		},
	}
	return l
}

func (l *lifecycle) attach(id string) *Lifecycle {
	value := *l.value
	value.Attach = id
	return &value
}

func (l *lifecycle) waits() int {
	l.mu.Lock()
	defer l.mu.Unlock()
	return l.waited
}

func (l *lifecycle) reported() []ModelCallRound {
	l.mu.Lock()
	defer l.mu.Unlock()
	return append([]ModelCallRound(nil), l.modelled...)
}

func (l *lifecycle) startedIDs() []string {
	l.mu.Lock()
	defer l.mu.Unlock()
	return append([]string(nil), l.started...)
}

// outcome is a call's answer or failure, once it ends.
type outcome[T any] struct {
	value T
	err   error
}

func async[T any](call func() (T, error)) <-chan outcome[T] {
	done := make(chan outcome[T], 1)
	go func() {
		value, err := call()
		done <- outcome[T]{value, err}
	}()
	return done
}

func wait[T any](t *testing.T, done <-chan outcome[T]) outcome[T] {
	t.Helper()
	select {
	case result := <-done:
		return result
	case <-time.After(20 * time.Second):
		t.Fatal("the call did not end")
	}
	panic("unreachable")
}

// eventually waits until condition holds.
func eventually(t *testing.T, condition func() bool) {
	t.Helper()
	deadline := time.Now().Add(10 * time.Second)
	for !condition() {
		if time.Now().After(deadline) {
			t.Fatal("the condition never held")
		}
		time.Sleep(time.Millisecond)
	}
}

func wantCode(t *testing.T, err error, code domain.Code) {
	t.Helper()
	if codeOf(err) != code {
		t.Fatalf("failure = %v (%s), want %s", err, codeOf(err), code)
	}
}

func wantClientFailure(t *testing.T, err error, primary domain.Code) {
	t.Helper()
	var failure *ClientFailure
	if !errors.As(err, &failure) || failure.PrimaryCode != primary || codeOf(err) != domain.OutcomeUnknown {
		t.Fatalf("failure = %#v, want an unknown outcome with primary %q", err, primary)
	}
}

func background() context.Context { return context.Background() }

func timeout(t *testing.T, d time.Duration) context.Context {
	ctx, cancel := context.WithTimeout(context.Background(), d)
	t.Cleanup(cancel)
	return ctx
}

// show renders a value for a failure message.
func show(value any) string {
	if object, ok := value.(*jsjson.Object); ok {
		return string(jsjson.MustStringify(object))
	}
	text, _ := json.Marshal(value)
	return fmt.Sprintf("%s", text)
}
