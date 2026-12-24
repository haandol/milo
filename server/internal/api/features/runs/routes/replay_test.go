package runsroutes_test

import (
	"regexp"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/api/routes/routereplay"
	cstore "github.com/haandol/milo/server/internal/contract/store"
)

// The work and feedback routes.
var workRoutes = regexp.MustCompile(`^(POST /api/projects/:projectId/(requests|runs|runs/:id/(cancel|improvement/recompare|improvement/end|settle|resume|publish)|operations/:id/settle|baselines/:id/(adopt|publish)|ontologies/:id/adopt|requests/:id/answer|decisions/:id/review|decisions/review|factory-loop-definitions/:id/activate|patterns|reviews/:id/(run|candidates|evolutions)|evolutions/:id/(confirm|activate|reject|rework)|feedback)|GET /api/projects/:projectId/(runs/:id/(improvement/actions|screens)|dashboard|dashboard/state|dashboard/metrics|patterns|pattern-periods)|PUT /api/projects/:projectId/decisions/:id)$`)

// unreplayable names what a recorded request carries that no Go request can reproduce.
func unreplayable(t *testing.T, f *routereplay.Fixture) routereplay.Skip {
	return func(c routereplay.Case) string {
		if c.Route == "POST /api/projects/:projectId/requests" && c.Response.Status < 300 {
			if _, keyed := c.Request.Headers["idempotency-key"]; !keyed {
				return "the request's logical key hashes a random idempotency key"
			}
		}
		// A TypeScript test replaced f.store.put to inject a failure the recording cannot carry.
		if c.Response.Status == 500 && strings.Contains(c.Response.Body, `"internal_error"`) {
			return "the TypeScript test injected a store failure"
		}
		// Publishing a run reads its pull request through the record contract.
		if c.Route == "POST /api/projects/:projectId/runs/:id/publish" {
			runID := strings.Split(c.Request.URL, "/")[5]
			for _, item := range f.States[c.Before]["pulls"] {
				var pull cstore.PullsClass
				object := routereplay.Object(t, []byte(f.Records[item]))
				if owner, _ := object.String("runId"); owner == runID && cstore.Decode("pulls", []byte(f.Records[item]), &pull) != nil {
					return "the TypeScript test stored the run's pull request outside the record contract"
				}
			}
		}
		return ""
	}
}

// Every request the TypeScript tests sent the work routes gets the same answer, records and audit entries from
// the Go application.
func TestReplaysTheTypeScriptRequests(t *testing.T) {
	f := routereplay.Load(t)
	routereplay.Replay(t, f, func(c routereplay.Case) bool { return workRoutes.MatchString(c.Route) }, unreplayable(t, f))
}
