package httpapp

import (
	"context"
	"testing"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

type changedKey struct{}

// With Changes, a successful unsafe request is announced only when its handler changed what the report names,
// the handler seeing the context Changes made; a read never asks.
func TestOnlyARequestThatChangedWhatTheLoopReadsIsAnnounced(t *testing.T) {
	wakes, tracked := 0, 0
	app := New(Options{
		Wake: func(context.Context) error { wakes++; return nil },
		Changes: func(ctx context.Context) (context.Context, func() bool) {
			tracked++
			changed := new(bool)
			return context.WithValue(ctx, changedKey{}, changed), func() bool { return *changed }
		},
	})
	app.Handle("POST", "/api/change", func(r *Request, _ *Response) (any, error) {
		*r.Context().Value(changedKey{}).(*bool) = true
		return jsjson.Obj("ok", true), nil
	})
	app.Handle("POST", "/api/quiet", func(*Request, *Response) (any, error) { return jsjson.Obj("ok", true), nil })
	app.Handle("POST", "/api/refused", func(r *Request, _ *Response) (any, error) {
		*r.Context().Value(changedKey{}).(*bool) = true
		return nil, domain.NewError(domain.Conflict)
	})
	app.Handle("GET", "/api/read", func(*Request, *Response) (any, error) { return jsjson.Obj("ok", true), nil })
	serve := func(method, url string) int {
		return app.Serve(context.Background(), &Request{Method: method, URL: url, Header: map[string]string{}}).Status
	}
	if status := serve("POST", "/api/quiet"); status != 200 || wakes != 0 {
		t.Fatalf("an unchanged request: %d, %d announcements", status, wakes)
	}
	if status := serve("POST", "/api/refused"); status != 409 || wakes != 0 {
		t.Fatalf("a refused request: %d, %d announcements", status, wakes)
	}
	if status := serve("POST", "/api/change"); status != 200 || wakes != 1 {
		t.Fatalf("a changing request: %d, %d announcements", status, wakes)
	}
	if status := serve("GET", "/api/read"); status != 200 || wakes != 1 || tracked != 3 {
		t.Fatalf("a read: %d, %d announcements, %d tracked", status, wakes, tracked)
	}
}
