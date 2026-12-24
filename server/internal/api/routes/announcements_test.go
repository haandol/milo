package routes_test

import (
	"context"
	"sync/atomic"
	"testing"

	"github.com/haandol/milo/server/internal/api/routes/routetest"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The API announces a request's change only when it wrote the work list a pass reads, so the pass reacts at once;
// signing in or out, reads and refusals are not announced.
func TestOnlyAChangeToTheWorkListIsAnnounced(t *testing.T) {
	var wakes atomic.Int32
	f := routetest.New(t, routetest.Options{Wake: func(context.Context) error {
		wakes.Add(1)
		return nil
	}})
	expect := func(what string, want int32) {
		t.Helper()
		if got := wakes.Swap(0); got != want {
			t.Fatalf("%s: %d announcements, want %d", what, got, want)
		}
	}
	f.Call("/session", "POST", jsjson.Obj("token", routetest.AdminToken), "").Expect(200, "")
	expect("signing in", 0)
	f.Call("/session", "DELETE", nil, "").Expect(200, "")
	expect("signing out", 0)
	project := f.CreateProject("Test project", "team/repository")
	expect("creating a project", 1)
	id, _ := project.String("id")
	f.Call("/projects/"+id+"/state", "GET", nil, "").Expect(200, "")
	expect("reading", 0)
	f.AddUser("contributor")
	// A membership moves the project's authority epoch, which the tick reads.
	f.Call("/projects/"+id+"/members/contributor", "PUT", jsjson.Obj("role", "contributor"), "").Expect(200, "")
	expect("a membership", 1)
	if response := f.Call("/projects/"+id+"/members/contributor", "PUT", jsjson.Obj("role", "contributor"), "test-contributor-token"); response.Status < 400 {
		t.Fatalf("a contributor changed a membership: %d", response.Status)
	}
	expect("a refusal", 0)
}
