package runtimeplatform

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/service/bedrockagentcore"

	rt "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
)

var imageRevision = strings.Repeat("a", 40)

// probeReply is the fixture runtime's probe answer.
func probeReply() map[string]any {
	return map[string]any{
		"version":  1,
		"revision": imageRevision,
		"model":    "fixture-model",
		"error":    nil,
		"readiness": map[string]any{
			"runtime":         true,
			"codex":           rt.CodexVersion,
			"adrWriter":       rt.ToolVersion,
			"ontologyWriter":  rt.ToolVersion,
			"modelConfigured": true,
		},
	}
}

func encode(t *testing.T, value any) []byte {
	t.Helper()
	raw, err := json.Marshal(value)
	if err != nil {
		t.Fatal(err)
	}
	return raw
}

func probe() rt.RuntimeControl {
	return rt.RuntimeControl{Version: 1, Operation: rt.Probe, ExpectedRevision: imageRevision}
}

func status(workID, digest string) rt.RuntimeControl {
	return rt.RuntimeControl{Version: 1, Operation: rt.Status, ExpectedRevision: imageRevision, WorkID: &workID, InputDigest: &digest}
}

func observation(session, workID, digest string) map[string]any {
	return map[string]any{
		"version": 1, "sessionId": session, "workId": workID, "inputDigest": digest, "revision": imageRevision,
		"state": "running", "startedAt": 10, "completedAt": nil, "activeMs": 1, "terminated": false, "error": nil,
		"upload": nil, "quietMs": nil,
	}
}

var awsTarget = Target{
	ARN:       "arn:aws:bedrock-agentcore:us-east-1:123456789012:runtime/milo_fixture",
	Qualifier: "live",
	Revision:  imageRevision,
}

func testConfig() aws.Config {
	return aws.Config{
		Region: "us-east-1",
		Credentials: aws.CredentialsProviderFunc(func(context.Context) (aws.Credentials, error) {
			return aws.Credentials{AccessKeyID: "AKIDEXAMPLE", SecretAccessKey: "fixture-secret", SessionToken: "fixture-token"}, nil
		}),
	}
}

func awsTransport(t *testing.T, target Target, url string, more ...func(*bedrockagentcore.Options)) *AWSTransport {
	t.Helper()
	options := append([]func(*bedrockagentcore.Options){func(o *bedrockagentcore.Options) { o.BaseEndpoint = aws.String(url) }}, more...)
	transport, err := NewAWSTransport(target, testConfig(), options...)
	if err != nil {
		t.Fatal(err)
	}
	return transport
}

func asFailure(t *testing.T, err error) *TransportFailure {
	t.Helper()
	var failure *TransportFailure
	if !errors.As(err, &failure) {
		t.Fatalf("error = %v (%T), want a TransportFailure", err, err)
	}
	return failure
}

func wantFailure(t *testing.T, err error, code domain.Code, confirmed bool) {
	t.Helper()
	failure := asFailure(t, err)
	if failure.Code != code || failure.RejectionConfirmed != confirmed {
		t.Fatalf("failure = %+v, want %s confirmed=%v", failure, code, confirmed)
	}
	if domain.Safe(err).Code != code {
		t.Fatalf("public failure = %s, want %s", domain.Safe(err).Code, code)
	}
}

func wantPlain(t *testing.T, err error, code domain.Code) {
	t.Helper()
	var failure *TransportFailure
	if errors.As(err, &failure) {
		t.Fatalf("error = %+v, want a plain public failure", failure)
	}
	var public *domain.Error
	if !errors.As(err, &public) || public.Code != code {
		t.Fatalf("error = %v, want %s", err, code)
	}
}

type recorded struct {
	path, query string
	header      http.Header
	body        []byte
}

type recorder struct {
	mu    sync.Mutex
	calls []recorded
}

