package services

import (
	"compress/gzip"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"reflect"
	"slices"
	"sync"
	"sync/atomic"
	"testing"

	"github.com/haandol/milo/server/internal/api/apitest"
	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/api/platform/telemetry"
	"github.com/haandol/milo/server/internal/connectors/events"
	"github.com/haandol/milo/server/internal/connectors/providerhttp"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	"github.com/haandol/milo/server/internal/connectors/trackers"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/reviewtier"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// recordedCall is one source port call a TypeScript step made, with its answer or failure code.
type recordedCall struct {
	Operation string          `json:"operation"`
	Answer    json.RawMessage `json:"answer"`
	Failure   *string         `json:"failure"`
}

// recordedStep is one step of testdata/typescript-services.json.gz (the recorded TypeScript behavior): the instant
// it started at, the records and credentials before it, the source calls it made, its answer and the records and
// telemetry it left.
type recordedStep struct {
	Now    int64 `json:"now"`
	Before struct {
		Records map[string][]json.RawMessage `json:"records"`
		Secrets []struct {
			ProjectID  string `json:"projectId"`
			ID         string `json:"id"`
			Credential struct {
				Token         string  `json:"token"`
				Username      *string `json:"username"`
				WebhookSecret *string `json:"webhookSecret"`
			} `json:"credential"`
		} `json:"secrets"`
	} `json:"before"`
	Source    []recordedCall               `json:"source"`
	Answer    json.RawMessage              `json:"answer"`
	Failure   *string                      `json:"failure"`
	After     map[string][]json.RawMessage `json:"after"`
	Telemetry []struct {
		Points []struct {
			Name       string            `json:"name"`
			Value      float64           `json:"value"`
			Attributes map[string]string `json:"attributes"`
		} `json:"points"`
	} `json:"telemetry"`
}

type recordedFlows struct {
	IDs     map[string]string        `json:"ids"`
	Removed json.RawMessage          `json:"removed"`
	Steps   map[string]*recordedStep `json:"steps"`
}

var (
	flowsOnce sync.Once
	flows     *recordedFlows
	flowsErr  error
)

func recorded(t *testing.T) *recordedFlows {
	t.Helper()
	flowsOnce.Do(func() {
		file, err := os.Open("testdata/typescript-services.json.gz")
		if err != nil {
			flowsErr = err
			return
		}
		defer file.Close()
		reader, err := gzip.NewReader(file)
		if err != nil {
			flowsErr = err
			return
		}
		data, err := io.ReadAll(reader)
		if err != nil {
			flowsErr = err
			return
		}
		flows = &recordedFlows{}
		flowsErr = json.Unmarshal(data, flows)
	})
	if flowsErr != nil {
		t.Fatal(flowsErr)
	}
	return flows
}

// recordingTelemetry is an exporting telemetry port that keeps what it was given.
type recordingTelemetry struct {
	mu      sync.Mutex
	batches []telemetry.Batch
}

var _ telemetry.Port = (*recordingTelemetry)(nil)

func (r *recordingTelemetry) Enabled() bool  { return true }
func (r *recordingTelemetry) Region() string { return "ap-northeast-1" }
func (r *recordingTelemetry) Flush()         {}
func (r *recordingTelemetry) Query(context.Context, string) telemetry.Value {
	return telemetry.Value{Reason: "recording"}
}

func (r *recordingTelemetry) Emit(batch telemetry.Batch) {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.batches = append(r.batches, batch)
}

// points are the emitted points of the name, in order.
func (r *recordingTelemetry) points(name string) []telemetry.Point {
	r.mu.Lock()
	defer r.mu.Unlock()
	var points []telemetry.Point
	for _, batch := range r.batches {
		for _, point := range batch.Points {
			if point.Name == name {
				points = append(points, point)
			}
		}
	}
	return points
}

func (r *recordingTelemetry) agentSpans() []telemetry.AgentSpan {
	r.mu.Lock()
	defer r.mu.Unlock()
	var spans []telemetry.AgentSpan
	for _, batch := range r.batches {
		spans = append(spans, batch.AgentSpans...)
	}
	return spans
}

func (r *recordingTelemetry) spans() []telemetry.Span {
	r.mu.Lock()
	defer r.mu.Unlock()
	var spans []telemetry.Span
	for _, batch := range r.batches {
		spans = append(spans, batch.Spans...)
	}
	return spans
}

// replaySource answers each source call as the TypeScript provider answered the recorded one, in order, running
// a write's authorization first as a provider does.
type replaySource struct {
	t        *testing.T
	mu       sync.Mutex
	calls    []recordedCall
	next     int
	made     []string
	mismatch []string
}

var _ sourceport.Port = (*replaySource)(nil)

func (s *replaySource) take(operation string, answer any) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.made = append(s.made, operation)
	if s.next >= len(s.calls) {
		s.mismatch = append(s.mismatch, "an extra "+operation+" call")
		return errors.New("an unexpected source call")
	}
	call := s.calls[s.next]
	s.next++
	if call.Operation != operation {
		s.mismatch = append(s.mismatch, fmt.Sprintf("call %d: %s, TypeScript made %s", s.next, operation, call.Operation))
		return errors.New("an unexpected source call")
	}
	if call.Failure != nil {
		return domain.NewError(domain.Code(*call.Failure))
	}
	if answer != nil {
		if err := json.Unmarshal(call.Answer, answer); err != nil {
			s.t.Error(err)
			return err
		}
	}
	return nil
}

