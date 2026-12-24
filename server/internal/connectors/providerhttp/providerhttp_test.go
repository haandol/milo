package providerhttp

import (
	"context"
	"errors"
	"net/http"
	"net/http/httptest"
	"testing"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

func code(err error) domain.Code {
	var public *domain.Error
	if errors.As(err, &public) {
		return public.Code
	}
	return ""
}

// provider-wire.test.ts: never forwards credentials through an HTTP redirect
func TestNeverForwardsCredentialsThroughARedirect(t *testing.T) {
	destinationCalls := 0
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == "/redirect" {
			w.Header().Set("location", "/destination")
			w.WriteHeader(http.StatusFound)
			return
		}
		destinationCalls++
		_, _ = w.Write([]byte("{}"))
	}))
	defer server.Close()
	origin := server.URL
	_, err := New([]string{origin}, true).Request(context.Background(), origin, "/redirect",
		map[string]string{"authorization": "Bearer sentinel"}, Options{})
	if code(err) != domain.ProviderUnavailable {
		t.Fatalf("redirect answered %v, want provider_unavailable", err)
	}
	if destinationCalls != 0 {
		t.Fatalf("the redirect target was reached %d times", destinationCalls)
	}
}

// A 400 answer whose body the request's Denied reports as a refusal of the credential is provider_denied; any
// other 400 stays unclear for a write and unavailable for a read, as without Denied.
func TestReadsARefusalOfTheCredentialFromA400Body(t *testing.T) {
	body := `{"errors":[{"extensions":{"type":"forbidden"}}]}`
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.WriteHeader(http.StatusBadRequest)
		_, _ = w.Write([]byte(body))
	}))
	defer server.Close()
	client := New([]string{server.URL}, true)
	denied := func(value any) bool { return value != nil }
	yes, no := true, false
	request := func(mutating bool, refused func(any) bool) domain.Code {
		_, err := client.Request(context.Background(), server.URL, "/graphql", nil,
			Options{Method: "POST", Mutating: &mutating, Body: jsjson.NewObject(), Denied: refused})
		return code(err)
	}
	if got := request(yes, denied); got != domain.ProviderDenied {
		t.Fatalf("a refused write answered %s", got)
	}
	if got := request(no, denied); got != domain.ProviderDenied {
		t.Fatalf("a refused read answered %s", got)
	}
	if got := request(yes, func(any) bool { return false }); got != domain.OutcomeUnknown {
		t.Fatalf("an ordinary 400 write answered %s", got)
	}
	if got := request(yes, nil); got != domain.OutcomeUnknown {
		t.Fatalf("a 400 write without Denied answered %s", got)
	}
	body = "not json"
	if got := request(no, denied); got != domain.ProviderUnavailable {
		t.Fatalf("an unreadable 400 read answered %s", got)
	}
}
