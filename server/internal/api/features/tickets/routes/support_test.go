package ticketsroutes_test

import (
	"context"
	"testing"

	"github.com/haandol/milo/server/internal/api/routes/routereplay"
	"github.com/haandol/milo/server/internal/api/routes/routetest"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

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
