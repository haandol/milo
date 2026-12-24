package gateway

import (
	"context"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"net/url"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"
)

const (
	retryRequest = `{"model":"fixture-model","input":[{"type":"message","role":"user","content":[{"type":"input_text","text":"Fix the guide."}]}],"stream":true}`
	retryEvents  = "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp-1\"}}\n\n" +
		"event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp-1\",\"status\":\"completed\",\"output\":[]," +
		"\"usage\":{\"input_tokens\":12,\"output_tokens\":3}}}\n\n"
)

// fakeClock is a clock that moves only when the gateway waits, recording every wait.
type fakeClock struct {
	mu    sync.Mutex
	now   time.Time
	waits []time.Duration
}

func (c *fakeClock) Now() time.Time {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.now
}

func (c *fakeClock) wait(ctx context.Context, d time.Duration) error {
	if err := ctx.Err(); err != nil {
		return err
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	c.waits = append(c.waits, d)
	c.now = c.now.Add(d)
	return nil
}

func (c *fakeClock) recorded() []time.Duration {
	c.mu.Lock()
	defer c.mu.Unlock()
	return append([]time.Duration(nil), c.waits...)
}

// policy is the gateway's own retry budget on clock, without randomness.
func policy(clock *fakeClock) retryPolicy {
	p := defaultRetry
	p.now = clock.Now
	p.wait = clock.wait
	p.jitter = func(time.Duration) time.Duration { return 0 }
	return p
}

// body is an answer body that records whether it was closed.
type body struct {
	io.Reader
	closed atomic.Bool
}

func (b *body) Close() error {
	b.closed.Store(true)
	return nil
}

// scripted is a backend that answers each attempt with the next of its answers, repeating the last.
type scripted struct {
	mu      sync.Mutex
	answers []func() (*http.Response, error)
	bodies  []*body
	sent    []string
}

func (s *scripted) Probe(context.Context) error { return nil }

func (s *scripted) Respond(_ context.Context, request []byte) (*http.Response, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	answer := s.answers[min(len(s.sent), len(s.answers)-1)]
	s.sent = append(s.sent, string(request))
	response, err := answer()
	if response != nil {
		b := &body{Reader: response.Body}
		response.Body = b
		s.bodies = append(s.bodies, b)
	}
	return response, err
}

func (s *scripted) attempts() int {
	s.mu.Lock()
	defer s.mu.Unlock()
	return len(s.sent)
}

func refusal(status int, header http.Header) func() (*http.Response, error) {
	return func() (*http.Response, error) {
		if header == nil {
			header = http.Header{}
		}
		header.Set("Content-Type", "application/json")
		return &http.Response{StatusCode: status, Header: header, Body: io.NopCloser(strings.NewReader(`{"message":"provider detail"}`))}, nil
	}
}

func stream() (*http.Response, error) {
	return &http.Response{
		StatusCode: http.StatusOK,
		Header:     http.Header{"Content-Type": {"text/event-stream"}},
		Body:       io.NopCloser(strings.NewReader(retryEvents)),
	}, nil
}

func startWith(t *testing.T, b Backend, p retryPolicy) *Gateway {
	t.Helper()
	g, err := start(t.Context(), "fixture-model", b, p)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = g.Close() })
	return g
}

func send(t *testing.T, ctx context.Context, g *Gateway) (int, string, error) {
	t.Helper()
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, g.BaseURL()+"/responses", strings.NewReader(retryRequest))
	if err != nil {
		return 0, "", err
	}
	res, err := http.DefaultClient.Do(req)
	if err != nil {
		return 0, "", err
	}
	defer res.Body.Close()
	data, err := io.ReadAll(res.Body)
	return res.StatusCode, string(data), err
}