func (r *recorder) record(request *http.Request) recorded {
	body, _ := io.ReadAll(request.Body)
	call := recorded{path: request.URL.Path, query: request.URL.RawQuery, header: request.Header.Clone(), body: body}
	r.mu.Lock()
	r.calls = append(r.calls, call)
	r.mu.Unlock()
	return call
}

func (r *recorder) all() []recorded {
	r.mu.Lock()
	defer r.mu.Unlock()
	return append([]recorded(nil), r.calls...)
}

// agentCore answers as the AgentCore data plane does for InvokeAgentRuntime and StopRuntimeSession.
func agentCoreServer(t *testing.T, calls *recorder, invoke http.HandlerFunc) *httptest.Server {
	t.Helper()
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if strings.HasSuffix(r.URL.Path, "/stopruntimesession") {
			calls.record(r)
			w.Header().Set("Content-Type", "application/json")
			w.Header().Set("X-Amzn-Bedrock-AgentCore-Runtime-Session-Id", r.Header.Get(SessionHeader))
			_, _ = w.Write([]byte(`{}`))
			return
		}
		invoke(w, r)
	}))
	t.Cleanup(server.Close)
	return server
}

func TestAWSTransportCallsTheFixedTargetAndMakesOneCallPerOperation(t *testing.T) {
	calls := &recorder{}
	server := agentCoreServer(t, calls, func(w http.ResponseWriter, r *http.Request) {
		calls.record(r)
		w.Header().Set("Content-Type", "application/json")
		w.Header().Set("X-Amzn-Bedrock-AgentCore-Runtime-Session-Id", "session")
		_, _ = w.Write(encode(t, probeReply()))
	})
	mutable := awsTarget
	transport := awsTransport(t, mutable, server.URL, func(o *bedrockagentcore.Options) { o.RetryMaxAttempts = 5 })
	mutable.Qualifier = "other"
	answer, err := transport.Invoke(context.Background(), "session", probe())
	if err != nil {
		t.Fatal(err)
	}
	if answer.Probe == nil || answer.Probe.Model != "fixture-model" || answer.Probe.Revision != imageRevision ||
		!answer.Probe.Readiness.Runtime || *answer.Probe.Readiness.Codex != rt.CodexVersion || answer.Observation != nil {
		t.Fatalf("answer = %+v", answer)
	}
	if err := transport.Stop(context.Background(), "session", ""); err != nil {
		t.Fatal(err)
	}
	all := calls.all()
	if len(all) != 2 {
		t.Fatalf("calls = %d, want 2", len(all))
	}
	invoke := all[0]
	if invoke.path != "/runtimes/"+awsTarget.ARN+"/invocations" || invoke.query != "qualifier=live" ||
		invoke.header.Get(SessionHeader) != "session" || invoke.header.Get("Content-Type") != "application/json" ||
		invoke.header.Get("Accept") != "application/json" ||
		!strings.HasPrefix(invoke.header.Get("Authorization"), "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/") ||
		!strings.Contains(invoke.header.Get("Authorization"), "/us-east-1/bedrock-agentcore/aws4_request") {
		t.Fatalf("invocation = %+v", invoke)
	}
	if string(invoke.body) != `{"version":1,"operation":"probe","expectedRevision":"`+imageRevision+`"}` {
		t.Fatalf("payload = %s", invoke.body)
	}
	stop := all[1]
	if stop.path != "/runtimes/"+awsTarget.ARN+"/stopruntimesession" || stop.query != "qualifier=live" ||
		stop.header.Get(SessionHeader) != "session" {
		t.Fatalf("stop = %+v", stop)
	}
	var token struct{ ClientToken string }
	if err := json.Unmarshal(stop.body, &token); err != nil || token.ClientToken != stopToken(awsTarget, "session", "") {
		t.Fatalf("stop body = %s", stop.body)
	}
	// Production construction disables mutation retries whatever else the options set.
	if got := transport.Client().Options().RetryMaxAttempts; got != 1 {
		t.Fatalf("RetryMaxAttempts = %d, want 1", got)
	}
	if transport.Target() != awsTarget {
		t.Fatalf("target = %+v", transport.Target())
	}
}