func (s *replaySource) operations() []string {
	s.mu.Lock()
	defer s.mu.Unlock()
	return slices.Clone(s.made)
}

func (s *replaySource) Probe(context.Context, sourceport.Target, sourceport.Credential) (*sourceport.ProbeResult, error) {
	var answer sourceport.ProbeResult
	return &answer, s.take("probe", &answer)
}

func (s *replaySource) Snapshot(context.Context, cstore.SourceConnection, sourceport.Credential, string) (*rt.RuntimeSnapshot, error) {
	var answer rt.RuntimeSnapshot
	return &answer, s.take("snapshot", &answer)
}

func (s *replaySource) Pull(context.Context, sourceport.Target, sourceport.Credential, string) (*cstore.RemotePull, error) {
	var answer cstore.RemotePull
	if err := s.take("pull", &answer); err != nil {
		return nil, err
	}
	return &answer, nil
}

func (s *replaySource) FindPull(context.Context, sourceport.Target, sourceport.Credential, string) (*cstore.RemotePull, error) {
	var answer *cstore.RemotePull
	return answer, s.take("findPull", &answer)
}

func (s *replaySource) BranchPulls(context.Context, cstore.SourceConnection, sourceport.Credential, string) ([]sourceport.BranchPull, error) {
	var answer []sourceport.BranchPull
	return answer, s.take("branchPulls", &answer)
}

func (s *replaySource) ReadBranch(context.Context, cstore.SourceConnection, sourceport.Credential, string) (*string, error) {
	var answer *string
	return answer, s.take("readBranch", &answer)
}

func (s *replaySource) ContainsCommit(context.Context, cstore.SourceConnection, sourceport.Credential, string, string) (*bool, error) {
	var answer *bool
	return answer, s.take("containsCommit", &answer)
}

func (s *replaySource) VerifyReviewer(context.Context, cstore.SourceConnection, sourceport.Credential, string) (*sourceport.ReviewerCheck, error) {
	var answer sourceport.ReviewerCheck
	return &answer, s.take("verifyReviewer", &answer)
}

func (s *replaySource) Publish(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, _ sourceport.PublishInput,
	authorize sourceport.Authorize) (*cstore.RemotePull, error) {
	if err := authorize(ctx); err != nil {
		return nil, err
	}
	var answer cstore.RemotePull
	if err := s.take("publish", &answer); err != nil {
		return nil, err
	}
	return &answer, nil
}

func (s *replaySource) RerunChecks(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, _ *cstore.RemotePull, _ []string,
	authorize sourceport.Authorize) ([]string, error) {
	if err := authorize(ctx); err != nil {
		return nil, err
	}
	var answer []string
	return answer, s.take("rerunChecks", &answer)
}

func (s *replaySource) CIFailures(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull, []string) ([]sourceport.CIFailure, error) {
	var answer []sourceport.CIFailure
	return answer, s.take("ciFailures", &answer)
}

func (s *replaySource) SetTierLabel(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, _ *cstore.RemotePull, _ *reviewtier.Tier,
	authorize sourceport.Authorize) error {
	if err := authorize(ctx); err != nil {
		return err
	}
	return s.take("setTierLabel", nil)
}

func (s *replaySource) UpsertTierComment(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, _ *cstore.RemotePull, _ *string, _ string,
	authorize sourceport.Authorize) (string, error) {
	if err := authorize(ctx); err != nil {
		return "", err
	}
	var answer string
	return answer, s.take("upsertTierComment", &answer)
}

func (s *replaySource) TierComment(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull) (*sourceport.TierComment, error) {
	var answer *sourceport.TierComment
	return answer, s.take("tierComment", &answer)
}

