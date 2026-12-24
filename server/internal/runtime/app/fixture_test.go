package app

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"reflect"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/runtime/gateway"
	"github.com/haandol/milo/server/internal/runtime/gateway/objects"
	"github.com/haandol/milo/server/internal/runtime/task"
)

const (
	revision  = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
	sessionID = "milo-runtime-fixture-session-00000001"
	// maxActiveMS is the service capacity of one execution's active time.
	maxActiveMS = domain.FactoryMaxActiveMinutes * 60 * 1000
)

func digest(data []byte) string {
	sum := sha256.Sum256(data)
	return hex.EncodeToString(sum[:])
}

func text(value string) *string { return &value }

func ready() contract.RuntimeProbeReadiness {
	return contract.RuntimeProbeReadiness{
		Runtime:        true,
		Codex:          text(contract.CodexVersion),
		AdrWriter:      text(contract.ToolVersion),
		OntologyWriter: text(contract.ToolVersion),
	}
}

const workResultJSON = `{"candidate":{"kind":"change","changes":[],"checks":[],"summary":"Verified candidate.",` +
	`"scopeChanged":false},"model":"fixture-model","toolVersion":"` + contract.CodexVersion + `",` +
	`"usage":{"inputTokens":1,"outputTokens":2}}`

// workResult is a confirmed round's result; with interrupted set, the work was cut short.
func workResult(t *testing.T, extra map[string]any) *contract.RuntimeResult {
	t.Helper()
	value := decode(t, []byte(workResultJSON)).(map[string]any)
	for key, item := range extra {
		value[key] = item
	}
	var result contract.RuntimeResult
	if err := json.Unmarshal(encode(t, value), &result); err != nil {
		t.Fatal(err)
	}
	return &result
}

func encode(t *testing.T, value any) []byte {
	t.Helper()
	raw, err := json.Marshal(value)
	if err != nil {
		t.Fatal(err)
	}
	return raw
}

func decode(t *testing.T, raw []byte) any {
	t.Helper()
	var value any
	if err := json.Unmarshal(raw, &value); err != nil {
		t.Fatalf("not JSON: %v: %s", err, raw)
	}
	return value
}

// matches reports whether actual holds every field of want with the same value, as toMatchObject does: an
// object may have more fields, an array must match item by item.
func matches(actual, want any) bool {
	switch w := want.(type) {
	case map[string]any:
		a, ok := actual.(map[string]any)
		if !ok {
			return false
		}
		for key, value := range w {
			item, present := a[key]
			if !present || !matches(item, value) {
				return false
			}
		}
		return true
	case []any:
		a, ok := actual.([]any)
		if !ok || len(a) != len(w) {
			return false
		}
		for i := range w {
			if !matches(a[i], w[i]) {
				return false
			}
		}
		return true
	default:
		return reflect.DeepEqual(actual, want)
	}
}

// expectMatch fails unless the JSON form of actual holds want's fields.
func expectMatch(t *testing.T, actual any, want map[string]any) {
	t.Helper()
	got := decode(t, encode(t, actual))
	if !matches(got, decode(t, encode(t, want))) {
		t.Fatalf("got %s, want it to match %s", encode(t, got), encode(t, want))
	}
}

