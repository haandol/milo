package bedrock_test

import (
	"bytes"
	"context"
	"errors"
	"io"
	"net/http"
	"strings"
	"sync"
	"sync/atomic"
	"testing"

	"github.com/aws/aws-sdk-go-v2/aws"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/runtime/gateway/bedrock"
)

func code(err error) domain.Code {
	var public *domain.Error
	if errors.As(err, &public) {
		return public.Code
	}
	return ""
}

// seen is one request that reached the fake AWS endpoints.
type seen struct {
	Method string
	URL    string
	Header http.Header
	Body   string
}

// fakeAWS answers Bedrock's inference profile and Responses endpoints in place of AWS.
type fakeAWS struct {
	mu       sync.Mutex
	requests []seen
	// profile answers GetInferenceProfile.
	profile func() (int, string)
	// responses answers a Responses request.
	responses func() *http.Response
}

func (f *fakeAWS) RoundTrip(r *http.Request) (*http.Response, error) {
	var body []byte
	if r.Body != nil {
		body, _ = io.ReadAll(r.Body)
	}
	f.mu.Lock()
	f.requests = append(f.requests, seen{Method: r.Method, URL: r.URL.String(), Header: r.Header.Clone(), Body: string(body)})
	f.mu.Unlock()
	if strings.HasPrefix(r.URL.Path, "/inference-profiles/") {
		status, text := f.profile()
		return &http.Response{
			StatusCode: status,
			Header:     http.Header{"Content-Type": {"application/json"}},
			Body:       io.NopCloser(strings.NewReader(text)),
			Request:    r,
		}, nil
	}
	response := f.responses()
	response.Request = r
	return response, nil
}

func (f *fakeAWS) seen() []seen {
	f.mu.Lock()
	defer f.mu.Unlock()
	return append([]seen(nil), f.requests...)
}

func profile(id, status string) func() (int, string) {
	return func() (int, string) {
		return 200, `{"inferenceProfileId":"` + id + `","inferenceProfileName":"fixture","inferenceProfileArn":"arn:aws:bedrock:ap-northeast-2:000000000000:inference-profile/` + id + `","status":"` + status + `","type":"SYSTEM_DEFINED","models":[]}`
	}
}

func jsonAnswer() *http.Response {
	return &http.Response{
		StatusCode: 200,
		Header:     http.Header{"Content-Type": {"application/json"}},
		Body:       io.NopCloser(strings.NewReader(`{"output":[]}`)),
	}
}

// credentials counts how often the runtime's identity is resolved.
type credentials struct{ calls atomic.Int64 }

func (c *credentials) Retrieve(context.Context) (aws.Credentials, error) {
	c.calls.Add(1)
	return aws.Credentials{
		AccessKeyID:     "fixture-access-key",
		SecretAccessKey: "fixture-secret",
		SessionToken:    "fixture-session",
		Source:          "fixture",
	}, nil
}

func TestSignsTheExactRegionalResponsesEndpointUsingFreshIAMCredentialsWithoutAnOpenAIKey(t *testing.T) {
	creds := &credentials{}
	redirects := false
	fake := &fakeAWS{
		profile: profile(bedrock.DefaultModel, "ACTIVE"),
		responses: func() *http.Response {
			if redirects {
				return &http.Response{
					StatusCode: http.StatusFound,
					Header:     http.Header{"Location": {"https://attacker.example/responses"}},
					Body:       io.NopCloser(strings.NewReader("")),
				}
			}
			return jsonAnswer()
		},
	}
	backend, err := bedrock.New(t.Context(), "ap-northeast-2", bedrock.DefaultModel, bedrock.Options{Credentials: creds, Transport: fake})
	if err != nil {
		t.Fatal(err)
	}
	if creds.calls.Load() != 0 {
		t.Fatal("credentials were resolved when the backend was made")
	}
	if err := backend.Probe(t.Context()); err != nil {
		t.Fatal(err)
	}
	requests := fake.seen()
	if len(requests) != 1 || requests[0].Method != http.MethodGet ||
		requests[0].URL != "https://bedrock.ap-northeast-2.amazonaws.com/inference-profiles/"+bedrock.DefaultModel {
		t.Fatalf("profile requests = %+v", requests)
	}
	before := creds.calls.Load()
	body := []byte(`{"model":"` + bedrock.DefaultModel + `","input":[]}`)
	response, err := backend.Respond(t.Context(), body)
	if err != nil {
		t.Fatal(err)
	}
	response.Body.Close()
	if creds.calls.Load() <= before {
		t.Fatal("the request was not signed with freshly resolved credentials")
	}
	requests = fake.seen()
	if len(requests) != 2 {
		t.Fatalf("requests = %d", len(requests))
	}
	signed := requests[1]
	if signed.Method != http.MethodPost || signed.URL != "https://bedrock-runtime.ap-northeast-2.amazonaws.com/openai/v1/responses" {
		t.Fatalf("request = %s %s", signed.Method, signed.URL)
	}
	if !strings.HasPrefix(signed.Header.Get("Authorization"), "AWS4-HMAC-SHA256 ") {
		t.Fatalf("authorization = %q", signed.Header.Get("Authorization"))
	}
	if got := signed.Header.Get("X-Amz-Security-Token"); got != "fixture-session" {
		t.Fatalf("security token = %q", got)
	}
	if signed.Body != string(body) {
		t.Fatalf("body = %q", signed.Body)
	}
	// A redirect is never followed.
	redirects = true
	if response, err := backend.Respond(t.Context(), body); err == nil {
		response.Body.Close()
		t.Fatal("a redirect was answered")
	}
	if len(fake.seen()) != 3 {
		t.Fatalf("requests = %d", len(fake.seen()))
	}
}

