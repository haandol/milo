package gateway_test

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"reflect"
	"strings"
	"sync"
	"testing"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/runtime/gateway"
)

// request is a Codex request: the conversation so far, with an earlier round's reasoning item sent back.
const request = `{"model":"fixture-model","instructions":"You are Codex.","input":[` +
	`{"type":"message","role":"developer","content":[{"type":"input_text","text":"Follow AGENTS.md."}]},` +
	`{"type":"message","role":"user","content":[{"type":"input_text","text":"Fix the guide."}]},` +
	`{"type":"reasoning","summary":[{"type":"summary_text","text":"hidden plan"}],"encrypted_content":"opaque-reasoning"},` +
	`{"type":"function_call","call_id":"call-1","name":"shell","arguments":"{\"command\":[\"cat\",\"guide.md\"]}"},` +
	`{"type":"function_call_output","call_id":"call-1","output":"Teh guide"}],` +
	`"tools":[{"type":"function","name":"shell"}],"stream":true}`

const completed = `{"type":"response.completed","response":{"id":"resp-1","model":"fixture-model","status":"completed","output":[` +
	`{"type":"reasoning","summary":[{"type":"summary_text","text":"hidden plan"}],"content":[]},` +
	`{"type":"message","role":"assistant","content":[{"type":"output_text","text":"<think>more hidden plan</think>I will fix the typo."}]},` +
	`{"type":"function_call","call_id":"call-2","name":"apply_patch","arguments":"{\"patch\":\"...\"}"}],` +
	`"usage":{"input_tokens":120,"output_tokens":30,"total_tokens":150}}}`

const events = "event: response.created\r\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp-1\"}}\r\n\r\n" +
	"event: response.output_text.delta\r\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"I will\"}\r\n\r\n" +
	"event: response.completed\r\ndata: " + completed + "\r\n\r\n"

// pieces is a body that answers the text in reads of at most size bytes.
type pieces struct {
	data []byte
	size int
}

func (p *pieces) Read(buffer []byte) (int, error) {
	if len(p.data) == 0 {
		return 0, io.EOF
	}
	n := copy(buffer, p.data[:min(p.size, len(p.data))])
	p.data = p.data[n:]
	return n, nil
}

// backend is a model backend whose answers the test chooses.
type backend struct {
	probe   func(ctx context.Context) error
	respond func(ctx context.Context, body []byte) (*http.Response, error)
}

func (b backend) Probe(ctx context.Context) error { return b.probe(ctx) }

func (b backend) Respond(ctx context.Context, body []byte) (*http.Response, error) {
	return b.respond(ctx, body)
}

func start(t *testing.T, model string, b gateway.Backend) *gateway.Gateway {
	t.Helper()
	g, err := gateway.Start(t.Context(), model, b)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := g.Close(); err != nil {
			t.Error(err)
		}
	})
	return g
}

func post(t *testing.T, url, body string, headers map[string]string) (int, string) {
	t.Helper()
	req, err := http.NewRequestWithContext(t.Context(), http.MethodPost, url, strings.NewReader(body))
	if err != nil {
		t.Fatal(err)
	}
	req.Header.Set("Content-Type", "application/json")
	for name, value := range headers {
		req.Header.Set(name, value)
	}
	res, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	defer res.Body.Close()
	data, err := io.ReadAll(res.Body)
	if err != nil {
		t.Fatal(err)
	}
	return res.StatusCode, string(data)
}

func encode(t *testing.T, value any) string {
	t.Helper()
	raw, err := json.Marshal(value)
	if err != nil {
		t.Fatal(err)
	}
	return string(raw)
}

func code(err error) domain.Code {
	var public *domain.Error
	if errors.As(err, &public) {
		return public.Code
	}
	return ""
}

// upstream is a local OpenAI Responses endpoint that records what reaches it.
type upstream struct {
	mu       sync.Mutex
	requests []upstreamRequest
	origin   string
}