// workInput is a change round's work: one file whose answer the change turns from before to after.
func workInput(kind string, remainingMS int64) map[string]any {
	now := time.Now().UnixMilli()
	entity := func(id string) map[string]any {
		return map[string]any{"id": id, "projectId": "fixture-project", "revision": 1, "createdAt": now, "updatedAt": now}
	}
	with := func(base map[string]any, fields map[string]any) map[string]any {
		for key, value := range fields {
			base[key] = value
		}
		return base
	}
	profile := with(entity("fixture-work"), map[string]any{
		"name": "Fixture",
		"checks": []any{map[string]any{
			"name":    "actual answer",
			"command": []string{"node", "-e", `if(require("node:fs").readFileSync("answer.txt","utf8")!=="after")process.exit(1)`},
		}},
		"requiredCi":          []any{},
		"limits":              map[string]any{"activeMs": remainingMS, "rounds": 3},
		"stages":              []string{kind},
		"harnessInstructions": "",
		"extensions":          []any{},
		"compatible":          true,
		"validated":           true,
		"parentId":            nil,
	})
	return map[string]any{
		"run": with(entity("fixture-work"), map[string]any{
			"kind": kind, "requestId": nil, "logicalKey": "fixture", "actorId": "user", "originalActorId": "user",
			"resumedBy": []any{}, "status": "running", "stage": kind, "reason": nil, "sourceSha": revision,
			"baselineId": nil, "ontologyId": nil, "profile": profile, "decisionIds": []any{},
			"decisionRevisions": []any{}, "basis": "fixture", "activeMs": 0, "rounds": 1, "activeSince": now,
			"cancelRequested": false, "predecessorId": nil, "changes": []any{}, "checks": []any{}, "attempts": []any{},
			"model": nil, "toolVersion": nil, "usage": nil, "resultId": nil,
		}),
		"remainingMs": remainingMS,
		"project": with(entity("fixture-project"), map[string]any{
			"name": "Fixture", "status": "active", "profileId": "fixture-work", "baselineId": nil,
			"ontologyEnabled": false, "authorityEpoch": 1,
		}),
		"snapshot": map[string]any{
			"sha":      revision,
			"complete": true,
			"files": []any{map[string]any{
				"path": "answer.txt", "content": "before", "digest": digest([]byte("before")),
				"encoding": "utf8", "kind": "text", "reason": nil, "mode": "100644",
			}},
		},
		"request":         map[string]any{"title": "Update answer", "body": "Change before to after."},
		"decisions":       []any{},
		"ontology":        nil,
		"previousFailure": nil,
	}
}

func perform(kind string, remainingMS int64) map[string]any {
	return map[string]any{"kind": "perform", "work": workInput(kind, remainingMS)}
}

// fixtureTask is a round that reports ready, starts and then waits until it is released or cancelled.
type fixtureTask struct {
	mu       sync.Mutex
	inputs   []contract.RuntimeInput
	discards []*contract.DiscardHook
	probes   atomic.Int32
	release  chan struct{}
	released sync.Once

	// probe answers a probe; nil answers ready.
	probe func() (contract.RuntimeProbeReadiness, error)
	// outcome is the round's outcome once released.
	outcome task.Outcome
	// beforeReady runs before the round reports ready.
	beforeReady func()
	// reported is the readiness the round reports; nil reports ready.
	reported *contract.RuntimeProbeReadiness
	// phase is the step the round reports once it started.
	phase contract.RuntimeObservationPhase
	// modelRequest is a model request the round's CLI makes through the gateway once it started.
	modelRequest func(baseURL string)
	// catchReady ends the round with the failure its readiness hook answered, as the process task does;
	// otherwise a failed readiness hook leaves the round unconfirmed, as a thrown task adapter does.
	catchReady bool
}

func newFixtureTask(t *testing.T) *fixtureTask {
	f := &fixtureTask{release: make(chan struct{})}
	f.outcome = task.Outcome{Result: workResult(t, nil), Terminated: true, ActiveMS: 10}
	t.Cleanup(f.Release)
	return f
}

// Release lets the round finish.
func (f *fixtureTask) Release() { f.released.Do(func() { close(f.release) }) }

func (f *fixtureTask) Inputs() []contract.RuntimeInput {
	f.mu.Lock()
	defer f.mu.Unlock()
	return append([]contract.RuntimeInput(nil), f.inputs...)
}

func (f *fixtureTask) Discards() []*contract.DiscardHook {
	f.mu.Lock()
	defer f.mu.Unlock()
	return append([]*contract.DiscardHook(nil), f.discards...)
}

func (f *fixtureTask) Probe(context.Context) (contract.RuntimeProbeReadiness, error) {
	f.probes.Add(1)
	if f.probe != nil {
		return f.probe()
	}
	return ready(), nil
}

