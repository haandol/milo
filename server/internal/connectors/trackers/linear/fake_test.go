package linear

import (
	"context"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"regexp"
	"strings"
	"sync"
	"testing"

	"github.com/haandol/milo/server/internal/connectors/events"
	"github.com/haandol/milo/server/internal/connectors/providerhttp"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

const at = "2026-11-03T01:00:00.000Z"
const later = "2026-11-04T01:00:00.000Z"

func seconds(count float64) string { return js.ISOString(js.DateParse(at) + count*1000) }

// sent is one GraphQL request as it reached Linear.
type sent struct {
	method        string
	path          string
	authorization string
	name          string
	query         string
	variables     *jsjson.Object
}

// vars is the request's variables as JSON.stringify writes them.
func (s sent) vars() string { return string(jsjson.MustStringify(s.variables)) }

var operation = regexp.MustCompile(`(?:query|mutation) (\w+)`)

// linearServer is Linear's GraphQL endpoint answering with `answer` (a JSON text, or a status without a body),
// recording every request.
type linearServer struct {
	t      *testing.T
	mu     sync.Mutex
	origin string
	sent   []sent
	answer func(request sent) (int, string)
}

func newServer(t *testing.T, answer func(request sent) (int, string)) *linearServer {
	t.Helper()
	s := &linearServer{t: t, answer: answer}
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		raw, _ := io.ReadAll(r.Body)
		request := sent{method: r.Method, path: r.URL.Path, authorization: r.Header.Get("authorization")}
		if parsed, err := jsjson.Parse(string(raw)); err == nil {
			if body, ok := parsed.(*jsjson.Object); ok {
				request.query, _ = body.String("query")
				request.variables, _ = body.Object("variables")
				if m := operation.FindStringSubmatch(request.query); m != nil {
					request.name = m[1]
				}
			}
		}
		s.mu.Lock()
		s.sent = append(s.sent, request)
		s.mu.Unlock()
		status, text := s.answer(request)
		w.Header().Set("content-type", "application/json")
		w.WriteHeader(status)
		_, _ = io.WriteString(w, text)
	}))
	t.Cleanup(server.Close)
	s.origin = server.URL
	return s
}

func (s *linearServer) requests() []sent {
	s.mu.Lock()
	defer s.mu.Unlock()
	return append([]sent(nil), s.sent...)
}

func (s *linearServer) clear() {
	s.mu.Lock()
	s.sent = nil
	s.mu.Unlock()
}

func (s *linearServer) connector(t *testing.T) *events.Connector {
	t.Helper()
	connector, err := events.NewConnector(providerhttp.New([]string{s.origin}, true), []events.AdapterFactory{New})
	if err != nil {
		t.Fatal(err)
	}
	return connector
}

func (s *linearServer) connection(scope string) cstore.EventConnection {
	return connection(s.origin, scope)
}

func connection(origin, scope string) cstore.EventConnection {
	return cstore.EventConnection{
		ID: "event", ProjectID: "project", Revision: 1, OwnerID: "admin", Provider: cstore.EventProviderLinear,
		Origin: origin, Scope: scope, CredentialID: "credential", Enabled: true,
		AllowedKinds: []string{"created", "updated", "closed", "alarm", "recovered"},
	}
}

// answer is a fixed answer to every request.
func answer(text string) func(sent) (int, string) {
	return func(sent) (int, string) { return 200, text }
}

func json(value any) string { return string(jsjson.MustStringify(value)) }

func obj(pairs ...any) *jsjson.Object { return jsjson.Obj(pairs...) }

func list(items ...any) []any { return items }

func code(t *testing.T, err error) domain.Code {
	t.Helper()
	var public *domain.Error
	if !errors.As(err, &public) {
		t.Fatalf("want a public failure, got %v", err)
	}
	return public.Code
}

func ptr[T any](v T) *T { return &v }

func text(s *string) string {
	if s == nil {
		return "<nil>"
	}
	return *s
}

func names(requests []sent) []string {
	out := []string{}
	for _, r := range requests {
		out = append(out, r.name)
	}
	return out
}

func ids(list []events.IncomingEvent) []string {
	out := []string{}
	for _, e := range list {
		out = append(out, e.ObjectID)
	}
	return out
}

var ctx = context.Background()

func contains(s, part string) bool { return strings.Contains(s, part) }
