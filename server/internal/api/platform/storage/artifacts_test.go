package storage

import (
	"bytes"
	"context"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"mime/multipart"
	"net"
	"net/http"
	"net/url"
	"os"
	"regexp"
	"strings"
	"sync"
	"syscall"
	"testing"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/credentials"
	"github.com/aws/aws-sdk-go-v2/service/s3"
	s3types "github.com/aws/aws-sdk-go-v2/service/s3/types"

	"github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/runtime/gateway/objects"
	"github.com/haandol/milo/server/internal/store"
)

// provider answers the S3 requests of a test in place of the network and records them.
type provider struct {
	mu       sync.Mutex
	requests []*http.Request
	answer   func(r *http.Request, call int) *http.Response
}

func (p *provider) Do(r *http.Request) (*http.Response, error) {
	if r.Body != nil {
		_, _ = io.Copy(io.Discard, r.Body)
	}
	p.mu.Lock()
	p.requests = append(p.requests, r)
	call := len(p.requests)
	p.mu.Unlock()
	response := p.answer(r, call)
	response.Request = r
	return response, nil
}

func (p *provider) calls() []*http.Request {
	p.mu.Lock()
	defer p.mu.Unlock()
	return append([]*http.Request(nil), p.requests...)
}

func answer(status int, header map[string]string, body string) *http.Response {
	h := http.Header{}
	for name, value := range header {
		h.Set(name, value)
	}
	return &http.Response{StatusCode: status, Header: h, Body: io.NopCloser(strings.NewReader(body)), ContentLength: int64(len(body))}
}

func s3Error(status int, code string) *http.Response {
	return answer(status, map[string]string{"Content-Type": "application/xml"},
		`<?xml version="1.0" encoding="UTF-8"?><Error><Code>`+code+`</Code><Message>not exposed</Message></Error>`)
}

type errorReader struct{ err error }

func (e errorReader) Read([]byte) (int, error) { return 0, e.err }

func syscallReset() error { return &net.OpError{Op: "read", Net: "tcp", Err: syscall.ECONNRESET} }

// testArtifacts uses the local configuration the TypeScript tests use: a closed loopback endpoint, path style and
// test-only keys.
func testArtifacts(t *testing.T, p *provider) *Artifacts {
	t.Helper()
	a, err := New("milo-fixture", aws.Config{
		Region:      "us-east-1",
		Credentials: credentials.NewStaticCredentialsProvider("test-only", "test-only", ""),
		HTTPClient:  p,
	}, Options{Endpoint: "http://127.0.0.1:1", PathStyle: true})
	if err != nil {
		t.Fatal(err)
	}
	return a
}

func codeOf(err error) domain.Code {
	var public *domain.Error
	if errors.As(err, &public) {
		return public.Code
	}
	return ""
}

func readJSON(t *testing.T, path string) *jsjson.Object {
	t.Helper()
	raw, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	value, err := jsjson.ParseBytes(raw)
	if err != nil {
		t.Fatal(err)
	}
	return value.(*jsjson.Object)
}

func get(o *jsjson.Object, path ...string) any {
	var value any = o
	for _, key := range path {
		value, _ = value.(*jsjson.Object).Get(key)
	}
	return value
}

func text(o *jsjson.Object, path ...string) string {
	s, _ := get(o, path...).(string)
	return s
}

func number(o *jsjson.Object, path ...string) int64 {
	n, _ := get(o, path...).(float64)
	return int64(n)
}

// signedNames are the grant parts that differ between two signings of the same job.
var signedNames = map[string]bool{"X-Amz-Date": true, "X-Amz-Credential": true, "X-Amz-Signature": true, "Policy": true}

func named(name string, value any) any {
	if signedNames[name] {
		return name
	}
	return name + "=" + string(jsjson.MustStringify(value))
}