func TestAWSTransportNeverRepeatsAFailedCall(t *testing.T) {
	var invocations atomic.Int32
	server := agentCoreServer(t, &recorder{}, func(w http.ResponseWriter, r *http.Request) {
		invocations.Add(1)
		w.Header().Set("Content-Type", "application/json")
		w.WriteHeader(http.StatusInternalServerError)
		_, _ = w.Write([]byte(`{"message":"internal detail of the provider"}`))
	})
	_, err := awsTransport(t, awsTarget, server.URL).Invoke(context.Background(), "session", probe())
	wantFailure(t, err, domain.ProviderUnavailable, false)
	if invocations.Load() != 1 {
		t.Fatalf("invocations = %d, want 1", invocations.Load())
	}
	if strings.Contains(err.Error(), "internal detail") {
		t.Fatalf("error carries the provider text: %v", err)
	}
}

func TestAWSTransportClassifiesProviderRejections(t *testing.T) {
	cases := []struct {
		kind      string
		status    int
		code      domain.Code
		confirmed bool
	}{
		{"AccessDeniedException", 403, domain.ProviderDenied, true},
		{"ValidationException", 400, domain.InvalidInput, true},
		{"ResourceNotFoundException", 404, domain.NotFound, true},
		{"ThrottlingException", 429, domain.ProviderUnavailable, true},
		{"ServiceQuotaExceededException", 402, domain.ProviderUnavailable, true},
		{"RuntimeClientError", 424, domain.ProviderUnavailable, false},
		{"InternalServerException", 500, domain.ProviderUnavailable, false},
	}
	for _, c := range cases {
		t.Run(c.kind, func(t *testing.T) {
			server := agentCoreServer(t, &recorder{}, func(w http.ResponseWriter, r *http.Request) {
				w.Header().Set("Content-Type", "application/json")
				w.Header().Set("X-Amzn-ErrorType", c.kind)
				w.WriteHeader(c.status)
				_, _ = w.Write([]byte(`{"message":"secret provider detail"}`))
			})
			_, err := awsTransport(t, awsTarget, server.URL).Invoke(context.Background(), "session", probe())
			wantFailure(t, err, c.code, c.confirmed)
			if strings.Contains(err.Error(), "secret provider detail") {
				t.Fatalf("error carries the provider text: %v", err)
			}
		})
	}
}

func TestAWSTransportBoundsAResponseStreamThatStallsAfterHeaders(t *testing.T) {
	closed := make(chan struct{})
	release := make(chan struct{})
	defer close(release)
	server := agentCoreServer(t, &recorder{}, func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		w.Header().Set("X-Amzn-Bedrock-AgentCore-Runtime-Session-Id", "session")
		w.WriteHeader(http.StatusOK)
		_, _ = w.Write([]byte(`{"version":`))
		w.(http.Flusher).Flush()
		select {
		case <-r.Context().Done():
			close(closed)
		case <-release:
		}
	})
	ctx, cancel := context.WithCancel(context.Background())
	result := make(chan error, 1)
	go func() {
		_, err := awsTransport(t, awsTarget, server.URL).Invoke(ctx, "session", probe())
		result <- err
	}()
	time.Sleep(200 * time.Millisecond)
	cancel()
	select {
	case err := <-result:
		wantFailure(t, err, domain.Cancelled, false)
	case <-time.After(5 * time.Second):
		t.Fatal("the stalled stream was not abandoned")
	}
	// The abandoned stream is closed, not left open.
	select {
	case <-closed:
	case <-time.After(5 * time.Second):
		t.Fatal("the stalled stream was left open")
	}
}