func (f *fixtureTask) Discard(_ context.Context, hook *contract.DiscardHook) (task.DiscardResult, error) {
	f.mu.Lock()
	f.discards = append(f.discards, hook)
	f.mu.Unlock()
	result := task.DiscardResult{Discarded: true}
	if hook != nil {
		result.Hook = &contract.HookResult{Hook: contract.BeforeRemove, Status: contract.HookResultStatusPassed, DurationMS: 3, Output: "stopped"}
	}
	return result, nil
}

func (f *fixtureTask) Run(ctx context.Context, input contract.RuntimeInput, hooks task.Hooks) task.Outcome {
	f.mu.Lock()
	f.inputs = append(f.inputs, input)
	f.mu.Unlock()
	if f.beforeReady != nil {
		f.beforeReady()
	}
	readiness := ready()
	if f.reported != nil {
		readiness = *f.reported
	}
	baseURL, err := hooks.Ready(ctx, readiness)
	if err != nil {
		if !f.catchReady {
			return task.Outcome{}
		}
		code := contract.RuntimeErrorOutcomeUnknown
		var failure *task.Error
		if errors.As(err, &failure) {
			code = failure.Code
		}
		return task.Outcome{Error: &code, Terminated: true}
	}
	if ctx.Err() != nil {
		cancelled := contract.RuntimeErrorCancelled
		return task.Outcome{Error: &cancelled, Terminated: true}
	}
	hooks.Started(time.Now().UnixMilli())
	if f.modelRequest != nil {
		f.modelRequest(baseURL)
	}
	if f.phase != "" && hooks.Phase != nil {
		hooks.Phase(f.phase)
	}
	select {
	case <-ctx.Done():
	case <-f.release:
	}
	outcome := f.outcome
	if ctx.Err() != nil {
		cancelled := contract.RuntimeErrorCancelled
		outcome.Error = &cancelled
	}
	return outcome
}

// upstream is one request the model provider received.
type upstream struct {
	path          string
	authorization string
	body          any
}

// store is the job's local object store and the model provider in one loopback server.
type store struct {
	mu             sync.Mutex
	object         []byte
	inputRequests  int
	outputRequests int
	outputs        [][]byte
	upstreams      []upstream
}

func (s *store) setObject(data []byte) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.object = data
}

func (s *store) counts() (input, output int) {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.inputRequests, s.outputRequests
}

func (s *store) received() [][]byte {
	s.mu.Lock()
	defer s.mu.Unlock()
	return append([][]byte(nil), s.outputs...)
}

func (s *store) upstreamRequests() []upstream {
	s.mu.Lock()
	defer s.mu.Unlock()
	return append([]upstream(nil), s.upstreams...)
}

type fixtureOptions struct {
	task              task.Task
	payload           any
	ambiguousUpload   bool
	uploadGate        chan struct{}
	stateFile         string
	developmentBucket string
	now               func() time.Time
	termination       time.Duration
}

// harness is one runtime behind its AgentCore HTTP surface, with its object store and model provider.
type harness struct {
	t         *testing.T
	store     *store
	task      task.Task
	start     contract.RuntimeStart
	runtime   *Runtime
	origin    string
	url       string
	grants    objects.Options
	keyLoads  *atomic.Int32
	loadModel func(context.Context) (string, error)
}

func (h *harness) fixture() *fixtureTask { return h.task.(*fixtureTask) }

