package github

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"

	"github.com/haandol/milo/server/internal/connectors/events"
	"github.com/haandol/milo/server/internal/connectors/providerhttp"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/js"
)

const (
	at    = "2026-11-03T01:00:00.000Z"
	later = "2026-11-04T01:00:00.000Z"
)

// call is one request that reached the fake GitHub: its method, path with query, headers and raw body.
type call struct {
	Method string
	Path   string
	Header http.Header
	Body   string
}

// variables are the GraphQL variables of the call's body.
func (c call) variables(t *testing.T) map[string]any {
	t.Helper()
	var body struct {
		Query     string         `json:"query"`
		Variables map[string]any `json:"variables"`
	}
	if err := json.Unmarshal([]byte(c.Body), &body); err != nil {
		t.Fatal(err)
	}
	return body.Variables
}

func (c call) query(t *testing.T) string {
	t.Helper()
	var body struct {
		Query string `json:"query"`
	}
	if err := json.Unmarshal([]byte(c.Body), &body); err != nil {
		t.Fatal(err)
	}
	return body.Query
}

// answer is what the fake answers: a status (200 when zero), a JSON value, and headers.
type answer struct {
	status int
	body   any
	header map[string]string
	// raw is sent as the body instead of body's JSON when set.
	raw *string
}

func ok(body any) answer { return answer{body: body} }

// fake is GitHub at the HTTP wire on loopback; route answers each request.
type fake struct {
	t      *testing.T
	mu     sync.Mutex
	calls  []call
	route  func(c call) answer
	server *httptest.Server
}

func newFake(t *testing.T, route func(c call) answer) *fake {
	f := &fake{t: t, route: route}
	f.server = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		data, _ := io.ReadAll(r.Body)
		c := call{Method: r.Method, Path: r.URL.RequestURI(), Header: r.Header.Clone(), Body: string(data)}
		f.mu.Lock()
		f.calls = append(f.calls, c)
		route := f.route
		f.mu.Unlock()
		a := route(c)
		for name, value := range a.header {
			w.Header().Set(name, value)
		}
		w.Header().Set("content-type", "application/json")
		status := a.status
		if status == 0 {
			status = 200
		}
		w.WriteHeader(status)
		if a.raw != nil {
			_, _ = io.WriteString(w, *a.raw)
			return
		}
		encoded, err := json.Marshal(a.body)
		if err != nil {
			t.Errorf("answer: %v", err)
		}
		_, _ = w.Write(encoded)
	}))
	t.Cleanup(f.server.Close)
	return f
}

func (f *fake) origin() string { return f.server.URL }

func (f *fake) client() *providerhttp.Client { return providerhttp.New([]string{f.origin()}, true) }

func (f *fake) connector() *events.Connector {
	f.t.Helper()
	connector, err := events.NewConnector(f.client(), []events.AdapterFactory{New})
	if err != nil {
		f.t.Fatal(err)
	}
	return connector
}

func (f *fake) setRoute(route func(c call) answer) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.route = route
}

func (f *fake) requests() []call {
	f.mu.Lock()
	defer f.mu.Unlock()
	return append([]call(nil), f.calls...)
}

func (f *fake) reset() {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.calls = nil
}

func (f *fake) paths() []string {
	var out []string
	for _, c := range f.requests() {
		out = append(out, c.Path)
	}
	return out
}

func (f *fake) connection() cstore.EventConnection {
	return cstore.EventConnection{
		ID: "event", ProjectID: "project", Revision: 1, OwnerID: "admin", Provider: cstore.EventProviderGithub,
		Origin: f.origin(), Scope: "team/repository", CredentialID: "credential", Enabled: true,
		AllowedKinds: []string{"created", "updated", "closed", "alarm", "recovered"},
	}
}

func unexpected(t *testing.T, c call) answer {
	t.Errorf("unexpected %s %s", c.Method, c.Path)
	return answer{status: 599, body: map[string]any{"message": "unexpected"}}
}

func code(t *testing.T, err error) domain.Code {
	t.Helper()
	var public *domain.Error
	if !errors.As(err, &public) {
		t.Fatalf("want a public failure, got %v", err)
	}
	return public.Code
}

func ms(text string) float64 { return js.DateParse(text) }

func seconds(count float64) string { return js.ISOString(ms(at) + count*1000) }

func text(s *string) string {
	if s == nil {
		return "<nil>"
	}
	return *s
}

func ptr[T any](v T) *T { return &v }

var background = context.Background()

func mustJSON(t *testing.T, value any) string {
	t.Helper()
	encoded, err := json.Marshal(value)
	if err != nil {
		t.Fatal(err)
	}
	return string(encoded)
}

func contains(haystack, needle string) bool { return strings.Contains(haystack, needle) }