type upstreamRequest struct {
	Path          string
	Authorization string
	Body          any
}

func (u *upstream) recorded() []upstreamRequest {
	u.mu.Lock()
	defer u.mu.Unlock()
	return append([]upstreamRequest(nil), u.requests...)
}

func newUpstream(t *testing.T) *upstream {
	t.Helper()
	u := &upstream{}
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		body, _ := io.ReadAll(r.Body)
		switch r.URL.Path {
		case "/v1/models/fixture-model":
			u.mu.Lock()
			u.requests = append(u.requests, upstreamRequest{Path: r.URL.Path, Authorization: r.Header.Get("Authorization")})
			u.mu.Unlock()
			w.Header().Set("Content-Type", "application/json")
			_, _ = w.Write([]byte(`{"id":"fixture-model"}`))
		case "/v1/responses":
			var decoded any
			if err := json.Unmarshal(body, &decoded); err != nil {
				t.Errorf("forwarded body is not JSON: %v", err)
			}
			u.mu.Lock()
			u.requests = append(u.requests, upstreamRequest{Path: r.URL.Path, Authorization: r.Header.Get("Authorization"), Body: decoded})
			u.mu.Unlock()
			w.Header().Set("Content-Type", "application/json")
			_, _ = w.Write([]byte(`{"id":"fixture-response"}`))
		default:
			w.WriteHeader(http.StatusNotFound)
		}
	}))
	t.Cleanup(server.Close)
	u.origin = server.URL
	return u
}

func TestRecordsTheCallsItForwardsWithoutChangingWhatTheCallerReceives(t *testing.T) {
	g := start(t, "fixture-model", backend{
		probe: func(context.Context) error { return nil },
		respond: func(context.Context, []byte) (*http.Response, error) {
			return &http.Response{
				StatusCode: http.StatusOK,
				Header:     http.Header{"Content-Type": {"text/event-stream"}},
				Body:       io.NopCloser(&pieces{data: []byte(events), size: 11}),
			}, nil
		},
	})
	status, answer := post(t, g.BaseURL()+"/responses", request, nil)
	if status != http.StatusOK {
		t.Fatalf("status = %d", status)
	}
	if answer != events {
		t.Fatalf("the caller received %q", answer)
	}
	var other map[string]any
	if err := json.Unmarshal([]byte(request), &other); err != nil {
		t.Fatal(err)
	}
	other["model"] = "other"
	if status, _ := post(t, g.BaseURL()+"/responses", encode(t, other), nil); status != http.StatusBadGateway {
		t.Fatalf("another model: status = %d", status)
	}
	calls := g.Calls()
	// A request the gateway refuses before forwarding is not a model call.
	if len(calls) != 1 {
		t.Fatalf("calls = %d", len(calls))
	}
	call := calls[0]
	if call.Model != "fixture-model" || call.InputTokens == nil || *call.InputTokens != 120 ||
		call.OutputTokens == nil || *call.OutputTokens != 30 || call.Failed {
		t.Fatalf("call = %+v", call)
	}
	if strings.Contains(encode(t, calls), "hidden plan") {
		t.Fatal("the recorded calls keep reasoning")
	}
}

