package ticketsroutes_test

import (
	"testing"

	"github.com/haandol/milo/server/internal/api/routes/routereplay"
	cstore "github.com/haandol/milo/server/internal/contract/store"
)

// outsideTheContract names why a recorded request is left out when its test stored a record the record contract
// refuses (a hand-made record a TypeScript test writes to probe a route): the Go store reads only contract
// records, so the Go services fail on reading it where the TypeScript ones do not look at it.
func outsideTheContract(t *testing.T, f *routereplay.Fixture) routereplay.Skip {
	return func(c routereplay.Case) string {
		for kind, items := range f.States[c.Before] {
			for _, item := range items {
				if cstore.Validate(kind, []byte(f.Records[item])) != nil {
					return "its test stored a " + kind + " record outside the record contract"
				}
			}
		}
		return ""
	}
}