// grantForm is what two signings of a job's grants share: the object URLs, the query parameters, form fields
// and policy conditions, with only the signing times, the credentials' dates and the signatures left out.
func grantForm(t *testing.T, inputURL, outputURL string, maxBytes int64, fields runtime.Record[string]) string {
	t.Helper()
	input, err := url.Parse(inputURL)
	if err != nil {
		t.Fatal(err)
	}
	query := []any{}
	for _, pair := range strings.Split(input.RawQuery, "&") {
		name, value, _ := strings.Cut(pair, "=")
		name, _ = url.QueryUnescape(name)
		value, _ = url.QueryUnescape(value)
		query = append(query, named(name, value))
	}
	form := []any{}
	for _, field := range fields {
		form = append(form, named(field.Key, field.Value))
	}
	policyText, _ := fields.Get("Policy")
	policy, err := jsjson.ParseBytes(js.DecodeBase64(policyText))
	if err != nil {
		t.Fatal(err)
	}
	conditions := []any{}
	for _, condition := range get(policy.(*jsjson.Object), "conditions").([]any) {
		if object, ok := condition.(*jsjson.Object); ok {
			entries := []any{}
			for _, key := range object.Keys() {
				value, _ := object.Get(key)
				entries = append(entries, named(key, value))
			}
			condition = entries
		}
		conditions = append(conditions, condition)
	}
	return string(jsjson.MustStringify(jsjson.Obj(
		"input", input.Scheme+"://"+input.Host+input.Path, "query", query, "output", outputURL,
		"maxBytes", maxBytes, "fields", form, "conditions", conditions)))
}

func recordOf(o *jsjson.Object) runtime.Record[string] {
	record := runtime.Record[string]{}
	for _, key := range o.Keys() {
		value, _ := o.String(key)
		record = append(record, runtime.Entry[string]{Key: key, Value: value})
	}
	return record
}

const acceptedStart = "../../../runtime/gateway/objects/testdata/api-signed-start.json"

func versioned(version string) func(*http.Request, int) *http.Response {
	return func(*http.Request, int) *http.Response {
		return answer(200, map[string]string{"x-amz-version-id": version}, "")
	}
}

// testdata/typescript-artifacts.json holds the grants the TypeScript artifacts signed for the same jobs,
// credentials and clocks: the Go grants are the same bytes, signatures included.
func TestGrantsAreTheTypeScriptSigningsByteForByte(t *testing.T) {
	recorded := readJSON(t, "testdata/typescript-artifacts.json")
	clock, postSigning := number(recorded, "clock"), number(recorded, "postSigning")
	for _, item := range get(recorded, "cases").([]any) {
		c := item.(*jsjson.Object)
		t.Run(text(c, "name"), func(t *testing.T) {
			p := &provider{answer: versioned(text(c, "version"))}
			a, err := New(text(c, "bucket"), aws.Config{
				Region: text(c, "options", "region"),
				Credentials: credentials.NewStaticCredentialsProvider(text(c, "options", "credentials", "accessKeyId"),
					text(c, "options", "credentials", "secretAccessKey"), text(c, "options", "credentials", "sessionToken")),
				HTTPClient: p,
			}, Options{
				Endpoint: text(c, "options", "endpoint"), GrantEndpoint: text(c, "options", "grantEndpoint"),
				PathStyle: get(c, "options", "forcePathStyle") == true, Now: func() int64 { return clock },
			})
			if err != nil {
				t.Fatal(err)
			}
			a.postClock = func() time.Time { return time.UnixMilli(postSigning) }
			prepared, err := a.Prepare(t.Context(), text(c, "workId"), []byte(text(c, "body")))
			if err != nil {
				t.Fatal(err)
			}
			want := get(c, "prepared").(*jsjson.Object)
			got := []any{
				prepared.Input.URL, prepared.Input.Sha256, prepared.Input.Bytes, prepared.Input.ExpiresAt,
				prepared.Output.URL, prepared.Output.ExpiresAt, prepared.Output.MaxBytes,
				prepared.InputKey, prepared.OutputKey, prepared.InputVersion,
			}
			expected := []any{
				text(want, "input", "url"), text(want, "input", "sha256"), number(want, "input", "bytes"), number(want, "input", "expiresAt"),
				text(want, "output", "url"), number(want, "output", "expiresAt"), number(want, "output", "maxBytes"),
				text(want, "inputKey"), text(want, "outputKey"), text(want, "inputVersion"),
			}
			for i := range got {
				if got[i] != expected[i] {
					t.Errorf("value %d = %v, want %v", i, got[i], expected[i])
				}
			}
			fields, _ := json.Marshal(prepared.Output.Fields)
			if wantFields := jsjson.MustStringify(get(want, "output", "fields")); string(fields) != string(wantFields) {
				t.Errorf("fields = %s\nwant %s", fields, wantFields)
			}
			// The one write is the conditional write of the input, which carries its checksum.
			calls := p.calls()
			if len(calls) != 1 || calls[0].Method != "PUT" || calls[0].Header.Get("If-None-Match") != "*" ||
				calls[0].Header.Get("Content-Type") != "application/json" || calls[0].Header.Get("X-Amz-Checksum-Sha256") == "" ||
				!strings.HasSuffix(calls[0].URL.Path, "/"+text(want, "inputKey")) {
				t.Fatalf("requests = %v", calls)
			}
		})
	}
}

