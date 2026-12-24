package reviewroutes_test

import (
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/api/routes/routereplay"
)

// reviewRoute reports whether a recorded request is one of the review automation routes.
func reviewRoute(c routereplay.Case) bool {
	if strings.Contains(c.Route, "/collections/") || strings.Contains(c.Route, "/revisions/") {
		return false
	}
	for _, suffix := range []string{"/refresh", "/classify", "/merge", "/counterexamples", "/tier-floor", "/validate",
		"/review-mode", "/examples", "/policies", "/evaluation-cases/:id/archive"} {
		if strings.HasSuffix(c.Route, suffix) {
			return true
		}
	}
	return strings.Contains(c.Route, "/policies/:id/")
}

// TestReplaysTheTypeScriptRequests sends every recorded request of the review automation routes the TypeScript
// tests made to the Go application and requires the same answer, records and audit entries.
func TestReplaysTheTypeScriptRequests(t *testing.T) {
	f := routereplay.Load(t)
	routereplay.Replay(t, f, reviewRoute, outsideTheContract(t, f))
}