func TestAWSTransportRefusesAnswersForAnotherSessionOrNotJSON(t *testing.T) {
	cases := []struct {
		name    string
		session string
		media   string
		code    domain.Code
	}{
		{"another session", "other-session", "application/json", domain.Conflict},
		{"not JSON", "session", "text/plain", domain.ProviderUnavailable},
		{"JSON with parameters", "session", " Application/JSON ; charset=utf-8", ""},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			server := agentCoreServer(t, &recorder{}, func(w http.ResponseWriter, r *http.Request) {
				w.Header().Set("Content-Type", c.media)
				w.Header().Set("X-Amzn-Bedrock-AgentCore-Runtime-Session-Id", c.session)
				_, _ = w.Write(encode(t, probeReply()))
			})
			_, err := awsTransport(t, awsTarget, server.URL).Invoke(context.Background(), "session", probe())
			if c.code == "" {
				if err != nil {
					t.Fatal(err)
				}
				return
			}
			wantPlain(t, err, c.code)
		})
	}
}

func TestAWSStopRequiresAnAcceptedStopOfTheSameSession(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		w.Header().Set("X-Amzn-Bedrock-AgentCore-Runtime-Session-Id", "another")
		_, _ = w.Write([]byte(`{}`))
	}))
	defer server.Close()
	wantPlain(t, awsTransport(t, awsTarget, server.URL).Stop(context.Background(), "session", ""), domain.Conflict)
	denied := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		w.Header().Set("X-Amzn-ErrorType", "AccessDeniedException")
		w.WriteHeader(http.StatusForbidden)
		_, _ = w.Write([]byte(`{"message":"no"}`))
	}))
	defer denied.Close()
	wantFailure(t, awsTransport(t, awsTarget, denied.URL).Stop(context.Background(), "session", ""), domain.ProviderDenied, true)
}

func TestEachUseOfASharedSessionIsStoppedWithItsOwnToken(t *testing.T) {
	shared := ChangeSession("project", "request-1")
	first := stopToken(awsTarget, shared, stopUse(shared, "execution-1"))
	if again := stopToken(awsTarget, shared, stopUse(shared, "execution-1")); again != first {
		t.Fatal("the repeated stop of one execution is another request")
	}
	if next := stopToken(awsTarget, shared, stopUse(shared, "execution-2")); next == first {
		t.Fatal("the next execution's stop repeats the first one's request")
	}
	// A session of one execution is stopped as recorded from the TypeScript client.
	if own := "milo-work-execution-1"; stopUse(own, "execution-1") != "" {
		t.Fatal("a session of one execution names its use")
	}
}

func TestStopTokensMatchTheTypeScriptClient(t *testing.T) {
	raw, err := os.ReadFile("testdata/typescript-runtime.json")
	if err != nil {
		t.Fatal(err)
	}
	var fixture struct {
		StopTokens []struct {
			ARN, Qualifier, Session, ClientToken string
		}
	}
	if err := json.Unmarshal(raw, &fixture); err != nil {
		t.Fatal(err)
	}
	for _, c := range fixture.StopTokens {
		if got := stopToken(Target{ARN: c.ARN, Qualifier: c.Qualifier}, c.Session, ""); got != c.ClientToken {
			t.Errorf("stopToken(%q, %q, %q) = %s, want %s", c.ARN, c.Qualifier, c.Session, got, c.ClientToken)
		}
	}
}

func TestAWSTransportNeedsARuntimeTarget(t *testing.T) {
	for _, target := range []Target{
		{ARN: "arn:aws:lambda:us-east-1:123456789012:function:x", Qualifier: "live", Revision: imageRevision},
		{ARN: awsTarget.ARN + "/runtime-endpoint/DEFAULT", Qualifier: "live", Revision: imageRevision},
		{ARN: awsTarget.ARN, Qualifier: "", Revision: imageRevision},
		{ARN: awsTarget.ARN, Qualifier: "live", Revision: "A" + imageRevision[1:]},
		{ARN: awsTarget.ARN, Qualifier: "live", Revision: imageRevision[1:]},
	} {
		if _, err := NewAWSTransport(target, testConfig()); domain.Safe(err).Code != domain.NotReady {
			t.Errorf("NewAWSTransport(%+v) = %v, want not_ready", target, err)
		}
	}
	for _, arn := range []string{
		"arn:aws-cn:bedrock-agentcore:cn-north-1:123456789012:runtime/milo",
		"arn:aws-us-gov:bedrock-agentcore:us-gov-west-1:123456789012:runtime/milo-code_1",
	} {
		if _, err := NewAWSTransport(Target{ARN: arn, Qualifier: "q", Revision: imageRevision}, testConfig()); err != nil {
			t.Errorf("NewAWSTransport(%s) = %v", arn, err)
		}
	}
}