func TestRetriesAThrottledRequestAndForwardsTheStreamThatFollows(t *testing.T) {
	clock := &fakeClock{now: time.Unix(1_800_000_000, 0)}
	b := &scripted{answers: []func() (*http.Response, error){refusal(http.StatusTooManyRequests, nil), stream}}
	g := startWith(t, b, policy(clock))
	status, answer, err := send(t, t.Context(), g)
	if err != nil || status != http.StatusOK || answer != retryEvents {
		t.Fatalf("status = %d, answer = %q, err = %v", status, answer, err)
	}
	if b.attempts() != 2 || b.sent[0] != b.sent[1] {
		t.Fatalf("attempts = %q", b.sent)
	}
	if !b.bodies[0].closed.Load() {
		t.Fatal("the refused answer was left open")
	}
	if strings.Contains(answer, "provider detail") {
		t.Fatal("the refused answer reached the caller")
	}
	if waits := clock.recorded(); len(waits) != 1 || waits[0] <= 0 {
		t.Fatalf("waits = %v", waits)
	}
	// Codex made one request, so the gateway records one successful call.
	calls := g.Calls()
	if len(calls) != 1 || calls[0].Failed || calls[0].InputTokens == nil || *calls[0].InputTokens != 12 {
		t.Fatalf("calls = %+v", calls)
	}
}

func TestRetriesEachTransientRefusalAndATransportFailureBeforeAnAnswer(t *testing.T) {
	for _, first := range []func() (*http.Response, error){
		refusal(http.StatusInternalServerError, nil),
		refusal(http.StatusBadGateway, nil),
		refusal(http.StatusServiceUnavailable, nil),
		refusal(http.StatusGatewayTimeout, nil),
		func() (*http.Response, error) {
			return nil, &url.Error{Op: "Post", URL: "https://provider.example/responses", Err: io.ErrUnexpectedEOF}
		},
	} {
		clock := &fakeClock{now: time.Unix(1_800_000_000, 0)}
		b := &scripted{answers: []func() (*http.Response, error){first, stream}}
		g := startWith(t, b, policy(clock))
		if status, answer, err := send(t, t.Context(), g); err != nil || status != http.StatusOK || answer != retryEvents {
			t.Fatalf("status = %d, answer = %q, err = %v", status, answer, err)
		}
		if b.attempts() != 2 {
			t.Fatalf("attempts = %d", b.attempts())
		}
	}
}

func TestWaitsAsLongAsTheProviderAsksWithinTheLongestWait(t *testing.T) {
	start := time.Unix(1_800_000_000, 0)
	for _, c := range []struct {
		name   string
		header string
		want   time.Duration
	}{
		{"seconds", "7", 7 * time.Second},
		{"an HTTP date", start.Add(9 * time.Second).UTC().Format(http.TimeFormat), 9 * time.Second},
		{"past the longest wait", "3600", retryMaxWait},
	} {
		clock := &fakeClock{now: start}
		b := &scripted{answers: []func() (*http.Response, error){
			refusal(http.StatusTooManyRequests, http.Header{"Retry-After": {c.header}}), stream,
		}}
		g := startWith(t, b, policy(clock))
		if status, _, err := send(t, t.Context(), g); err != nil || status != http.StatusOK {
			t.Fatalf("%s: status = %d, err = %v", c.name, status, err)
		}
		if waits := clock.recorded(); len(waits) != 1 || waits[0] != c.want {
			t.Fatalf("%s: waits = %v", c.name, waits)
		}
	}
}

func TestRefusesTheCallerOnceTheRetryBudgetIsSpent(t *testing.T) {
	for _, c := range []struct {
		name    string
		refused func() (*http.Response, error)
	}{
		{"by attempts", refusal(http.StatusServiceUnavailable, nil)},
		{"by time", refusal(http.StatusTooManyRequests, http.Header{"Retry-After": {"3600"}})},
	} {
		clock := &fakeClock{now: time.Unix(1_800_000_000, 0)}
		b := &scripted{answers: []func() (*http.Response, error){c.refused}}
		p := policy(clock)
		g := startWith(t, b, p)
		status, answer, err := send(t, t.Context(), g)
		if err != nil || status != http.StatusBadGateway || strings.Contains(answer, "provider detail") {
			t.Fatalf("%s: status = %d, answer = %q, err = %v", c.name, status, answer, err)
		}
		if b.attempts() < 2 || b.attempts() > retryAttempts {
			t.Fatalf("%s: attempts = %d", c.name, b.attempts())
		}
		var waited time.Duration
		for _, wait := range clock.recorded() {
			if wait > retryMaxWait {
				t.Fatalf("%s: a wait of %v", c.name, wait)
			}
			waited += wait
		}
		if waited > retryBudget {
			t.Fatalf("%s: waited %v", c.name, waited)
		}
		for index, b := range b.bodies {
			if !b.closed.Load() {
				t.Fatalf("%s: refusal %d was left open", c.name, index)
			}
		}
		if calls := g.Calls(); len(calls) != 1 || !calls[0].Failed {
			t.Fatalf("%s: calls = %+v", c.name, calls)
		}
	}
}