// tests/artifacts.test.ts: keeps grant deadlines aligned with real SDK signatures when signing finishes later.
func TestKeepsGrantDeadlinesAlignedWithRealSignaturesWhenSigningFinishesLater(t *testing.T) {
	captured := time.Now().UnixMilli() - 2000
	a, err := New("milo-fixture", aws.Config{
		Region:      "ap-northeast-2",
		Credentials: credentials.NewStaticCredentialsProvider("test-only", "test-only", ""),
		HTTPClient:  &provider{answer: versioned("fixed-input-version")},
	}, Options{Now: func() int64 { return captured }})
	if err != nil {
		t.Fatal(err)
	}
	prepared, err := a.Prepare(t.Context(), "expiry-test", []byte(`{"kind":"transport-fixture"}`))
	if err != nil {
		t.Fatal(err)
	}
	policyText, _ := prepared.Output.Fields.Get("Policy")
	policy, err := jsjson.ParseBytes(js.DecodeBase64(policyText))
	if err != nil {
		t.Fatal(err)
	}
	input, _ := url.Parse(prepared.Input.URL)
	date := regexp.MustCompile(`^(\d{4})(\d{2})(\d{2})T(\d{2})(\d{2})(\d{2})Z$`).
		ReplaceAllString(input.Query().Get("X-Amz-Date"), "$1-$2-${3}T$4:$5:${6}Z")
	signingTime := int64(js.DateParse(date))
	if prepared.Input.ExpiresAt != signingTime+9*60*60*1000 {
		t.Errorf("input expires at %d, signed at %d", prepared.Input.ExpiresAt, signingTime)
	}
	if expiration := int64(js.DateParse(text(policy.(*jsjson.Object), "expiration"))); prepared.Output.ExpiresAt != expiration {
		t.Errorf("output expires at %d, its policy at %d", prepared.Output.ExpiresAt, expiration)
	}
	if prepared.Output.ExpiresAt <= captured+9*60*60*1000 {
		t.Errorf("the output grant does not outlast the clock's: %d", prepared.Output.ExpiresAt)
	}
	// The runtime accepts grants of this form, signed for this job.
	accepted := readJSON(t, acceptedStart)
	got := grantForm(t, prepared.Input.URL, prepared.Output.URL, prepared.Output.MaxBytes, prepared.Output.Fields)
	want := grantForm(t, text(accepted, "input", "url"), text(accepted, "output", "url"), number(accepted, "output", "maxBytes"),
		recordOf(get(accepted, "output", "fields").(*jsjson.Object)))
	if got != want {
		t.Errorf("grant form\n got %s\nwant %s", got, want)
	}
	if text(accepted, "workId") != "expiry-test" || text(accepted, "input", "sha256") != prepared.Input.Sha256 {
		t.Errorf("the accepted start is for another job or input")
	}
}

func start(workID string, prepared *Prepared) runtime.RuntimeStart {
	return runtime.RuntimeStart{
		Version: 1, Operation: "start", WorkID: workID, ExpectedRevision: strings.Repeat("a", 40),
		Input: prepared.Input, Output: prepared.Output,
	}
}