var token = strings.Repeat("t", 64)

func localTransport(t *testing.T, url string) *LocalTransport {
	t.Helper()
	transport, err := NewLocalTransport(url, token, imageRevision)
	if err != nil {
		t.Fatal(err)
	}
	return transport
}

func TestLocalTransportSendsBearerAndSessionHeadersAndKeepsATypedRejection(t *testing.T) {
	calls := &recorder{}
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls.record(r)
		w.Header().Set("Content-Type", "application/json")
		w.WriteHeader(http.StatusConflict)
		_, _ = w.Write([]byte(`{"version":1,"error":"not_ready"}`))
	}))
	defer server.Close()
	transport := localTransport(t, server.URL)
	_, err := transport.Invoke(context.Background(), "session", probe())
	wantFailure(t, err, domain.NotReady, true)
	call := calls.all()[0]
	if call.header.Get("Authorization") != "Bearer "+token || call.header.Get(SessionHeader) != "session" ||
		call.path != "/invocations" || call.header.Get("Content-Type") != "application/json" {
		t.Fatalf("request = %+v", call)
	}
	if strings.Contains(transport.Target().ARN, "http") || transport.Target().Qualifier != "local" {
		t.Fatalf("target = %+v", transport.Target())
	}
	if err := transport.Stop(context.Background(), "session", ""); err != nil || len(calls.all()) != 1 {
		t.Fatalf("stop = %v, calls = %d", err, len(calls.all()))
	}
}

func TestLocalTransportNeverFollowsRedirectsAndRejectsOversizedReplies(t *testing.T) {
	var targetCalls atomic.Int32
	target := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { targetCalls.Add(1) }))
	defer target.Close()
	redirect := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Location", target.URL)
		w.WriteHeader(http.StatusFound)
	}))
	defer redirect.Close()
	_, err := localTransport(t, redirect.URL).Invoke(context.Background(), "session", probe())
	if domain.Safe(err).Code != domain.ProviderUnavailable {
		t.Fatalf("redirect = %v", err)
	}
	if targetCalls.Load() != 0 {
		t.Fatalf("the redirect was followed")
	}
	huge := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		reply := probeReply()
		reply["huge"] = strings.Repeat("x", 70_000)
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write(encode(t, reply))
	}))
	defer huge.Close()
	_, err = localTransport(t, huge.URL).Invoke(context.Background(), "session", probe())
	if domain.Safe(err).Code != domain.ProviderUnavailable {
		t.Fatalf("oversized reply = %v", err)
	}
}