func TestNeverRetriesAnAnswerThatIsNotATransientRefusal(t *testing.T) {
	broken := func() (*http.Response, error) {
		return &http.Response{
			StatusCode: http.StatusOK,
			Header:     http.Header{"Content-Type": {"text/event-stream"}},
			Body:       io.NopCloser(io.MultiReader(strings.NewReader(retryEvents[:40]), errorReader{})),
		}, nil
	}
	for _, c := range []struct {
		name   string
		answer func() (*http.Response, error)
		status int
	}{
		{"a bad request", refusal(http.StatusBadRequest, nil), http.StatusBadGateway},
		{"a forbidden request", refusal(http.StatusForbidden, nil), http.StatusBadGateway},
		{"a redirect", refusal(http.StatusTemporaryRedirect, nil), http.StatusBadGateway},
		{"a refused redirect", func() (*http.Response, error) {
			response, _ := refusal(http.StatusFound, nil)()
			return response, &url.Error{Op: "Post", URL: "https://attacker.example/", Err: errors.New("redirect refused")}
		}, http.StatusBadGateway},
		{"a credential failure", func() (*http.Response, error) {
			return nil, errors.New("resolve the runtime's AWS credentials")
		}, http.StatusBadGateway},
		{"an answer of another kind", func() (*http.Response, error) {
			return &http.Response{StatusCode: http.StatusOK, Header: http.Header{"Content-Type": {"text/html"}}, Body: io.NopCloser(strings.NewReader("<html>"))}, nil
		}, http.StatusBadGateway},
		{"a stream that breaks off", broken, http.StatusOK},
	} {
		clock := &fakeClock{now: time.Unix(1_800_000_000, 0)}
		b := &scripted{answers: []func() (*http.Response, error){c.answer, stream}}
		g := startWith(t, b, policy(clock))
		status, _, _ := send(t, t.Context(), g)
		if status != c.status || b.attempts() != 1 || len(clock.recorded()) != 0 {
			t.Fatalf("%s: status = %d, attempts = %d, waits = %v", c.name, status, b.attempts(), clock.recorded())
		}
		if calls := g.Calls(); len(calls) != 1 || !calls[0].Failed {
			t.Fatalf("%s: calls = %+v", c.name, calls)
		}
	}
}

type errorReader struct{}

func (errorReader) Read([]byte) (int, error) { return 0, errors.New("stream broke") }

func TestStopsWaitingToRetryWhenTheCallerGoesAway(t *testing.T) {
	waiting := make(chan struct{})
	stopped := make(chan error, 1)
	p := defaultRetry
	p.wait = func(ctx context.Context, d time.Duration) error {
		close(waiting)
		<-ctx.Done()
		stopped <- ctx.Err()
		return ctx.Err()
	}
	b := &scripted{answers: []func() (*http.Response, error){refusal(http.StatusTooManyRequests, nil), stream}}
	g := startWith(t, b, p)
	ctx, cancel := context.WithCancel(t.Context())
	sent := make(chan error, 1)
	go func() {
		_, _, err := send(t, ctx, g)
		sent <- err
	}()
	select {
	case <-waiting:
	case err := <-sent:
		t.Fatalf("the request ended without a wait: %v", err)
	}
	cancel()
	if err := <-stopped; !errors.Is(err, context.Canceled) {
		t.Fatalf("the wait ended with %v", err)
	}
	if err := <-sent; err == nil {
		t.Fatal("the cancelled request was answered")
	}
	if err := g.Close(); err != nil {
		t.Fatal(err)
	}
	if b.attempts() != 1 {
		t.Fatalf("attempts = %d", b.attempts())
	}
	if calls := g.Calls(); len(calls) != 1 || !calls[0].Failed {
		t.Fatalf("calls = %+v", calls)
	}
}

