package objects_test

import (
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"maps"
	"net/http"
	"net/http/httptest"
	"os"
	"slices"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/runtime/gateway/objects"
)

const revision = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"

func digest(data []byte) string {
	sum := sha256.Sum256(data)
	return hex.EncodeToString(sum[:])
}

func code(err error) domain.Code {
	var public *domain.Error
	if errors.As(err, &public) {
		return public.Code
	}
	return ""
}

func encode(t *testing.T, value any) []byte {
	t.Helper()
	raw, err := json.Marshal(value)
	if err != nil {
		t.Fatal(err)
	}
	return raw
}

// payload is a valid runtime input: the registered checks of one fixed head.
func payload(t *testing.T) []byte {
	t.Helper()
	content := "before"
	return encode(t, map[string]any{
		"kind": "check",
		"snapshot": map[string]any{
			"sha":      revision,
			"complete": true,
			"files": []any{map[string]any{
				"path": "answer.txt", "content": content, "digest": digest([]byte(content)),
				"encoding": "utf8", "kind": "text", "reason": nil, "mode": "100644",
			}},
		},
		"checks":      []any{map[string]any{"name": "actual answer", "command": []string{"true"}}},
		"remainingMs": 5_000,
	})
}

func policy(t *testing.T, expiresAt int64, conditions ...any) string {
	t.Helper()
	return base64.StdEncoding.EncodeToString(encode(t, map[string]any{
		"expiration": time.UnixMilli(expiresAt).UTC().Format("2006-01-02T15:04:05.000Z"),
		"conditions": conditions,
	}))
}

// store is a local object store with the signed input and output grants of one job.
type store struct {
	mu             sync.Mutex
	object         []byte
	inputRequests  int
	outputRequests int
	outputs        [][]byte
	ambiguous      bool
	origin         string
	start          runtime.RuntimeStart
	grants         objects.Options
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

type fixtureOptions struct {
	ambiguousUpload   bool
	developmentBucket string
}

func fixture(t *testing.T, options fixtureOptions) *store {
	t.Helper()
	s := &store{object: payload(t), ambiguous: options.ambiguousUpload}
	prefix := ""
	if options.developmentBucket != "" {
		prefix = "/" + options.developmentBucket
	}
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch {
		case r.Method == http.MethodGet && strings.HasPrefix(r.RequestURI, prefix+"/jobs/"):
			s.mu.Lock()
			s.inputRequests++
			object := s.object
			s.mu.Unlock()
			w.Header().Set("Content-Type", "application/json")
			w.Header().Set("Content-Length", strconv.Itoa(len(object)))
			_, _ = w.Write(object)
		case r.Method == http.MethodPost && r.RequestURI == root(prefix):
			file, _, err := r.FormFile("file")
			if err != nil {
				t.Errorf("expected private result upload: %v", err)
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			data, _ := io.ReadAll(file)
			s.mu.Lock()
			s.outputRequests++
			s.outputs = append(s.outputs, data)
			ambiguous := s.ambiguous
			s.mu.Unlock()
			if ambiguous {
				conn, _, err := http.NewResponseController(w).Hijack()
				if err == nil {
					conn.Close()
				}
				return
			}
			w.WriteHeader(http.StatusNoContent)
		default:
			w.WriteHeader(http.StatusNotFound)
		}
	}))
	t.Cleanup(server.Close)
	s.origin = server.URL
	expiresAt := time.Now().UnixMilli() + 3_600_000
	conditions := []any{
		map[string]any{"key": "jobs/work-001/output.json"},
		[]any{"content-length-range", 0, 1_000_000},
	}
	if options.developmentBucket != "" {
		conditions = append(conditions, map[string]any{"bucket": options.developmentBucket})
	}
	s.start = runtime.RuntimeStart{
		Version:          1,
		Operation:        "start",
		ExpectedRevision: revision,
		WorkID:           "work-001",
		Input: runtime.RuntimeStartInput{
			URL:       s.origin + prefix + "/jobs/work-001/input.json",
			Sha256:    digest(s.object),
			Bytes:     int64(len(s.object)),
			ExpiresAt: expiresAt,
		},
		Output: runtime.RuntimeStartOutput{
			URL:       s.origin + root(prefix),
			ExpiresAt: expiresAt,
			MaxBytes:  1_000_000,
			Fields: runtime.Record[string]{
				{Key: "key", Value: "jobs/work-001/output.json"},
				{Key: "Policy", Value: policy(t, expiresAt, conditions...)},
			},
		},
	}
	s.grants = objects.Options{AllowLocalTestURLs: true}
	if options.developmentBucket != "" {
		s.grants.DevelopmentObjectStore = &objects.DevelopmentObjectStore{Origin: s.origin, Bucket: options.developmentBucket}
	}
	return s
}

