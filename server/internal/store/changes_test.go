package store

import "testing"

func TestChangesRecordTheKindsWrittenThroughTheContext(t *testing.T) {
	t.Parallel()
	d := newDatabase(t)
	s := d.store()
	ctx, changes := WithChanges(testContext(t))
	runs := func(kind Kind) bool { return kind == "runs" }
	if changes.Wrote(runs) {
		t.Fatal("nothing was written")
	}
	if _, err := put(ctx, s, "users", user("Owner"), 0); err != nil {
		t.Fatal(err)
	}
	if changes.Wrote(runs) {
		t.Fatal("a user is not a run")
	}
	if _, err := put(testContext(t), s, "runs", record(t, "elsewhere", "p"), 0); err != nil {
		t.Fatal(err)
	}
	if changes.Wrote(runs) {
		t.Fatal("a write through another context is not recorded")
	}
	if _, err := put(ctx, s, "runs", record(t, "r1", "p"), 0); err != nil {
		t.Fatal(err)
	}
	if !changes.Wrote(runs) {
		t.Fatal("the run written is recorded")
	}
}