func TestStopsWaitingToRetryWhenTheGatewayCloses(t *testing.T) {
	waiting := make(chan struct{})
	p := defaultRetry
	p.wait = func(ctx context.Context, d time.Duration) error {
		close(waiting)
		<-ctx.Done()
		return ctx.Err()
	}
	b := &scripted{answers: []func() (*http.Response, error){refusal(http.StatusServiceUnavailable, nil), stream}}
	g := startWith(t, b, p)
	sent := make(chan struct{})
	go func() {
		_, _, _ = send(t, t.Context(), g)
		close(sent)
	}()
	select {
	case <-waiting:
	case <-sent:
		t.Fatal("the request ended without a wait")
	}
	// Close cancels the waiting request and returns only once its handler has ended.
	if err := g.Close(); err != nil {
		t.Fatal(err)
	}
	if b.attempts() != 1 {
		t.Fatalf("attempts = %d", b.attempts())
	}
}

func TestTheWaitBetweenAttemptsEndsWithItsContext(t *testing.T) {
	ctx, cancel := context.WithCancel(t.Context())
	cancel()
	if err := sleep(ctx, time.Hour); !errors.Is(err, context.Canceled) {
		t.Fatalf("err = %v", err)
	}
	if err := sleep(t.Context(), 0); err != nil {
		t.Fatalf("err = %v", err)
	}
}

func TestTheWaitsGrowAndStayWithinTheLongestWait(t *testing.T) {
	for _, jitter := range []func(time.Duration) time.Duration{
		func(time.Duration) time.Duration { return 0 },
		func(d time.Duration) time.Duration { return d },
		defaultRetry.jitter,
	} {
		p := defaultRetry
		p.jitter = jitter
		previous := time.Duration(0)
		for attempt := 1; attempt <= 40; attempt++ {
			delay := p.delay(attempt, 0)
			if delay <= 0 || delay > retryMaxWait {
				t.Fatalf("attempt %d waits %v", attempt, delay)
			}
			if attempt <= 4 && delay < previous/2 {
				t.Fatalf("attempt %d waits %v after %v", attempt, delay, previous)
			}
			previous = delay
		}
	}
}

func TestRetriesAThrottledRequestThroughAKeyBackendWithoutFollowingARedirect(t *testing.T) {
	var throttled, redirected atomic.Int64
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		_, _ = io.ReadAll(r.Body)
		switch r.URL.Path {
		case "/throttled/responses":
			if throttled.Add(1) == 1 {
				w.Header().Set("Retry-After", "2")
				w.WriteHeader(http.StatusTooManyRequests)
				return
			}
			w.Header().Set("Content-Type", "text/event-stream")
			_, _ = io.WriteString(w, retryEvents)
		case "/redirected/responses":
			redirected.Add(1)
			http.Redirect(w, r, "/elsewhere", http.StatusTemporaryRedirect)
		default:
			t.Errorf("the gateway reached %s", r.URL.Path)
			w.WriteHeader(http.StatusNotFound)
		}
	}))
	t.Cleanup(server.Close)
	key := func(context.Context) (string, error) { return "fixture-key", nil }

	clock := &fakeClock{now: time.Unix(1_800_000_000, 0)}
	g := startWith(t, NewResponsesKeyBackend(ResponsesKeyOptions{
		Model: "fixture-model", LoadKey: key, Endpoint: server.URL + "/throttled/", AllowLocalTestURLs: true,
	}), policy(clock))
	if status, answer, err := send(t, t.Context(), g); err != nil || status != http.StatusOK || answer != retryEvents {
		t.Fatalf("status = %d, answer = %q, err = %v", status, answer, err)
	}
	if throttled.Load() != 2 {
		t.Fatalf("attempts = %d", throttled.Load())
	}

	g = startWith(t, NewResponsesKeyBackend(ResponsesKeyOptions{
		Model: "fixture-model", LoadKey: key, Endpoint: server.URL + "/redirected/", AllowLocalTestURLs: true,
	}), policy(clock))
	if status, _, err := send(t, t.Context(), g); err != nil || status != http.StatusBadGateway {
		t.Fatalf("status = %d, err = %v", status, err)
	}
	if redirected.Load() != 1 {
		t.Fatalf("attempts = %d", redirected.Load())
	}
}
