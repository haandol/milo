package httpapp

import (
	"context"
	"errors"
	"testing"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The response check runs as the TypeScript onSend hook's project check does: after the change announcement, on
// an answer below 400 only, and its failure replaces the status and body with the public failure under the
// content type application/json, other headers kept.
func TestResponseCheckReplacesAnAnswerBelow400(t *testing.T) {
	var order []string
	app := New(Options{WebOrigins: []string{"http://web"}, Wake: func(context.Context) error {
		order = append(order, "wake")
		return nil
	}})
	app.Handle("POST", "/api/projects/:projectId/x", func(r *Request, w *Response) (any, error) {
		w.SetHeader("x-kept", "1")
		return jsjson.Obj("ok", true), nil
	})
	app.Handle("POST", "/api/projects/:projectId/fail", func(*Request, *Response) (any, error) {
		return nil, domain.NewError(domain.Conflict)
	})
	checked := 0
	app.SetResponseCheck(func(r *Request) error {
		checked++
		order = append(order, "check")
		if _, ok := r.LookupParam("projectId"); !ok {
			t.Error("the check reads the route's parameters")
		}
		return domain.NewError(domain.Forbidden)
	})
	result := app.Serve(context.Background(), &Request{Method: "POST", URL: "/api/projects/p/x", Header: map[string]string{}})
	if result.Status != 403 || string(result.Body) != `{"error":{"code":"forbidden","message":"`+domain.Forbidden.Message()+`"}}` {
		t.Fatalf("answer %d %s", result.Status, result.Body)
	}
	if value, _ := result.Header("content-type"); value != "application/json" {
		t.Fatalf("content type %q", value)
	}
	if value, _ := result.Header("x-kept"); value != "1" {
		t.Fatal("a header the route set is kept")
	}
	if len(order) != 2 || order[0] != "wake" || order[1] != "check" {
		t.Fatalf("order %v: the announcement goes first", order)
	}
	failed := app.Serve(context.Background(), &Request{Method: "POST", URL: "/api/projects/p/fail", Header: map[string]string{}})
	if failed.Status != 409 || checked != 1 {
		t.Fatalf("a failed answer is not checked: %d after %d checks", failed.Status, checked)
	}
}

type ownText struct{ code domain.Code }

func (e ownText) Error() string         { return "internal detail" }
func (e ownText) Unwrap() error         { return domain.NewError(e.code) }
func (e ownText) PublicMessage() string { return "the refusal and its reasons" }

// A failure that carries its own text answers it, as a TypeScript DomainError subclass setting its message does;
// a failure that is no public one never shows any text but the internal error's.
func TestFailuresAnswerTheirOwnPublicMessage(t *testing.T) {
	plain := errors.New("plain")
	app := New(Options{Message: func(err error) (string, bool) {
		if errors.Is(err, plain) {
			return "from the options", true
		}
		return "", false
	}})
	failures := map[string]error{
		"/own":      ownText{domain.InvalidInput},
		"/internal": ownText{domain.InternalError},
		"/options":  errors.Join(plain, domain.NewError(domain.NotReady)),
		"/hidden":   errors.New("a provider's text"),
	}
	for path, err := range failures {
		app.Handle("GET", path, func(*Request, *Response) (any, error) { return nil, err })
	}
	want := map[string]string{
		"/own":      `{"error":{"code":"invalid_input","message":"the refusal and its reasons"}}`,
		"/internal": `{"error":{"code":"internal_error","message":"` + domain.InternalError.Message() + `"}}`,
		"/options":  `{"error":{"code":"not_ready","message":"from the options"}}`,
		"/hidden":   `{"error":{"code":"internal_error","message":"` + domain.InternalError.Message() + `"}}`,
	}
	for path, body := range want {
		result := app.Serve(context.Background(), &Request{Method: "GET", URL: path, Header: map[string]string{}})
		if string(result.Body) != body {
			t.Errorf("%s: %s, want %s", path, result.Body, body)
		}
	}
}