func TestTakesTheInstallationsOpenAIProfileAndRejectsAnyOtherModelAndANonactiveProfileWithoutAFallback(t *testing.T) {
	creds := &credentials{}
	for _, accepted := range []struct{ region, model string }{
		{"ap-northeast-2", "us.openai.gpt-6.2"},
		{"ap-southeast-2", "apac.openai.gpt-6.2"},
		{"us-gov-west-1", "us-gov.openai.gpt-6.2"},
	} {
		backend, err := bedrock.New(t.Context(), accepted.region, accepted.model, bedrock.Options{Credentials: creds})
		if err != nil || backend.Model() != accepted.model {
			t.Fatalf("%s in %s: %v", accepted.model, accepted.region, err)
		}
	}
	for _, rejected := range []string{"openai.gpt-6.2", "another-model", "global.anthropic.claude"} {
		if _, err := bedrock.New(t.Context(), "ap-northeast-2", rejected, bedrock.Options{Credentials: creds}); code(err) != domain.NotReady {
			t.Fatalf("%s: %v", rejected, err)
		}
	}
	fake := &fakeAWS{profile: profile(bedrock.DefaultModel, "INACTIVE"), responses: jsonAnswer}
	backend, err := bedrock.New(t.Context(), "ap-northeast-2", bedrock.DefaultModel, bedrock.Options{Credentials: creds, Transport: fake})
	if err != nil {
		t.Fatal(err)
	}
	if err := backend.Probe(t.Context()); code(err) != domain.ToolUnavailable {
		t.Fatalf("an inactive profile: %v", err)
	}
}

func TestResolvesTheInferenceProfileInOneAttempt(t *testing.T) {
	fake := &fakeAWS{
		profile:   func() (int, string) { return http.StatusServiceUnavailable, `{"message":"unavailable"}` },
		responses: jsonAnswer,
	}
	backend, err := bedrock.New(t.Context(), "ap-northeast-2", bedrock.DefaultModel, bedrock.Options{Credentials: &credentials{}, Transport: fake})
	if err != nil {
		t.Fatal(err)
	}
	if err := backend.Probe(t.Context()); code(err) != domain.ToolUnavailable {
		t.Fatalf("an unavailable profile: %v", err)
	}
	if got := len(fake.seen()); got != 1 {
		t.Fatalf("profile attempts = %d", got)
	}
}

func TestRefusesToSignOnceTheRequestIsCancelled(t *testing.T) {
	creds := &credentials{}
	fake := &fakeAWS{profile: profile(bedrock.DefaultModel, "ACTIVE"), responses: jsonAnswer}
	backend, err := bedrock.New(t.Context(), "ap-northeast-2", bedrock.DefaultModel, bedrock.Options{Credentials: creds, Transport: fake})
	if err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithCancel(t.Context())
	cancel()
	if _, err := backend.Respond(ctx, bytes.Repeat([]byte("x"), 4)); !errors.Is(err, context.Canceled) {
		t.Fatalf("a cancelled request: %v", err)
	}
	if creds.calls.Load() != 0 || len(fake.seen()) != 0 {
		t.Fatal("a cancelled request was signed or sent")
	}
}