// The Go runtime's own check (objects.ValidateGrants) accepts what Prepare grants, on S3 and on the development
// object store, until the grants expire.
func TestTheRuntimeAcceptsThePreparedGrants(t *testing.T) {
	signed := time.Now().UnixMilli()
	for _, c := range []struct {
		name    string
		bucket  string
		options Options
		accept  objects.Options
	}{
		{"s3", "milo-fixture", Options{}, objects.Options{AllowedS3Origins: []string{"https://milo-fixture.s3.ap-northeast-2.amazonaws.com"}}},
		{"development", "milo-local", Options{Endpoint: "http://127.0.0.1:9006", GrantEndpoint: "http://objects:9000", PathStyle: true},
			objects.Options{DevelopmentObjectStore: &objects.DevelopmentObjectStore{Origin: "http://objects:9000", Bucket: "milo-local"}}},
	} {
		t.Run(c.name, func(t *testing.T) {
			c.options.Now = func() int64 { return signed }
			a, err := New(c.bucket, aws.Config{
				Region:      "ap-northeast-2",
				Credentials: credentials.NewStaticCredentialsProvider("test-only", "test-only", "session"),
				HTTPClient:  &provider{answer: versioned("v1")},
			}, c.options)
			if err != nil {
				t.Fatal(err)
			}
			prepared, err := a.Prepare(t.Context(), "job-1", []byte(`{"kind":"check"}`))
			if err != nil {
				t.Fatal(err)
			}
			c.accept.Now = func() int64 { return signed }
			if err := objects.ValidateGrants(start("job-1", prepared), c.accept); err != nil {
				t.Fatalf("the runtime refuses the grants: %v", err)
			}
			c.accept.Now = func() int64 { return prepared.Input.ExpiresAt - 1 }
			if err := objects.ValidateGrants(start("job-1", prepared), c.accept); err != nil {
				t.Fatalf("before the input grant expires: %v", err)
			}
			c.accept.Now = func() int64 { return prepared.Input.ExpiresAt }
			if err := objects.ValidateGrants(start("job-1", prepared), c.accept); codeOf(err) != domain.InvalidInput {
				t.Fatalf("once the input grant expired: %v", err)
			}
			// The grants name this job's objects only.
			c.accept.Now = func() int64 { return signed }
			if err := objects.ValidateGrants(start("job-2", prepared), c.accept); codeOf(err) != domain.InvalidInput {
				t.Fatalf("another job's start: %v", err)
			}
		})
	}
}

func TestPrepareRefusesWhatItCannotGrant(t *testing.T) {
	if _, err := New("Milo_Bucket", aws.Config{Region: "us-east-1"}, Options{}); codeOf(err) != domain.NotReady {
		t.Fatalf("a bucket name S3 refuses: %v", err)
	}
	// A store that keeps no versions cannot pin the input.
	for _, version := range []string{"", "null"} {
		p := &provider{answer: versioned(version)}
		if _, err := testArtifacts(t, p).Prepare(t.Context(), "job-1", []byte(`{}`)); codeOf(err) != domain.NotReady {
			t.Fatalf("version %q: %v", version, err)
		}
	}
	p := &provider{answer: versioned("v1")}
	if _, err := testArtifacts(t, p).Prepare(t.Context(), "../job", []byte(`{}`)); codeOf(err) != domain.InvalidInput {
		t.Fatalf("a job identifier outside the contract: %v", err)
	}
	if _, err := testArtifacts(t, p).Prepare(t.Context(), "job-1", make([]byte, RuntimeInputMaxBytes+1)); codeOf(err) != domain.NotReady {
		t.Fatalf("an input above the contract's size: %v", err)
	}
	if len(p.calls()) != 0 {
		t.Fatalf("a refused preparation sent %d requests", len(p.calls()))
	}
}

// A conditional write whose input already exists is settled by the bytes there: the same bytes are that
// version, other bytes a conflict.
func TestAnExistingInputSettlesTheConditionalWrite(t *testing.T) {
	for _, c := range []struct {
		existing string
		want     domain.Code
	}{{`{"kind":"check"}`, ""}, {`{"kind":"other"}`, domain.Conflict}} {
		p := &provider{answer: func(r *http.Request, _ int) *http.Response {
			if r.Method == "PUT" {
				return s3Error(412, "PreconditionFailed")
			}
			return answer(200, map[string]string{"x-amz-version-id": "existing"}, c.existing)
		}}
		prepared, err := testArtifacts(t, p).Prepare(t.Context(), "job-1", []byte(`{"kind":"check"}`))
		if codeOf(err) != c.want || (err == nil && prepared.InputVersion != "existing") {
			t.Fatalf("existing %s: %v", c.existing, err)
		}
		if calls := p.calls(); len(calls) != 2 || calls[1].Method != "GET" {
			t.Fatalf("existing %s: requests %v", c.existing, calls)
		}
	}
	// A refusal that settles nothing is not read again.
	p := &provider{answer: func(*http.Request, int) *http.Response { return s3Error(403, "AccessDenied") }}
	if _, err := testArtifacts(t, p).Write(t.Context(), []byte(`{}`)); err == nil || len(p.calls()) != 1 {
		t.Fatalf("a refused write: %v, %d requests", err, len(p.calls()))
	}
}