func (s *replaySource) ReviewState(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull, []string) (*sourceport.PullReviewState, error) {
	var answer sourceport.PullReviewState
	return &answer, s.take("reviewState", &answer)
}

func (s *replaySource) RequestReview(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, _ *cstore.RemotePull, _ sourceport.ReviewRequest,
	authorize sourceport.Authorize) error {
	if err := authorize(ctx); err != nil {
		return err
	}
	return s.take("requestReview", nil)
}

func (s *replaySource) WithdrawReview(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, _ *cstore.RemotePull, _ []string,
	authorize sourceport.Authorize) error {
	if err := authorize(ctx); err != nil {
		return err
	}
	return s.take("withdrawReview", nil)
}

func (s *replaySource) Merge(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, _ *cstore.RemotePull, _ []string,
	authorize sourceport.Authorize) error {
	if err := authorize(ctx); err != nil {
		return err
	}
	return s.take("merge", nil)
}

func (s *replaySource) CancelMerge(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, _ *cstore.RemotePull,
	authorize sourceport.Authorize) error {
	if err := authorize(ctx); err != nil {
		return err
	}
	return s.take("cancelMerge", nil)
}

// tracker declares what each shipped tracker declares and answers ticket reads with fetch, keeping the tickets
// each read asked for; its other provider calls are not expected.
type tracker struct {
	platform.EventPort
	shipped *events.Connector
	mu      sync.Mutex
	fetched [][]string
	fetch   func() ([]events.IncomingEvent, error)
}

func newTracker(t *testing.T) *tracker {
	t.Helper()
	shipped, err := trackers.NewConnector(providerhttp.New(nil, false))
	if err != nil {
		t.Fatal(err)
	}
	return &tracker{shipped: shipped, fetch: func() ([]events.IncomingEvent, error) { return nil, nil }}
}

func (r *tracker) Capabilities(provider string) events.Capabilities {
	return r.shipped.Capabilities(provider)
}

func (r *tracker) FetchIssues(_ context.Context, _ cstore.EventConnection, _ events.Credential, objectIDs []string,
	_ map[string]string, _ *float64) ([]events.IncomingEvent, error) {
	r.mu.Lock()
	r.fetched = append(r.fetched, slices.Clone(objectIDs))
	r.mu.Unlock()
	return r.fetch()
}

func (r *tracker) reads() [][]string {
	r.mu.Lock()
	defer r.mu.Unlock()
	return slices.Clone(r.fetched)
}

// world is the composed services over a store of the test's own holding the records a recorded step started
// from, with its clock at the step's instant, advancing a millisecond per read as the recording's did.
type world struct {
	step      *recordedStep
	store     *store.Store
	services  *Services
	source    *replaySource
	tracker   *tracker
	telemetry *recordingTelemetry
}

func newWorld(t *testing.T, step *recordedStep) *world {
	t.Helper()
	return newWorldWith(t, step, nil)
}

// newWorldWith is newWorld whose context's dependencies configure changes first (nil: none).
func newWorldWith(t *testing.T, step *recordedStep, configure func(*platform.Dependencies)) *world {
	t.Helper()
	s := apitest.NewDatabase(t).Store()
	err := s.Atomic(t.Context(), func(ctx context.Context) error {
		for kind, records := range step.Before.Records {
			for _, raw := range records {
				var entity struct {
					Revision int64 `json:"revision"`
				}
				if err := json.Unmarshal(raw, &entity); err != nil {
					return err
				}
				for expected := int64(0); expected < entity.Revision; expected++ {
					if _, err := s.Put(ctx, store.Kind(kind), raw, expected); err != nil {
						return err
					}
				}
			}
		}
		for _, secret := range step.Before.Secrets {
			credential := store.Credential{Token: secret.Credential.Token, Username: secret.Credential.Username,
				WebhookSecret: secret.Credential.WebhookSecret}
			if err := s.SaveSecret(ctx, secret.ProjectID, secret.ID, credential); err != nil {
				return err
			}
		}
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	w := &world{step: step, store: s, source: &replaySource{t: t, calls: step.Source}, tracker: newTracker(t),
		telemetry: &recordingTelemetry{}}
	var clock atomic.Int64
	clock.Store(step.Now)
	dependencies := platform.Dependencies{Store: s, Source: w.source, Events: w.tracker, Telemetry: w.telemetry,
		Origins: []string{"https://api.github.com", "https://codecommit.ap-northeast-1.amazonaws.com"}, Concurrency: 2,
		Now: func() int64 { return clock.Add(1) - 1 }}
	if configure != nil {
		configure(&dependencies)
	}
	c, err := NewContext(dependencies)
	if err != nil {
		t.Fatal(err)
	}
	if w.services, err = New(c); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if len(w.source.mismatch) > 0 {
			t.Errorf("source calls: %v", w.source.mismatch)
		}
	})
	return w
}

