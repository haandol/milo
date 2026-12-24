package ticketsroutes_test

import (
	"context"
	"fmt"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/api/routes/routereplay"
	"github.com/haandol/milo/server/internal/api/routes/routetest"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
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
	pool := f.DB.Pool(1)
	defer pool.Close()
	if _, err := pool.Exec(ctx, "TRUNCATE documents, revisions, audit, secrets"); err != nil {
		t.Fatal(err)
	}
	fixture := routereplay.Load(t)
	for kind, items := range fixture.States[c.Before] {
		for _, item := range items {
			object := routereplay.Object(t, []byte(fixture.Records[item]))
			id, _ := object.String("id")
			project, _ := object.String("projectId")
			revision, _ := object.Number("revision")
			body := string(jsjson.MustStringify(object))
			for _, table := range []string{"documents", "revisions"} {
				if _, err := pool.Exec(ctx, fmt.Sprintf("INSERT INTO %s(kind,id,project_id,revision,body) VALUES($1,$2,$3,$4,$5)", table),
					kind, id, project, int64(revision), body); err != nil {
					t.Fatal(err)
				}
			}
		}
	}
	for _, token := range c.Tokens {
		var expires any
		if token.ExpiresAt != nil {
			expires = int64(*token.ExpiresAt)
		}
		if _, err := pool.Exec(ctx, "INSERT INTO tokens(hash,user_id,expires_at) VALUES($1,$2,$3) ON CONFLICT DO NOTHING",
			token.Hash, token.UserID, expires); err != nil {
			t.Fatal(err)
		}
	}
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