// tests/artifacts.test.ts: distinguishes a missing exact key from a denied existing result.
func TestDistinguishesAMissingExactKeyFromADeniedExistingResult(t *testing.T) {
	listing := ""
	p := &provider{answer: func(r *http.Request, _ int) *http.Response {
		if r.URL.Query().Get("list-type") == "2" {
			return answer(200, map[string]string{"Content-Type": "application/xml"},
				`<?xml version="1.0" encoding="UTF-8"?><ListBucketResult>`+listing+`</ListBucketResult>`)
		}
		return s3Error(403, "AccessDenied")
	}}
	a := testArtifacts(t, p)
	result, err := a.Result(t.Context(), "jobs/missing/output.json")
	if err != nil || result != nil {
		t.Fatalf("a missing result: %v, %v", result, err)
	}
	calls := p.calls()
	if len(calls) != 2 {
		t.Fatalf("requests = %d", len(calls))
	}
	list := calls[1]
	if !strings.HasPrefix(list.URL.Path, "/milo-fixture") || list.URL.Query().Get("prefix") != "jobs/missing/output.json" ||
		list.URL.Query().Get("max-keys") != "1" {
		t.Fatalf("listing = %s", list.URL)
	}
	listing = `<Contents><Key>jobs/private/output.json</Key></Contents>`
	if _, err := a.Result(t.Context(), "jobs/private/output.json"); codeOf(err) != domain.ProviderDenied {
		t.Fatalf("a denied existing result: %v", err)
	}
}

// tests/artifacts.test.ts: preserves uncertainty when the existence probe is denied and never reads a
// canonical key as a job result.
func TestPreservesUncertaintyWhenTheExistenceProbeIsDenied(t *testing.T) {
	p := &provider{answer: func(*http.Request, int) *http.Response { return s3Error(403, "AccessDenied") }}
	a := testArtifacts(t, p)
	if result, err := a.Result(t.Context(), "jobs/unverified/output.json"); err == nil || result != nil {
		t.Fatalf("a denied probe: %v, %v", result, err)
	}
	if _, err := a.Result(t.Context(), "canonical/private.json"); codeOf(err) != domain.InvalidInput {
		t.Fatalf("a canonical key: %v", err)
	}
	if len(p.calls()) != 2 {
		t.Fatalf("requests = %d", len(p.calls()))
	}
}

func TestReadsAResultAndAnswersAMissingOneAsNone(t *testing.T) {
	for _, c := range []struct {
		answer *http.Response
		want   string
		code   domain.Code
	}{
		{answer(200, nil, `{"result":"checked"}`), `{"result":"checked"}`, ""},
		{s3Error(404, "NoSuchKey"), "", ""},
		{s3Error(500, "InternalError"), "", domain.ProviderUnavailable},
		{answer(200, map[string]string{"Content-Length": "67108865"}, "x"), "", domain.ProviderUnavailable},
	} {
		p := &provider{answer: func(*http.Request, int) *http.Response { return c.answer }}
		if c.answer.Header.Get("Content-Length") != "" {
			c.answer.ContentLength = RuntimeOutputMaxBytes + 1
		}
		result, err := testArtifacts(t, p).Result(t.Context(), "jobs/job-1/output.json")
		if codeOf(err) != c.code || string(result) != c.want || (c.want == "" && result != nil) {
			t.Errorf("answer %d: %q, %v", c.answer.StatusCode, result, err)
		}
	}
}