// record is the stored record as a JSON object; nil when there is none.
func (w *world) record(t *testing.T, kind store.Kind, id string) *jsjson.Object {
	t.Helper()
	raw, err := w.store.Get(t.Context(), kind, id)
	if err != nil {
		t.Fatal(err)
	}
	if raw == nil {
		return nil
	}
	return object(t, raw)
}

// edit changes the stored record of the kind and id.
func (w *world) edit(t *testing.T, kind store.Kind, id string, change func(record *jsjson.Object)) {
	t.Helper()
	record := w.record(t, kind, id)
	change(record)
	revision, _ := record.Number("revision")
	if err := w.store.Atomic(t.Context(), func(ctx context.Context) error {
		_, err := w.store.Put(ctx, kind, jsjson.MustStringify(record), int64(revision))
		return err
	}); err != nil {
		t.Fatal(err)
	}
}

func (w *world) list(t *testing.T, kind store.Kind) []*jsjson.Object {
	t.Helper()
	raws, err := w.store.List(t.Context(), kind, nil)
	if err != nil {
		t.Fatal(err)
	}
	objects := make([]*jsjson.Object, len(raws))
	for i, raw := range raws {
		objects[i] = object(t, raw)
	}
	return objects
}

func (w *world) run(t *testing.T, id string) *cstore.RunsClass {
	t.Helper()
	return decoded[cstore.RunsClass](t, "runs", w.record(t, "runs", id))
}

func (w *world) user(t *testing.T, id string) *cstore.User {
	t.Helper()
	return decoded[cstore.User](t, "users", w.record(t, "users", id))
}

func object(t *testing.T, raw []byte) *jsjson.Object {
	t.Helper()
	value, err := jsjson.ParseBytes(raw)
	if err != nil {
		t.Fatal(err)
	}
	return value.(*jsjson.Object)
}

func decoded[T any](t *testing.T, kind string, value *jsjson.Object) *T {
	t.Helper()
	var out T
	if err := cstore.Decode(kind, jsjson.MustStringify(value), &out); err != nil {
		t.Fatal(err)
	}
	return &out
}

// after is the record of the kind and id the recorded step left; nil when it left none.
func (s *recordedStep) after(t *testing.T, kind, id string) *jsjson.Object {
	t.Helper()
	for _, raw := range s.After[kind] {
		if record := object(t, raw); text(record, "id") == id {
			return record
		}
	}
	return nil
}

func at(value any, path ...string) any {
	for _, key := range path {
		object, ok := value.(*jsjson.Object)
		if !ok {
			return nil
		}
		value, _ = object.Get(key)
	}
	return value
}

func text(value any, path ...string) string {
	s, _ := at(value, path...).(string)
	return s
}

func asJSON(value any) string { return string(jsjson.MustStringify(value)) }

// sameMembers fails unless got and want hold the same JSON at each key.
func sameMembers(t *testing.T, what string, got, want *jsjson.Object, keys ...string) {
	t.Helper()
	if got == nil || want == nil {
		t.Fatalf("%s: got %v, want %v", what, got, want)
	}
	for _, key := range keys {
		if g, w := asJSON(at(got, key)), asJSON(at(want, key)); g != w {
			t.Errorf("%s %s:\n got %s\nwant %s", what, key, g, w)
		}
	}
}

// sameRemote fails unless the pull requests' remote states are the same JSON values, whatever their key order: a
// remote state is the provider's answer, whose key order the provider's adapter decides.
func sameRemote(t *testing.T, got, want *jsjson.Object) {
	t.Helper()
	var g, w any
	if err := json.Unmarshal(jsjson.MustStringify(at(got, "remote")), &g); err != nil {
		t.Fatal(err)
	}
	if err := json.Unmarshal(jsjson.MustStringify(at(want, "remote")), &w); err != nil {
		t.Fatal(err)
	}
	if !reflect.DeepEqual(g, w) {
		t.Errorf("remote:\n got %s\nwant %s", asJSON(at(got, "remote")), asJSON(at(want, "remote")))
	}
}

func code(err error) domain.Code {
	var public *domain.Error
	if errors.As(err, &public) {
		return public.Code
	}
	return ""
}