func TestHoldsTheKeyOnlyAtTheLoopbackResponsesBrokerAndRejectsOtherModelsOrRoutes(t *testing.T) {
	u := newUpstream(t)
	g := start(t, "fixture-model", gateway.NewResponsesKeyBackend(gateway.ResponsesKeyOptions{
		Model:              "fixture-model",
		LoadKey:            func(context.Context) (string, error) { return "gateway-only-key", nil },
		Endpoint:           u.origin + "/v1/",
		AllowLocalTestURLs: true,
	}))
	call := func(path, body string) int {
		status, _ := post(t, g.BaseURL()+path, body, map[string]string{"Authorization": "Bearer attacker-header"})
		return status
	}
	if status := call("/responses", `{"model":"other","input":[],"tools":[]}`); status != http.StatusBadGateway {
		t.Fatalf("another model: status = %d", status)
	}
	if status := call("/files", `{"model":"fixture-model"}`); status != http.StatusForbidden {
		t.Fatalf("another route: status = %d", status)
	}
	if status := call("/responses", `{"model":"fixture-model","input":[],"tools":[{"type":"web_search"}]}`); status != http.StatusBadGateway {
		t.Fatalf("a hosted tool: status = %d", status)
	}
	if status := call("/responses", `{"model":"fixture-model","input":[],"tools":[],"store":true}`); status != http.StatusOK {
		t.Fatalf("a stored request: status = %d", status)
	}
	want := []upstreamRequest{{
		Path:          "/v1/responses",
		Authorization: "Bearer gateway-only-key",
		Body:          map[string]any{"model": "fixture-model", "input": []any{}, "tools": []any{}, "store": false},
	}}
	if got := u.recorded(); !reflect.DeepEqual(got, want) {
		t.Fatalf("upstream received %+v", got)
	}
}

func TestRefusesAHostedToolWhereverARequestDeclaresIt(t *testing.T) {
	u := newUpstream(t)
	g := start(t, "fixture-model", gateway.NewResponsesKeyBackend(gateway.ResponsesKeyOptions{
		Model:              "fixture-model",
		LoadKey:            func(context.Context) (string, error) { return "gateway-only-key", nil },
		Endpoint:           u.origin + "/v1/",
		AllowLocalTestURLs: true,
	}))
	call := func(body string) int {
		status, _ := post(t, g.BaseURL()+"/responses", body, nil)
		return status
	}
	for name, body := range map[string]string{
		"tool search":               `{"model":"fixture-model","input":[],"tools":[{"type":"tool_search"}]}`,
		"in a namespace":            `{"model":"fixture-model","input":[],"tools":[{"type":"namespace","name":"n","tools":[{"type":"web_search"}]}]}`,
		"in additional tools":       `{"model":"fixture-model","input":[{"type":"additional_tools","role":"developer","tools":[{"type":"function","name":"f"},{"type":"web_search"}]}]}`,
		"in an input namespace":     `{"model":"fixture-model","input":[{"type":"additional_tools","tools":[{"type":"namespace","name":"n","tools":[{"type":"mcp"}]}]}]}`,
		"in a tool search output":   `{"model":"fixture-model","input":[{"type":"tool_search_output","tools":[{"type":"code_interpreter"}]}]}`,
		"a tool without a type":     `{"model":"fixture-model","input":[{"type":"additional_tools","tools":[{"name":"f"}]}]}`,
		"input tools not in a list": `{"model":"fixture-model","input":[{"type":"additional_tools","tools":{"type":"function"}}]}`,
	} {
		if status := call(body); status != http.StatusBadGateway {
			t.Errorf("%s: status = %d", name, status)
		}
	}
	if got := u.recorded(); len(got) != 0 {
		t.Fatalf("upstream received %+v", got)
	}
	// Tools that act only through the caller pass at each of those places.
	if status := call(`{"model":"fixture-model","input":[{"type":"additional_tools","tools":[{"type":"custom","name":"c"},{"type":"namespace","name":"n","tools":[{"type":"function","name":"f"}]}]}],"tools":[{"type":"function","name":"g"}]}`); status != http.StatusOK {
		t.Fatalf("own tools: status = %d", status)
	}
}