// tests/artifacts.test.ts: rejects a canonical hash mismatch.
func TestRejectsACanonicalHashMismatch(t *testing.T) {
	p := &provider{answer: func(*http.Request, int) *http.Response { return answer(200, nil, "wrong") }}
	_, err := testArtifacts(t, p).Read(t.Context(), store.BodyBlob{
		Key: "canonical/" + strings.Repeat("a", 64) + ".json", SHA256: strings.Repeat("a", 64), Bytes: 5,
	})
	if codeOf(err) != domain.NotReady {
		t.Fatalf("a mismatching body: %v", err)
	}
	for _, reference := range []store.BodyBlob{
		{Key: "jobs/job-1/output.json", SHA256: strings.Repeat("a", 64), Bytes: 5},
		{Key: "canonical/" + strings.Repeat("a", 64) + ".json", SHA256: strings.Repeat("a", 64), Bytes: MaxCanonicalBytes + 1},
	} {
		if _, err := testArtifacts(t, p).Read(t.Context(), reference); codeOf(err) != domain.NotReady {
			t.Fatalf("reference %v: %v", reference, err)
		}
	}
}

// A read cut off by a lost connection is read once more; a second loss is the read's failure.
func TestReadsOnceMoreAfterALostConnection(t *testing.T) {
	body := []byte(`{"canonical":true}`)
	reference := store.BodyBlob{Key: "canonical/" + digest(body) + ".json", SHA256: digest(body), Bytes: int64(len(body))}
	for _, losses := range []int{1, 2} {
		p := &provider{answer: func(_ *http.Request, call int) *http.Response {
			if call <= losses {
				return &http.Response{StatusCode: 200, Header: http.Header{}, Body: io.NopCloser(io.MultiReader(
					strings.NewReader(`{"can`), errorReader{syscallReset()})), ContentLength: int64(len(body))}
			}
			return answer(200, nil, string(body))
		}}
		read, err := testArtifacts(t, p).Read(t.Context(), reference)
		if losses == 1 && (err != nil || string(read) != string(body)) {
			t.Fatalf("one lost connection: %q, %v", read, err)
		}
		if losses == 2 && err == nil {
			t.Fatalf("two lost connections read %q", read)
		}
		if len(p.calls()) != 2 {
			t.Fatalf("%d losses: %d requests", losses, len(p.calls()))
		}
	}
}

func TestInitializesOnlyAPlainHTTPDevelopmentStore(t *testing.T) {
	p := &provider{answer: versioned("")}
	a, err := New("milo-fixture", aws.Config{Region: "us-east-1", HTTPClient: p,
		Credentials: credentials.NewStaticCredentialsProvider("test-only", "test-only", "")}, Options{})
	if err != nil {
		t.Fatal(err)
	}
	if err := a.InitializeLocal(t.Context()); codeOf(err) != domain.NotReady || len(p.calls()) != 0 {
		t.Fatalf("an AWS bucket: %v", err)
	}
	p = &provider{answer: func(r *http.Request, call int) *http.Response {
		if call == 1 {
			return s3Error(409, "BucketAlreadyOwnedByYou")
		}
		return answer(200, nil, "")
	}}
	if err := testArtifacts(t, p).InitializeLocal(t.Context()); err != nil {
		t.Fatal(err)
	}
	if calls := p.calls(); len(calls) != 2 || calls[0].Method != "PUT" || !calls[1].URL.Query().Has("versioning") {
		t.Fatalf("requests = %v", calls)
	}
}

// The real S3-compatible checks run against the development object store (bun run local:up), or
// MILO_TEST_OBJECT_ENDPOINT; each makes its own bucket and removes only what it made.
func realArtifacts(t *testing.T) *Artifacts {
	t.Helper()
	endpoint := os.Getenv("MILO_TEST_OBJECT_ENDPOINT")
	if endpoint == "" {
		t.Skip("MILO_TEST_OBJECT_ENDPOINT is not set")
	}
	suffix := make([]byte, 8)
	_, _ = rand.Read(suffix)
	a, err := New("milo-test-"+hex.EncodeToString(suffix), aws.Config{
		Region:      "us-east-1",
		Credentials: credentials.NewStaticCredentialsProvider("milo-local", "milo-local-secret", ""),
	}, Options{Endpoint: endpoint, PathStyle: true})
	if err != nil {
		t.Fatal(err)
	}
	if err := a.InitializeLocal(t.Context()); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		ctx := context.Background()
		versions, err := a.client.ListObjectVersions(ctx, &s3.ListObjectVersionsInput{Bucket: aws.String(a.bucket)})
		if err != nil {
			t.Error(err)
			return
		}
		owned := []s3types.ObjectIdentifier{}
		for _, item := range versions.Versions {
			owned = append(owned, s3types.ObjectIdentifier{Key: item.Key, VersionId: item.VersionId})
		}
		for _, item := range versions.DeleteMarkers {
			owned = append(owned, s3types.ObjectIdentifier{Key: item.Key, VersionId: item.VersionId})
		}
		if len(owned) > 0 {
			if _, err := a.client.DeleteObjects(ctx, &s3.DeleteObjectsInput{Bucket: aws.String(a.bucket),
				Delete: &s3types.Delete{Objects: owned}}); err != nil {
				t.Error(err)
			}
		}
		if _, err := a.client.DeleteBucket(ctx, &s3.DeleteBucketInput{Bucket: aws.String(a.bucket)}); err != nil {
			t.Error(err)
		}
	})
	return a
}

