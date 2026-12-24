package ticketsroutes_test

import (
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/api/routes/routereplay"
)

// TestReplaysTheTypeScriptRequests sends every recorded request of the event routes the TypeScript tests made to
// the Go application and requires the same answer, records and audit entries.
func TestReplaysTheTypeScriptRequests(t *testing.T) {
	f := routereplay.Load(t)
	routereplay.Replay(t, f, func(c routereplay.Case) bool {
		return strings.Contains(c.Route, "/event-connections")
	}, outsideTheContract(t, f))
}