func TestRecordsTheRoundsModelCallsByTheGatewayWithoutItsKey(t *testing.T) {
	u := newUpstream(t)
	g := start(t, "fixture-model", gateway.NewResponsesKeyBackend(gateway.ResponsesKeyOptions{
		Model:              "fixture-model",
		LoadKey:            func(context.Context) (string, error) { return "fixture-private-key", nil },
		Endpoint:           u.origin + "/v1/",
		AllowLocalTestURLs: true,
	}))
	body := `{"model":"fixture-model","input":[{"type":"message","role":"user","content":[{"type":"input_text","text":"Fix the guide."}]}],"tools":[]}`
	if status, _ := post(t, g.BaseURL()+"/responses", body, nil); status != http.StatusOK {
		t.Fatalf("status = %d", status)
	}
	calls := g.Calls()
	if len(calls) != 1 {
		t.Fatalf("calls = %d", len(calls))
	}
	call := calls[0]
	if call.Model != "fixture-model" || call.Failed {
		t.Fatalf("call = %+v", call)
	}
	// The gateway records the message's metadata, its length, and never its text.
	if got := encode(t, call.Input); got != `[{"role":"user","parts":[{"type":"text","length":14}]}]` {
		t.Fatalf("input = %s", got)
	}
	if got := encode(t, call.Output); got != `[]` {
		t.Fatalf("output = %s", got)
	}
	if text := encode(t, calls); strings.Contains(text, "fixture-private-key") || strings.Contains(text, "Fix the guide") {
		t.Fatal("the recorded calls keep the model key or the request's text")
	}
}

func TestProbesTheModelIdentityWithTheKeyAtTheConfiguredEndpoint(t *testing.T) {
	u := newUpstream(t)
	loads := 0
	b := gateway.NewResponsesKeyBackend(gateway.ResponsesKeyOptions{
		Model: "fixture-model",
		LoadKey: func(context.Context) (string, error) {
			loads++
			return "fixture-private-key", nil
		},
		Endpoint:           u.origin + "/v1/",
		AllowLocalTestURLs: true,
	})
	if loads != 0 {
		t.Fatal("the key was read before the probe")
	}
	if err := gateway.ProbeModel(t.Context(), b); err != nil {
		t.Fatal(err)
	}
	if loads != 1 {
		t.Fatalf("key reads = %d", loads)
	}
	got := u.recorded()
	if len(got) != 1 || got[0].Authorization != "Bearer fixture-private-key" || got[0].Path != "/v1/models/fixture-model" {
		t.Fatalf("upstream received %+v", got)
	}
}

// A model name that encodeURIComponent refuses — one holding a lone surrogate — names no model the endpoint
// can describe: the probe finds the model unavailable without a request.
func TestAModelNameWithALoneSurrogateIsUnavailableWithoutARequest(t *testing.T) {
	u := newUpstream(t)
	b := gateway.NewResponsesKeyBackend(gateway.ResponsesKeyOptions{
		Model:              "fixture-\xed\xa0\x80model",
		LoadKey:            func(context.Context) (string, error) { return "fixture-private-key", nil },
		Endpoint:           u.origin + "/v1/",
		AllowLocalTestURLs: true,
	})
	if err := b.Probe(t.Context()); code(err) != domain.ToolUnavailable {
		t.Fatal(err)
	}
	if got := u.recorded(); len(got) != 0 {
		t.Fatalf("upstream received %+v", got)
	}
}

func TestRefusesAnEndpointOtherThanOpenAIUnlessLocalTestURLsAreAllowed(t *testing.T) {
	key := func(context.Context) (string, error) { return "fixture-private-key", nil }
	for _, endpoint := range []string{
		"http://127.0.0.1:1/v1/",
		"https://api.openai.com/v1",
		"https://api.openai.com/v1/?debug=1",
		"https://user:secret@api.openai.com/v1/",
		"https://api.openai.com.attacker.example/v1/",
	} {
		b := gateway.NewResponsesKeyBackend(gateway.ResponsesKeyOptions{Model: "fixture-model", LoadKey: key, Endpoint: endpoint})
		if err := b.Probe(t.Context()); code(err) != domain.InvalidInput {
			t.Fatalf("%s: %v", endpoint, err)
		}
	}
	b := gateway.NewResponsesKeyBackend(gateway.ResponsesKeyOptions{
		Model:   "fixture-model",
		LoadKey: func(context.Context) (string, error) { return "multi\nline", nil },
	})
	if err := b.Probe(t.Context()); code(err) != domain.NotReady {
		t.Fatalf("a key across lines: %v", err)
	}
}

