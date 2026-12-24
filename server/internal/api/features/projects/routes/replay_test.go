package projectsroutes_test

import (
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/api/routes/routereplay"
)

// routes are the recorded routes this package serves.
var served = []string{
	"GET /api/projects",
	"POST /api/projects",
	"PATCH /api/projects/:projectId",
	"POST /api/projects/:projectId/reconnect",
	"GET /api/projects/:projectId/state",
	"GET /api/projects/:projectId/factory-draft",
	"PUT /api/projects/:projectId/factory-draft",
	"GET /api/projects/:projectId/control-jobs/:id",
	"GET /api/projects/:projectId/audit",
	"PUT /api/projects/:projectId/reviewers/:id",
	"PUT /api/projects/:projectId/members/:id",
	"POST /api/projects/:projectId/profiles",
	"POST /api/projects/:projectId/profiles/:id/activate",
	"GET /api/settings",
	"PUT /api/users/:id/enabled",
}

func ours(c routereplay.Case) bool {
	for _, route := range served {
		if c.Route == route {
			return true
		}
	}
	return strings.HasPrefix(c.Route, "GET /api/projects/:projectId/collections/") ||
		strings.HasPrefix(c.Route, "GET /api/projects/:projectId/revisions/")
}

// TestReplaysTheTypeScriptRequests sends every recorded request of the projects routes to the Go application.
func TestReplaysTheTypeScriptRequests(t *testing.T) {
	routereplay.Replay(t, routereplay.Load(t), ours, func(c routereplay.Case) string {
		// A membership added again after its removal takes the revision after its removed one; the recording keeps
		// the records as they stand, not the revisions of a removed record (TestReAddsARemovedMemberAtItsNextRevision).
		if c.Route == "PUT /api/projects/:projectId/members/:id" && strings.Contains(c.Test, "re-adds a removed member") {
			return "the revisions of a removed membership are not recorded"
		}
		return ""
	})
}