func fixture(t *testing.T, options fixtureOptions) *harness {
	t.Helper()
	s := &store{}
	payload := options.payload
	if payload == nil {
		payload = perform("change", 5_000)
	}
	s.object = encode(t, payload)
	prefix := ""
	if options.developmentBucket != "" {
		prefix = "/" + options.developmentBucket
	}
	root := prefix
	if root == "" {
		root = "/"
	}
	provider := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch {
		case r.Method == http.MethodGet && strings.HasPrefix(r.RequestURI, prefix+"/jobs/"):
			s.mu.Lock()
			s.inputRequests++
			object := s.object
			s.mu.Unlock()
			w.Header().Set("Content-Type", "application/json")
			w.Header().Set("Content-Length", strconv.Itoa(len(object)))
			_, _ = w.Write(object)
		case r.Method == http.MethodPost && r.RequestURI == root:
			s.mu.Lock()
			s.outputRequests++
			s.mu.Unlock()
			file, _, err := r.FormFile("file")
			if err != nil {
				t.Errorf("expected private result upload: %v", err)
				w.WriteHeader(http.StatusInternalServerError)
				return
			}
			data, _ := io.ReadAll(file)
			s.mu.Lock()
			s.outputs = append(s.outputs, data)
			s.mu.Unlock()
			if options.uploadGate != nil {
				<-options.uploadGate
			}
			if options.ambiguousUpload {
				if conn, _, err := http.NewResponseController(w).Hijack(); err == nil {
					conn.Close()
				}
				return
			}
			w.WriteHeader(http.StatusNoContent)
		case r.URL.Path == "/v1/models/fixture-model":
			s.mu.Lock()
			s.upstreams = append(s.upstreams, upstream{path: r.URL.Path, authorization: r.Header.Get("Authorization")})
			s.mu.Unlock()
			w.Header().Set("Content-Type", "application/json")
			_, _ = w.Write([]byte(`{"id":"fixture-model"}`))
		case r.URL.Path == "/v1/responses":
			body, _ := io.ReadAll(r.Body)
			var value any
			_ = json.Unmarshal(body, &value)
			s.mu.Lock()
			s.upstreams = append(s.upstreams, upstream{path: r.URL.Path, authorization: r.Header.Get("Authorization"), body: value})
			s.mu.Unlock()
			w.Header().Set("Content-Type", "application/json")
			_, _ = w.Write([]byte(`{"id":"fixture-response","usage":{"input_tokens":120,"output_tokens":30}}`))
		default:
			w.WriteHeader(http.StatusNotFound)
		}
	}))
	t.Cleanup(provider.Close)
	origin := provider.URL
	expiresAt := time.Now().UnixMilli() + maxActiveMS + 120_000
	conditions := []any{
		map[string]any{"key": "jobs/work-001/output.json"},
		[]any{"content-length-range", 0, 1_000_000},
	}
	if options.developmentBucket != "" {
		conditions = append(conditions, map[string]any{"bucket": options.developmentBucket})
	}
	start := contract.RuntimeStart{
		Version:          1,
		Operation:        contract.FluffyStart,
		ExpectedRevision: revision,
		WorkID:           "work-001",
		Input: contract.RuntimeStartInput{
			URL:       origin + prefix + "/jobs/work-001/input.json",
			Sha256:    digest(s.object),
			Bytes:     int64(len(s.object)),
			ExpiresAt: expiresAt,
		},
		Output: contract.RuntimeStartOutput{
			URL:       origin + root,
			ExpiresAt: expiresAt,
			MaxBytes:  1_000_000,
			Fields: contract.Record[string]{
				{Key: "key", Value: "jobs/work-001/output.json"},
				{Key: "Policy", Value: policy(t, expiresAt, conditions...)},
			},
		},
	}
	keyLoads := &atomic.Int32{}
	loadModel := func(context.Context) (string, error) {
		keyLoads.Add(1)
		return "fixture-private-key", nil
	}
	grants := objects.Options{AllowLocalTestURLs: true}
	if options.developmentBucket != "" {
		grants.DevelopmentObjectStore = &objects.DevelopmentObjectStore{Origin: origin, Bucket: options.developmentBucket}
	}
	work := options.task
	if work == nil {
		work = newFixtureTask(t)
	}
	runtime, err := New(Options{
		Revision: revision,
		Model:    "fixture-model",
		Task:     work,
		Grants:   grants,
		ModelBackend: gateway.NewResponsesKeyBackend(gateway.ResponsesKeyOptions{
			Model: "fixture-model", LoadKey: loadModel, Endpoint: origin + "/v1/", AllowLocalTestURLs: true,
		}),
		StateFile:   options.stateFile,
		now:         options.now,
		termination: options.termination,
	})
	if err != nil {
		t.Fatal(err)
	}
	handler, err := NewHandler(runtime, HandlerOptions{})
	if err != nil {
		t.Fatal(err)
	}
	app := httptest.NewServer(handler)
	t.Cleanup(app.Close)
	t.Cleanup(runtime.Close)
	return &harness{
		t: t, store: s, task: work, start: start, runtime: runtime, origin: origin, url: app.URL,
		grants: grants, keyLoads: keyLoads, loadModel: loadModel,
	}
}

