package services

import (
	"testing"

	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// tests/platform-boundaries.test.ts (allows permitted assessment during pause while rejecting execution,
// disconnection and revoked users): read-only assessment stays available while the project is paused, a run's
// execution does not, a disconnected project allows neither, and a disabled user nothing.
func TestRuntimeAuthorityFollowsTheProjectAndTheUser(t *testing.T) {
	f := recorded(t)
	w := newWorld(t, f.Steps["cancel"])
	c, actor, project, runID := w.services.Ctx, w.user(t, f.IDs["actor"]), f.IDs["project"], f.IDs["queued"]
	scope := runtimeplatform.Scope{ProjectID: project, ActorID: actor.ID}
	run := scope
	run.RunID = &runID
	expect := func(what string, scope runtimeplatform.Scope, want domain.Code) {
		t.Helper()
		if err := AuthorizeRuntime(t.Context(), c, scope); code(err) != want || (want == "" && err != nil) {
			t.Fatalf("%s: %v, want %q", what, err, want)
		}
	}
	expect("assessment", scope, "")
	expect("the run's execution", run, "")
	change := func(status string) {
		t.Helper()
		revision, _ := w.record(t, "projects", project).Number("revision")
		if _, err := w.services.Projects.Change(t.Context(), actor, project, jsjson.Obj("revision", revision, "status", status)); err != nil {
			t.Fatal(err)
		}
	}
	change("paused")
	expect("assessment while paused", scope, "")
	expect("execution while paused", run, domain.NotReady)
	change("disconnected")
	expect("assessment once disconnected", scope, domain.NotReady)
	w.edit(t, "users", actor.ID, func(user *jsjson.Object) { user.Set("enabled", false) })
	expect("a disabled user", scope, domain.Unauthenticated)
}