func TestRefusesRequestsOnceItsContextEnds(t *testing.T) {
	ctx, cancel := context.WithCancel(t.Context())
	forwarded := 0
	g, err := gateway.Start(ctx, "fixture-model", backend{
		probe: func(context.Context) error { return nil },
		respond: func(context.Context, []byte) (*http.Response, error) {
			forwarded++
			return &http.Response{StatusCode: 200, Header: http.Header{"Content-Type": {"application/json"}}, Body: io.NopCloser(bytes.NewReader([]byte("{}")))}, nil
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	defer g.Close()
	cancel()
	if status, _ := post(t, g.BaseURL()+"/responses", `{"model":"fixture-model","input":[]}`, nil); status != http.StatusForbidden {
		t.Fatalf("status = %d", status)
	}
	if forwarded != 0 {
		t.Fatal("a request was forwarded after the gateway's context ended")
	}
}

// failing is an answer body that breaks off after its first bytes.
type failing struct{ sent bool }

func (f *failing) Read(buffer []byte) (int, error) {
	if f.sent {
		return 0, errors.New("stream broke")
	}
	f.sent = true
	return copy(buffer, events[:120]), nil
}

func TestBreaksOffAnAnswerThatFailsMidwayAndRecordsTheCallAsFailed(t *testing.T) {
	g := start(t, "fixture-model", backend{
		probe: func(context.Context) error { return nil },
		respond: func(context.Context, []byte) (*http.Response, error) {
			return &http.Response{
				StatusCode: http.StatusOK,
				Header:     http.Header{"Content-Type": {"text/event-stream"}},
				Body:       io.NopCloser(&failing{}),
			}, nil
		},
	})
	req, err := http.NewRequestWithContext(t.Context(), http.MethodPost, g.BaseURL()+"/responses", strings.NewReader(request))
	if err != nil {
		t.Fatal(err)
	}
	res, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	defer res.Body.Close()
	if _, err := io.ReadAll(res.Body); err == nil {
		t.Fatal("a broken answer reached the caller as complete")
	}
	calls := g.Calls()
	if len(calls) != 1 || !calls[0].Failed {
		t.Fatalf("calls = %+v", calls)
	}
}

// A work's model calls stop at its token limit: once the calls the gateway forwarded reported that many input
// and output tokens, the gateway says so once and forwards no later call.
func TestRefusesCallsOnceTheWorksCallsReportedItsTokenLimit(t *testing.T) {
	t.Parallel()
	var mu sync.Mutex
	forwarded, exhausted := 0, 0
	g := start(t, "fixture-model", backend{
		probe: func(context.Context) error { return nil },
		respond: func(context.Context, []byte) (*http.Response, error) {
			mu.Lock()
			forwarded++
			mu.Unlock()
			return &http.Response{StatusCode: http.StatusOK, Header: http.Header{"Content-Type": {"text/event-stream"}},
				Body: io.NopCloser(&pieces{data: []byte(events), size: 64})}, nil
		},
	})
	g.LimitTokens(300, func() {
		mu.Lock()
		exhausted++
		mu.Unlock()
	})
	for call := 1; call <= 2; call++ {
		if status, _ := post(t, g.BaseURL()+"/responses", request, nil); status != http.StatusOK {
			t.Fatalf("call %d below the limit: status = %d", call, status)
		}
	}
	if status, _ := post(t, g.BaseURL()+"/responses", request, nil); status != http.StatusForbidden {
		t.Fatalf("the call after the limit: status = %d", status)
	}
	mu.Lock()
	defer mu.Unlock()
	if forwarded != 2 || exhausted != 1 {
		t.Fatalf("forwarded %d calls and reported the limit %d times, want 2 and 1", forwarded, exhausted)
	}
	if input, output := g.Tokens(); input != 240 || output != 60 {
		t.Fatalf("tokens %d in, %d out, want 240 and 60", input, output)
	}
}
