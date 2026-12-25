package control

import (
	"context"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store/storetest"
)

// After a rollback the control steps run on records the next release wrote: a project with fields this release
// does not know, at its top level and nested, is still listed, ticked and rewritten, and the rewrite carries
// only this release's fields.
func TestTheControlStepsWorkOnRecordsALaterReleaseWrote(t *testing.T) {
	t.Parallel()
	tw := tdNew(t, "shows on GitHub that Milo neither re-runs, repairs nor merges it, and merges it once an administrator is back", tdOptions{})
	ctx := context.Background()
	later := tw.record("projects", tw.project)
	later.Set("archivedBy", "a later release")
	connection, ok := later.Object("connection")
	if !ok {
		t.Fatal("the project has no connection")
	}
	connection.Set("mirror", jsjson.Obj("url", "https://mirror.example"))
	revision, _ := later.Number("revision")
	tw.database.Write(storetest.Document{Kind: "projects", ID: tw.project, ProjectID: tw.project, Revision: int64(revision),
		Body: string(jsjson.MustStringify(later))})

	// A project this process never ticked is due at once, so it is due before any instant after now.
	due, err := DueProjects(ctx, tw.services, float64(tw.clock.Now())+1)
	if err != nil || !due[tw.project] {
		t.Fatalf("due %+v, %v", due, err)
	}
	if err := Sweep(ctx, tw.services); err != nil {
		t.Fatal(err)
	}
	if _, err := tw.pass(PassOptions{}); err != nil {
		t.Fatal(err)
	}

	rewritten := tw.edit("projects", tw.project, func(record *jsjson.Object) { record.Set("name", "rolled back") })
	if text := string(jsjson.MustStringify(rewritten)); strings.Contains(text, "archivedBy") || strings.Contains(text, "mirror") {
		t.Fatalf("the rewrite carried a later release's field: %s", text)
	}
	stored := storetest.Of(tw.database.State().Documents, "projects")[0].Body
	if strings.Contains(stored, "archivedBy") || strings.Contains(stored, "mirror") || !strings.Contains(stored, `"rolled back"`) {
		t.Fatalf("stored %s", stored)
	}
}