func TestControlsThatCannotBeTheTargetsAreRefusedBeforeSending(t *testing.T) {
	var calls atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { calls.Add(1) }))
	defer server.Close()
	transport := localTransport(t, server.URL)
	cancelled, cancel := context.WithCancel(context.Background())
	cancel()
	_, err := transport.Invoke(cancelled, "session", probe())
	wantFailure(t, err, domain.Cancelled, true)
	for _, session := range []string{"", "-leading", "has space", strings.Repeat("s", 257), "세션"} {
		_, err := transport.Invoke(context.Background(), session, probe())
		wantPlain(t, err, domain.InvalidInput)
	}
	if _, err := transport.Invoke(context.Background(), "a"+strings.Repeat("b", 255), probe()); err == nil {
		t.Fatal("the empty server's answer was accepted")
	} else if errors.Is(err, domain.NewError(domain.InvalidInput)) {
		t.Fatal(err)
	}
	invalid := probe()
	invalid.Version = 2
	_, err = transport.Invoke(context.Background(), "session", invalid)
	wantFailure(t, err, domain.InvalidInput, true)
	other := probe()
	other.ExpectedRevision = strings.Repeat("b", 40)
	_, err = transport.Invoke(context.Background(), "session", other)
	wantFailure(t, err, domain.NotReady, true)
	large := status("work-1", strings.Repeat("d", 64))
	large.Operation = rt.PurpleStart
	large.InputDigest = nil
	fields := rt.Record[string]{}
	fields.Set("Policy", strings.Repeat("p", 70_000))
	large.Input = &rt.RuntimeStartInput{URL: "https://private.s3.us-east-1.amazonaws.com/input", Sha256: strings.Repeat("d", 64), Bytes: 10, ExpiresAt: 1}
	large.Output = &rt.RuntimeStartOutput{URL: "https://private.s3.us-east-1.amazonaws.com/", Fields: fields, ExpiresAt: 1, MaxBytes: 10}
	_, err = transport.Invoke(context.Background(), "session", large)
	wantFailure(t, err, domain.InvalidInput, true)
	if calls.Load() != 1 {
		t.Fatalf("calls = %d, want only the valid session's", calls.Load())
	}
}

func TestRepliesAreValidatedAgainstTheControl(t *testing.T) {
	digest := strings.Repeat("d", 64)
	otherProbe := probeReply()
	otherProbe["revision"] = strings.Repeat("b", 40)
	badProbe := probeReply()
	badProbe["extra"] = true
	cases := []struct {
		name      string
		control   rt.RuntimeControl
		status    int
		media     string
		body      string
		code      domain.Code
		failure   bool
		confirmed bool
	}{
		{name: "probe of another revision", control: probe(), status: 200, body: string(encode(t, otherProbe)), code: domain.Conflict},
		{name: "malformed probe", control: probe(), status: 200, body: string(encode(t, badProbe)), code: domain.Conflict},
		{name: "observation", control: status("work-1", digest), status: 200, body: string(encode(t, observation("session", "work-1", digest)))},
		{name: "observation of another work", control: status("work-1", digest), status: 200, body: string(encode(t, observation("session", "work-2", digest))), code: domain.Conflict},
		{name: "observation of another session", control: status("work-1", digest), status: 200, body: string(encode(t, observation("other", "work-1", digest))), code: domain.Conflict},
		{name: "observation of another input", control: status("work-1", digest), status: 200, body: string(encode(t, observation("session", "work-1", strings.Repeat("e", 64)))), code: domain.Conflict},
		{name: "malformed observation", control: status("work-1", digest), status: 200, body: `{"version":1}`, code: domain.ProviderUnavailable},
		{name: "not JSON", control: probe(), status: 200, body: `{"version":`, code: domain.ProviderUnavailable},
		{name: "not UTF-8", control: probe(), status: 200, body: "\"\xff\"", code: domain.ProviderUnavailable},
		{name: "byte order mark", control: probe(), status: 200, body: "\xEF\xBB\xBF" + string(encode(t, probeReply()))},
		{name: "not a JSON media type", control: probe(), status: 200, media: "text/json", body: string(encode(t, probeReply())), code: domain.ProviderUnavailable},
		{name: "runtime error below 500", control: probe(), status: 401, body: `{"version":1,"error":"unauthenticated"}`, code: domain.Unauthenticated, failure: true, confirmed: true},
		{name: "unconfirmed runtime error", control: probe(), status: 409, body: `{"version":1,"error":"tool_unavailable"}`, code: domain.ToolUnavailable, failure: true},
		{name: "runtime error at 500", control: probe(), status: 503, body: `{"version":1,"error":"not_ready"}`, code: domain.NotReady, failure: true},
		{name: "unknown runtime error", control: probe(), status: 400, body: `{"version":1,"error":"forbidden"}`, code: domain.ProviderUnavailable, failure: true},
		{name: "error of another version", control: probe(), status: 400, body: `{"version":2,"error":"conflict"}`, code: domain.ProviderUnavailable, failure: true},
		{name: "failure without a runtime error", control: probe(), status: 404, body: `[]`, code: domain.ProviderUnavailable, failure: true},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				media := c.media
				if media == "" {
					media = "application/json; charset=utf-8"
				}
				w.Header().Set("Content-Type", media)
				w.WriteHeader(c.status)
				_, _ = w.Write([]byte(c.body))
			}))
			defer server.Close()
			answer, err := localTransport(t, server.URL).Invoke(context.Background(), "session", c.control)
			switch {
			case c.code == "":
				if err != nil {
					t.Fatal(err)
				}
				if answer.Probe == nil && answer.Observation == nil {
					t.Fatalf("answer = %+v", answer)
				}
			case c.failure:
				wantFailure(t, err, c.code, c.confirmed)
			default:
				wantPlain(t, err, c.code)
			}
		})
	}
}