// root is the path the output grant posts to: the bucket's path, or the origin's root.
func root(prefix string) string {
	if prefix == "" {
		return "/"
	}
	return prefix
}

// clone copies a start so a case can change its grants.
func clone(start runtime.RuntimeStart) runtime.RuntimeStart {
	start.Output.Fields = slices.Clone(start.Output.Fields)
	return start
}

func output() runtime.RuntimeOutput {
	failure := runtime.RuntimeError("cancelled")
	return runtime.RuntimeOutput{
		Version:     1,
		WorkID:      "work-001",
		InputDigest: digest([]byte("input")),
		Revision:    revision,
		ActiveMS:    10,
		Terminated:  true,
		Error:       &failure,
	}
}

func TestChecksTheDigestAndExactByteCountBeforeJSONCanBecomeWork(t *testing.T) {
	s := fixture(t, fixtureOptions{})
	changed := encode(t, map[string]any{"kind": "check", "note": "another input"})
	s.setObject(changed)
	if _, err := objects.DownloadInput(t.Context(), s.start, s.grants); code(err) != domain.InvalidInput {
		t.Fatalf("another object: %v", err)
	}
	// The same length with other bytes fails the digest.
	same := []byte(strings.Repeat(" ", int(s.start.Input.Bytes)))
	s.setObject(same)
	if _, err := objects.DownloadInput(t.Context(), s.start, s.grants); code(err) != domain.InvalidInput {
		t.Fatalf("other bytes of the same length: %v", err)
	}
	s.setObject(payload(t))
	input, err := objects.DownloadInput(t.Context(), s.start, s.grants)
	if err != nil {
		t.Fatal(err)
	}
	if input.Kind != "check" || len(input.Checks) != 1 {
		t.Fatalf("input = %+v", input)
	}
}

func TestRejectsLoopbackUnlessExplicitlyEnabledSiblingPathsPublicACLsAndUnconstrainedPOSTPolicies(t *testing.T) {
	s := fixture(t, fixtureOptions{})
	if err := objects.ValidateGrants(s.start, objects.Options{}); code(err) != domain.InvalidInput {
		t.Fatalf("loopback without the allowance: %v", err)
	}
	sibling := clone(s.start)
	sibling.Input.URL = s.origin + "/jobs/other/input.json"
	public := clone(s.start)
	public.Output.Fields.Set("acl", "public-read")
	otherKey := clone(s.start)
	otherKey.Output.Fields.Set("key", "jobs/other/output.json")
	unconstrained := clone(s.start)
	unconstrained.Output.Fields.Set("Policy", policy(t, s.start.Output.ExpiresAt))
	for name, start := range map[string]runtime.RuntimeStart{
		"a sibling input": sibling, "a public ACL": public, "another output key": otherKey, "an unconstrained policy": unconstrained,
	} {
		if _, err := objects.DownloadInput(t.Context(), start, s.grants); code(err) != domain.InvalidInput {
			t.Fatalf("%s: %v", name, err)
		}
	}
	if input, _ := s.counts(); input != 0 {
		t.Fatalf("input requests = %d", input)
	}
}

func TestAcceptsOnlyTheConfiguredS3OriginAndAnExactJobKeyAndSizeCondition(t *testing.T) {
	s := fixture(t, fixtureOptions{})
	origin := "https://milo-private.s3.ap-northeast-2.amazonaws.com"
	start := clone(s.start)
	start.Input.URL = origin + "/jobs/work-001/input.json?X-Amz-Signature=fixture"
	start.Output.URL = origin + "/"
	start.Output.Fields.Set("Policy", policy(t, start.Output.ExpiresAt,
		map[string]any{"bucket": "milo-private"},
		map[string]any{"key": fieldOf(start, "key")},
		[]any{"content-length-range", 0, start.Output.MaxBytes},
	))
	if err := objects.ValidateGrants(start, objects.Options{AllowedS3Origins: []string{origin}}); err != nil {
		t.Fatal(err)
	}
	if err := objects.ValidateGrants(start, objects.Options{AllowedS3Origins: []string{origin + ".attacker.example"}}); code(err) != domain.InvalidInput {
		t.Fatalf("another origin: %v", err)
	}
	if key, err := objects.Key("work-001", objects.OutputObject); err != nil || key != "jobs/work-001/output.json" {
		t.Fatalf("key = %q, %v", key, err)
	}
	if _, err := objects.Key("../sibling", objects.InputObject); err == nil {
		t.Fatal("a sibling job key was made")
	}
}

