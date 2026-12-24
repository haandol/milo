package reviewroutes_test

import (
	"encoding/json"
	"testing"

	"github.com/haandol/milo/server/internal/api/routes/routetest"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// A project that never recorded solo operation reads as off, and only an administrator of the project turns it
// on or off at the reviewed revision; every other request is refused and changes nothing. The choice keeps who
// made it and when, and the project's audit log names that administrator.
func TestSoloOperationIsOffUntilAnAdministratorChoosesIt(t *testing.T) {
	f := routetest.New(t, routetest.Options{Now: 1_800_000_000_000})
	project := f.CreateProject("Test project", "team/repository")
	id, _ := project.String("id")
	path := "/projects/" + id + "/solo-operation"
	stored := f.Record("projects", id)
	if _, present := stored.Get("soloOperation"); present {
		t.Fatalf("a new project records solo operation: %s", jsjson.MustStringify(stored))
	}
	var decoded cstore.Project
	if err := json.Unmarshal(jsjson.MustStringify(stored), &decoded); err != nil {
		t.Fatal(err)
	}
	if decoded.SoloOperation != nil {
		t.Fatal("an absent solo operation reads as set")
	}
	for _, role := range []string{"contributor", "viewer"} {
		f.AddUser(role)
		f.Call("/projects/"+id+"/members/"+role, "PUT", jsjson.Obj("role", role), "").Expect(200, "")
	}
	f.AddUser("stranger")
	revision, _ := f.Record("projects", id).Number("revision")
	before := f.Everything()
	for _, body := range []any{
		jsjson.Obj("enabled", "yes", "revision", revision),
		jsjson.Obj("enabled", true),
		jsjson.Obj("enabled", true, "revision", 0),
		jsjson.Obj("enabled", true, "revision", revision, "extra", 1),
		routetest.Text("{"),
	} {
		f.Serve(unauthenticated(path, body)).Expect(400, "invalid_input")
	}
	f.Serve(unauthenticated(path, jsjson.Obj("enabled", true, "revision", revision))).Expect(401, "unauthenticated")
	for _, token := range []string{"test-contributor-token", "test-viewer-token", "test-stranger-token"} {
		f.Call(path, "POST", jsjson.Obj("enabled", true, "revision", revision), token).Expect(403, "forbidden")
	}
	f.Call(path, "POST", jsjson.Obj("enabled", true, "revision", revision+1), "").Expect(409, "conflict")
	if f.Everything() != before {
		t.Fatal("a refused solo operation change wrote")
	}

	f.SetNow(1_800_000_060_000)
	answer := f.Call(path, "POST", jsjson.Obj("enabled", true, "revision", revision), "").Expect(200, "").Object()
	choice := func(record *jsjson.Object) string {
		value, _ := record.Get("soloOperation")
		return string(jsjson.MustStringify(value))
	}
	want := `{"enabled":true,"changedBy":"admin","changedAt":1800000060000}`
	if got := choice(f.Record("projects", id)); got != want {
		t.Fatalf("stored %s, want %s", got, want)
	}
	if got := choice(answer); got != want {
		t.Fatalf("answered %s, want %s", got, want)
	}
	audits, err := f.Store.History(t.Context(), id, 0, store.PageSize)
	if err != nil {
		t.Fatal(err)
	}
	found := false
	for _, entry := range audits {
		found = found || (entry.Action == "project.solo_operation" && entry.ActorID == "admin" && entry.At == 1_800_000_060_000)
	}
	if !found {
		t.Fatalf("audit %+v", audits)
	}

	next, _ := f.Record("projects", id).Number("revision")
	f.Call(path, "POST", jsjson.Obj("enabled", true, "revision", next), "test-contributor-token").Expect(403, "forbidden")
	f.Call(path, "POST", jsjson.Obj("enabled", false, "revision", next), "").Expect(200, "")
	if got := choice(f.Record("projects", id)); got != `{"enabled":false,"changedBy":"admin","changedAt":1800000060000}` {
		t.Fatalf("turned off as %s", got)
	}
}