func TestDiscardRepliesNameTheSessionAndRevision(t *testing.T) {
	control := rt.RuntimeControl{Version: 1, Operation: rt.Discard, ExpectedRevision: imageRevision, Hook: rt.Null[rt.DiscardHook]()}
	answer := func(session string) string {
		return string(encode(t, map[string]any{"version": 1, "sessionId": session, "revision": imageRevision, "discarded": true, "hook": nil}))
	}
	for _, c := range []struct {
		body string
		code domain.Code
	}{
		{answer("session"), ""},
		{answer("other"), domain.Conflict},
		{`{"version":1}`, domain.ProviderUnavailable},
	} {
		server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			w.Header().Set("Content-Type", "application/json")
			_, _ = w.Write([]byte(c.body))
		}))
		reply, err := localTransport(t, server.URL).Invoke(context.Background(), "session", control)
		server.Close()
		if c.code == "" {
			if err != nil {
				t.Fatal(err)
			}
			if reply.Discard == nil || !reply.Discard.Discarded {
				t.Fatalf("reply = %+v", reply)
			}
			continue
		}
		wantPlain(t, err, c.code)
	}
}

func TestLocalTransportNeedsAPlainDevelopmentHost(t *testing.T) {
	for _, url := range []string{
		"https://127.0.0.1:8080",
		"http://user:pass@127.0.0.1:8080",
		"http://user@127.0.0.1:8080",
		"http://127.0.0.1:8080/path",
		"http://127.0.0.1:8080/?query=1",
		"http://127.0.0.1:8080/#fragment",
		"http:///",
		"not a url",
	} {
		if _, err := NewLocalTransport(url, token, imageRevision); domain.Safe(err).Code != domain.NotReady {
			t.Errorf("NewLocalTransport(%q) = %v, want not_ready", url, err)
		}
	}
	for _, bad := range []string{strings.Repeat("t", 31), strings.Repeat("t", 1025), strings.Repeat("t", 40) + " x", strings.Repeat("t", 40) + " "} {
		if _, err := NewLocalTransport("http://127.0.0.1:8080", bad, imageRevision); domain.Safe(err).Code != domain.NotReady {
			t.Errorf("token %q accepted", bad)
		}
	}
	if _, err := NewLocalTransport("http://127.0.0.1:8080", token, "x"); domain.Safe(err).Code != domain.NotReady {
		t.Error("revision accepted")
	}
	for url, arn := range map[string]string{
		"http://127.0.0.1:8080":  "local:127.0.0.1:8080",
		"http://LocalHost:80/":   "local:localhost",
		"http://localhost:9000/": "local:localhost:9000",
	} {
		transport, err := NewLocalTransport(url, strings.Repeat("😀", 16), imageRevision)
		if err != nil || transport.Target().ARN != arn {
			t.Errorf("NewLocalTransport(%q) = %+v, %v; want %s", url, transport, err, arn)
		}
	}
}