func TestAcceptsTheGrantsTheS3SDKSignsForAJob(t *testing.T) {
	origin := "https://milo-fixture.s3.ap-northeast-2.amazonaws.com"
	signed := time.Now().UTC().Truncate(time.Second)
	expiresAt := signed.Add(9 * time.Hour)
	key := "jobs/expiry-test/output.json"
	date := signed.Format("20060102T150405Z")
	credential := "test-only/" + signed.Format("20060102") + "/ap-northeast-2/s3/aws4_request"
	fields := map[string]string{
		"Content-Type":     "application/json",
		"bucket":           "milo-fixture",
		"X-Amz-Algorithm":  "AWS4-HMAC-SHA256",
		"X-Amz-Credential": credential,
		"X-Amz-Date":       date,
		"key":              key,
	}
	fields["Policy"] = base64.StdEncoding.EncodeToString(encode(t, map[string]any{
		"expiration": expiresAt.Format("2006-01-02T15:04:05Z"),
		"conditions": []any{
			[]any{"content-length-range", 1, runtime64MiB},
			[]any{"eq", "$Content-Type", "application/json"},
			map[string]any{"Content-Type": "application/json"},
			map[string]any{"bucket": "milo-fixture"},
			map[string]any{"X-Amz-Algorithm": "AWS4-HMAC-SHA256"},
			map[string]any{"X-Amz-Credential": credential},
			map[string]any{"X-Amz-Date": date},
			map[string]any{"key": key},
		},
	}))
	fields["X-Amz-Signature"] = strings.Repeat("0", 64)
	start := runtime.RuntimeStart{
		Version:          1,
		Operation:        "start",
		WorkID:           "expiry-test",
		ExpectedRevision: revision,
		Input: runtime.RuntimeStartInput{
			URL: origin + "/jobs/expiry-test/input.json?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Date=" + date +
				"&X-Amz-Expires=32400&X-Amz-Signature=fixture&versionId=fixed-input-version",
			Sha256:    digest([]byte("input")),
			Bytes:     5,
			ExpiresAt: expiresAt.UnixMilli(),
		},
		Output: runtime.RuntimeStartOutput{
			URL:       origin + "/",
			Fields:    recordOf(fields),
			ExpiresAt: expiresAt.UnixMilli(),
			MaxBytes:  runtime64MiB,
		},
	}
	if err := objects.ValidateGrants(start, objects.Options{AllowedS3Origins: []string{origin}}); err != nil {
		t.Fatal(err)
	}
}

const runtime64MiB = 64 * 1024 * 1024

// testdata/api-signed-start.json holds a start with the grants the control service's S3 signing made for a
// job (tests/artifacts.test.ts keeps that signing in this form), its output signed two seconds after its
// input: the policy expires with the output grant, later than the input grant.
func TestAcceptsTheGrantsTheAPISignsWhenItsSigningFinishesLater(t *testing.T) {
	raw, err := os.ReadFile("testdata/api-signed-start.json")
	if err != nil {
		t.Fatal(err)
	}
	var start runtime.RuntimeStart
	if err := runtime.Decode("runtimeStart", raw, &start); err != nil {
		t.Fatalf("the recorded start is not a valid start: %v", err)
	}
	if start.Input.ExpiresAt >= start.Output.ExpiresAt {
		t.Fatalf("the output grant does not outlast the input grant: %d, %d", start.Input.ExpiresAt, start.Output.ExpiresAt)
	}
	origin := "https://milo-fixture.s3.ap-northeast-2.amazonaws.com"
	signed := start.Input.ExpiresAt - (9 * time.Hour).Milliseconds()
	valid := objects.Options{AllowedS3Origins: []string{origin}, Now: func() int64 { return signed }}
	if err := objects.ValidateGrants(start, valid); err != nil {
		t.Fatal(err)
	}
	// Until the input grant expires the grants hold; from then on they are refused.
	valid.Now = func() int64 { return start.Input.ExpiresAt - 1 }
	if err := objects.ValidateGrants(start, valid); err != nil {
		t.Fatalf("before the input grant expires: %v", err)
	}
	valid.Now = func() int64 { return start.Input.ExpiresAt }
	if err := objects.ValidateGrants(start, valid); code(err) != domain.InvalidInput {
		t.Fatalf("once the input grant expired: %v", err)
	}
}

func TestNeverFollowsASignedInputRedirect(t *testing.T) {
	s := fixture(t, fixtureOptions{})
	targetCalls := 0
	redirect := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		targetCalls++
		http.Redirect(w, r, s.start.Input.URL, http.StatusFound)
	}))
	t.Cleanup(redirect.Close)
	start := clone(s.start)
	start.Input.URL = redirect.URL + "/jobs/work-001/input.json"
	if _, err := objects.DownloadInput(t.Context(), start, s.grants); code(err) != domain.ProviderUnavailable {
		t.Fatalf("a redirect: %v", err)
	}
	if targetCalls != 1 {
		t.Fatalf("redirect calls = %d", targetCalls)
	}
	if input, _ := s.counts(); input != 0 {
		t.Fatalf("input requests = %d", input)
	}
}

