package ticketsroutes_test

import (
	"context"
	"slices"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/api/routes/routereplay"
	"github.com/haandol/milo/server/internal/api/routes/routetest"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
	"github.com/haandol/milo/server/internal/store/storetest"
)

// recorded is the first recorded TypeScript request of the route that was answered with status.
func recorded(t *testing.T, route string, status int) routereplay.Case {
	t.Helper()
	for _, c := range routereplay.Load(t).Cases {
		if c.Route == route && c.Response.Status == status {
			return c
		}
	}
	t.Fatalf("no recorded %s answered %d", route, status)
	return routereplay.Case{}
}

// seeded is a fixture whose store holds the records, tokens and secrets the recorded request started from, its
// clock standing where the request's stood.
func seeded(t *testing.T, c routereplay.Case, options routetest.Options) *routetest.Fixture {
	t.Helper()
	options.Now = int64(c.Now)
	f := routetest.New(t, options)
	f.SetNow(int64(c.Now))
	ctx := context.Background()
	state := storetest.State{}
	fixture := routereplay.Load(t)
	for kind, items := range fixture.States[c.Before] {
		for _, item := range items {
			object := routereplay.Object(t, []byte(fixture.Records[item]))
			id, _ := object.String("id")
			project, _ := object.String("projectId")
			revision, _ := object.Number("revision")
			state.Documents = append(state.Documents, storetest.Document{Kind: kind, ID: id, ProjectID: project, Revision: int64(revision),
				Body: string(jsjson.MustStringify(object))})
		}
	}
	for _, token := range c.Tokens {
		var expires *int64
		if token.ExpiresAt != nil {
			at := int64(*token.ExpiresAt)
			expires = &at
		}
		state.Tokens = append(state.Tokens, storetest.Token{Hash: token.Hash, UserID: token.UserID, ExpiresAt: expires})
	}
	// The fixture's own sessions stay, but for one the recording has too.
	for _, session := range f.DB.State().Tokens {
		if !slices.ContainsFunc(state.Tokens, func(token storetest.Token) bool { return token.Hash == session.Hash }) {
			state.Tokens = append(state.Tokens, session)
		}
	}
	f.DB.Replace(state)
	if err := f.Store.Atomic(ctx, func(ctx context.Context) error {
		for _, secret := range c.Secrets {
			if err := f.Store.SaveSecret(ctx, secret.ProjectID, secret.ID, secret.Credential); err != nil {
				return err
			}
		}
		return nil
	}); err != nil {
		t.Fatal(err)
	}
	return f
}

// pathOf is the recorded request's path below /api.
func pathOf(c routereplay.Case) string { return strings.TrimPrefix(c.Request.URL, "/api") }

// bearer is the token of the recorded request.
func bearer(c routereplay.Case) string {
	return strings.TrimPrefix(c.Request.Headers["authorization"], "Bearer ")
}

// list is every record of the kind.
func list(t *testing.T, f *routetest.Fixture, kind store.Kind) []*jsjson.Object {
	t.Helper()
	raws, err := f.Store.List(context.Background(), kind, nil)
	if err != nil {
		t.Fatal(err)
	}
	out := []*jsjson.Object{}
	for _, raw := range raws {
		out = append(out, routereplay.Object(t, raw))
	}
	return out
}