func TestControlTimeouts(t *testing.T) {
	for _, c := range []struct {
		operation rt.RuntimeControlOperation
		stop      bool
		want      time.Duration
	}{
		{rt.Probe, false, 90 * time.Second},
		{rt.Cancel, false, 30 * time.Second},
		{"", true, 30 * time.Second},
		{rt.Status, false, 10 * time.Second},
		{rt.PurpleStart, false, 10 * time.Second},
		{rt.Stall, false, 10 * time.Second},
		{rt.Discard, false, 10 * time.Second},
	} {
		if got := controlTimeout(c.operation, c.stop); got != c.want {
			t.Errorf("controlTimeout(%q, %v) = %v, want %v", c.operation, c.stop, got, c.want)
		}
	}
}

func TestAbortableAnswersWhenTheContextEndsEvenIfTheOperationDoesNot(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	never := make(chan struct{})
	defer close(never)
	started := make(chan struct{})
	result := make(chan error, 1)
	go func() {
		_, err := Abortable(ctx, func(context.Context) (int, error) {
			close(started)
			<-never
			return 1, nil
		})
		result <- err
	}()
	<-started
	cancel()
	if err := <-result; domain.Safe(err).Code != domain.Cancelled {
		t.Fatalf("err = %v", err)
	}
	ran := false
	if _, err := Abortable(ctx, func(context.Context) (int, error) { ran = true; return 0, nil }); domain.Safe(err).Code != domain.Cancelled || ran {
		t.Fatalf("an ended context started the operation: %v", err)
	}
	value, err := Abortable(context.Background(), func(context.Context) (string, error) { return "done", nil })
	if err != nil || value != "done" {
		t.Fatalf("value = %q, %v", value, err)
	}
}

// cancelledLate is a context whose caller has cancelled but whose Done channel the transport has not seen
// close yet: the moment a cancellation and the operation's own end race.
type cancelledLate struct{ context.Context }

func (cancelledLate) Err() error { return context.Canceled }

// An operation that ends after its caller cancelled answers the cancellation, whatever it returned: a body the
// cancellation cut short must not be read as a provider's malformed answer.
func TestAbortableAnswersACancellationThatCameBeforeTheOperationEnded(t *testing.T) {
	ctx := cancelledLate{context.Background()}
	_, err := Abortable[[]byte](ctx, func(context.Context) ([]byte, error) { return []byte(`{"version":`), nil })
	// The entry check sees the cancellation too; the operation's end must not hide it either.
	var failure *domain.Error
	if !errors.As(err, &failure) || failure.Code != domain.Cancelled {
		t.Fatalf("err = %v, want cancelled", err)
	}
	raw, readErr := readJSONAfterCancel(t)
	if readErr == nil || !errors.As(readErr, &failure) || failure.Code != domain.Cancelled {
		t.Fatalf("read %q, %v; want cancelled", raw, readErr)
	}
}

// readJSONAfterCancel reads a body cut short by a cancellation that came while the read ran.
func readJSONAfterCancel(t *testing.T) ([]byte, error) {
	t.Helper()
	ctx := &cancelling{Context: context.Background()}
	body := io.NopCloser(readerFunc(func(p []byte) (int, error) {
		ctx.cancelled = true
		return copy(p, `{"version":`), io.EOF
	}))
	_, raw, err := readJSON(ctx, body)
	return raw, err
}

// cancelling is a context its caller cancels during an operation, whose Done channel never closes in time.
type cancelling struct {
	context.Context
	cancelled bool
}

func (c *cancelling) Err() error {
	if c.cancelled {
		return context.Canceled
	}
	return nil
}

type readerFunc func(p []byte) (int, error)

func (f readerFunc) Read(p []byte) (int, error) { return f(p) }