func policy(t *testing.T, expiresAt int64, conditions ...any) string {
	t.Helper()
	return base64.StdEncoding.EncodeToString(encode(t, map[string]any{
		"expiration": time.UnixMilli(expiresAt).UTC().Format("2006-01-02T15:04:05.000Z"),
		"conditions": conditions,
	}))
}

// answer is one HTTP answer: its status and JSON body.
type answer struct {
	status int
	body   map[string]any
}

// post sends a control body to the runtime's invocations as the AgentCore data plane does.
func post(t *testing.T, url string, body any, headers map[string]string) answer {
	t.Helper()
	raw, ok := body.([]byte)
	if !ok {
		raw = encode(t, body)
	}
	request, err := http.NewRequest(http.MethodPost, url+"/invocations", bytes.NewReader(raw))
	if err != nil {
		t.Fatal(err)
	}
	for key, value := range headers {
		request.Header.Set(key, value)
	}
	response, err := http.DefaultClient.Do(request)
	if err != nil {
		t.Fatal(err)
	}
	defer response.Body.Close()
	data, _ := io.ReadAll(response.Body)
	result := answer{status: response.StatusCode}
	if len(data) > 0 {
		result.body, _ = decode(t, data).(map[string]any)
	}
	return result
}

func (h *harness) callAs(body any, session string) answer {
	h.t.Helper()
	return post(h.t, h.url, body, map[string]string{"Content-Type": "application/json", SessionHeader: session})
}

func (h *harness) call(body any) answer {
	h.t.Helper()
	return h.callAs(body, sessionID)
}

// control is a status or cancel of the fixture's job.
func (h *harness) control(operation string) map[string]any {
	return map[string]any{
		"version": 1, "operation": operation, "workId": h.start.WorkID, "inputDigest": h.start.Input.Sha256,
		"expectedRevision": revision,
	}
}

// startBody is the fixture's start, with changes applied to a copy of its JSON form.
func (h *harness) startBody(change func(start map[string]any)) map[string]any {
	value := decode(h.t, encode(h.t, h.start)).(map[string]any)
	if change != nil {
		change(value)
	}
	return value
}

func (h *harness) status() map[string]any {
	h.t.Helper()
	return h.call(h.control("status")).body
}

func (h *harness) ping() string {
	h.t.Helper()
	response, err := http.Get(h.url + "/ping")
	if err != nil {
		h.t.Fatal(err)
	}
	defer response.Body.Close()
	data, _ := io.ReadAll(response.Body)
	return decode(h.t, data).(map[string]any)["status"].(string)
}

// waitFor retries check until it passes, for at most five seconds.
func waitFor(t *testing.T, check func() bool) {
	t.Helper()
	deadline := time.Now().Add(5 * time.Second)
	for !check() {
		if time.Now().After(deadline) {
			t.Fatal("condition not met in time")
		}
		time.Sleep(5 * time.Millisecond)
	}
}

// settled waits until the job's output upload confirmed or its state became unknown.
func (h *harness) settled() map[string]any {
	h.t.Helper()
	var value map[string]any
	waitFor(h.t, func() bool {
		value = h.status()
		return value["upload"] != nil || value["state"] == "unknown"
	})
	return value
}

// output is the first output object the store received.
func (h *harness) output() map[string]any {
	h.t.Helper()
	outputs := h.store.received()
	if len(outputs) == 0 {
		h.t.Fatal("no output was uploaded")
	}
	if err := contract.Validate("runtimeOutput", outputs[0]); err != nil {
		h.t.Fatalf("uploaded output is not a runtime output: %v", err)
	}
	return decode(h.t, outputs[0]).(map[string]any)
}