func TestUploadsTheOutputBoundToTheJobAndConfirmsItsDigestAndSize(t *testing.T) {
	s := fixture(t, fixtureOptions{})
	upload, err := objects.UploadOutput(t.Context(), s.start, output(), s.grants)
	if err != nil {
		t.Fatal(err)
	}
	received := s.received()
	if len(received) != 1 {
		t.Fatalf("uploads = %d", len(received))
	}
	if err := runtime.Validate("runtimeOutput", received[0]); err != nil {
		t.Fatalf("the uploaded output is not valid: %v", err)
	}
	var got runtime.RuntimeOutput
	if err := json.Unmarshal(received[0], &got); err != nil {
		t.Fatal(err)
	}
	if got.WorkID != s.start.WorkID || got.Revision != revision || got.ActiveMS != 10 || !got.Terminated {
		t.Fatalf("output = %+v", got)
	}
	want := runtime.RuntimeObservationUpload{Confirmed: true, Sha256: digest(received[0]), Bytes: int64(len(received[0]))}
	if upload != want {
		t.Fatalf("upload = %+v, want %+v", upload, want)
	}
}

func TestDoesNotRetryAnAmbiguousOutputUploadOrClaimItWasConfirmed(t *testing.T) {
	s := fixture(t, fixtureOptions{ambiguousUpload: true})
	if _, err := objects.UploadOutput(t.Context(), s.start, output(), s.grants); code(err) != domain.OutcomeUnknown {
		t.Fatalf("an ambiguous upload: %v", err)
	}
	if _, outputs := s.counts(); outputs != 1 || len(s.received()) != 1 {
		t.Fatalf("output requests = %d", outputs)
	}
}

func TestUsesOnlyTheExplicitHTTPStoreOriginBucketAndExactJobPaths(t *testing.T) {
	s := fixture(t, fixtureOptions{developmentBucket: "milo-private"})
	if err := objects.ValidateGrants(s.start, objects.Options{}); code(err) != domain.InvalidInput {
		t.Fatalf("without the development store: %v", err)
	}
	development := objects.Options{DevelopmentObjectStore: &objects.DevelopmentObjectStore{Origin: s.origin, Bucket: "milo-private"}}
	if err := objects.ValidateGrants(s.start, development); err != nil {
		t.Fatal(err)
	}
	other := clone(s.start)
	other.Input.URL = s.origin + "/other/jobs/work-001/input.json"
	if err := objects.ValidateGrants(other, development); code(err) != domain.InvalidInput {
		t.Fatalf("another bucket path: %v", err)
	}
	if err := objects.ValidateGrants(s.start, objects.Options{
		DevelopmentObjectStore: &objects.DevelopmentObjectStore{Origin: "http://other-objects:9000", Bucket: "milo-private"},
	}); code(err) != domain.InvalidInput {
		t.Fatalf("another store: %v", err)
	}
	if _, err := objects.DownloadInput(t.Context(), s.start, development); err != nil {
		t.Fatal(err)
	}
	upload, err := objects.UploadOutput(t.Context(), s.start, output(), development)
	if err != nil || !upload.Confirmed {
		t.Fatalf("upload = %+v, %v", upload, err)
	}
	if _, outputs := s.counts(); outputs != 1 {
		t.Fatalf("output requests = %d", outputs)
	}
}

func TestRejectsExpiredGrantsAndAnOutputPastItsLimit(t *testing.T) {
	s := fixture(t, fixtureOptions{})
	late := s.grants
	late.Now = func() int64 { return s.start.Output.ExpiresAt }
	if err := objects.ValidateGrants(s.start, late); code(err) != domain.InvalidInput {
		t.Fatalf("expired grants: %v", err)
	}
	if _, err := objects.UploadOutput(t.Context(), s.start, output(), late); code(err) != domain.OutcomeUnknown {
		t.Fatalf("an expired output grant: %v", err)
	}
	small := clone(s.start)
	small.Output.MaxBytes = 10
	if _, err := objects.UploadOutput(t.Context(), small, output(), s.grants); code(err) != domain.InvalidInput {
		t.Fatalf("an output past its limit: %v", err)
	}
	if _, outputs := s.counts(); outputs != 0 {
		t.Fatalf("output requests = %d", outputs)
	}
}

// recordOf is a record of fields whose order the test does not judge, in name order.
func recordOf(fields map[string]string) runtime.Record[string] {
	record := runtime.Record[string]{}
	for _, key := range slices.Sorted(maps.Keys(fields)) {
		record = append(record, runtime.Entry[string]{Key: key, Value: fields[key]})
	}
	return record
}

// fieldOf is the value of a grant field.
func fieldOf(start runtime.RuntimeStart, name string) string {
	value, _ := start.Output.Fields.Get(name)
	return value
}