// tests/artifacts.test.ts: writes an immutable canonical object and verifies its hash/size on a real read.
func TestRealWritesAnImmutableCanonicalObject(t *testing.T) {
	a := realArtifacts(t)
	body := jsjson.MustStringify(jsjson.Obj("evidence", "완전한 자료", "payload", strings.Repeat("x", 300_000)))
	first, err := a.Write(t.Context(), body)
	if err != nil {
		t.Fatal(err)
	}
	second, err := a.Write(t.Context(), body)
	if err != nil || first != second {
		t.Fatalf("writing again: %v, %v", second, err)
	}
	read, err := a.Read(t.Context(), first)
	if err != nil || !bytes.Equal(read, body) {
		t.Fatalf("read: %v", err)
	}
}

// tests/artifacts.test.ts: pins the input version and restricts output POST to the one job key.
func TestRealPinsTheInputVersionAndRestrictsTheOutputPost(t *testing.T) {
	a := realArtifacts(t)
	input := []byte(`{"kind":"assessment-fixture","note":"transport only"}`)
	prepared, err := a.Prepare(t.Context(), "signed-job", input)
	if err != nil {
		t.Fatal(err)
	}
	source, _ := url.Parse(prepared.Input.URL)
	if prepared.InputVersion == "" || source.Query().Get("versionId") != prepared.InputVersion {
		t.Fatalf("input version %q in %s", prepared.InputVersion, prepared.Input.URL)
	}
	response, err := http.Get(prepared.Input.URL)
	if err != nil {
		t.Fatal(err)
	}
	read, _ := io.ReadAll(response.Body)
	response.Body.Close()
	if response.StatusCode != 200 || !bytes.Equal(read, input) {
		t.Fatalf("input grant: %d %s", response.StatusCode, read)
	}
	if result, err := a.Result(t.Context(), prepared.OutputKey); err != nil || result != nil {
		t.Fatalf("no result yet: %q, %v", result, err)
	}
	upload := func(key string) int {
		var form bytes.Buffer
		writer := multipart.NewWriter(&form)
		for _, field := range prepared.Output.Fields {
			value := field.Value
			if field.Key == "key" {
				value = key
			}
			_ = writer.WriteField(field.Key, value)
		}
		part, _ := writer.CreatePart(map[string][]string{
			"Content-Disposition": {`form-data; name="file"; filename="blob"`}, "Content-Type": {"application/json"},
		})
		_, _ = part.Write([]byte(`{"result":"checked"}`))
		_ = writer.Close()
		response, err := http.Post(prepared.Output.URL, writer.FormDataContentType(), &form)
		if err != nil {
			t.Fatal(err)
		}
		_, _ = io.Copy(io.Discard, response.Body)
		response.Body.Close()
		return response.StatusCode
	}
	if status := upload("canonical/unauthorized.json"); status != 403 {
		t.Fatalf("an upload to another key: %d", status)
	}
	if status := upload(prepared.OutputKey); status < 200 || status > 299 {
		t.Fatalf("the job's upload: %d", status)
	}
	if result, err := a.Result(t.Context(), prepared.OutputKey); err != nil || string(result) != `{"result":"checked"}` {
		t.Fatalf("result: %q, %v", result, err)
	}
	if _, err := a.Prepare(t.Context(), "signed-job", []byte(`{"kind":"assessment-fixture","note":"changed"}`)); codeOf(err) != domain.Conflict {
		t.Fatalf("other input for the same job: %v", err)
	}
}
