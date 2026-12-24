package runrecords

import (
	"testing"

	"github.com/haandol/milo/server/internal/jsjson"
)

func changeStart(t *testing.T, run *jsjson.Object) string {
	t.Helper()
	round, changes := ChangeStart(run)
	return string(jsjson.MustStringify(jsjson.Obj("round", round, "changes", changes)))
}

// tests/round-checkpoint.test.ts "takes a recorded checkpoint, and the base commit for a null checkpoint".
func TestChangeStartTakesARecordedCheckpointAndTheBaseCommitForANullCheckpoint(t *testing.T) {
	kept := []any{jsjson.Obj("path", "docs/guide.md", "content", "Accepted.", "encoding", "utf8")}
	run := jsjson.Obj("checkpoint", jsjson.Obj("round", 2.0, "digest", "d", "changes", kept))
	if got, want := changeStart(t, run), `{"round":2,"changes":[{"path":"docs/guide.md","content":"Accepted.","encoding":"utf8"}]}`; got != want {
		t.Fatalf("got %s, want %s", got, want)
	}
	if got, want := changeStart(t, jsjson.Obj("checkpoint", nil)), `{"round":null,"changes":[]}`; got != want {
		t.Fatalf("got %s, want %s", got, want)
	}
}

// tests/round-checkpoint.test.ts "starts from the base commit until a round advanced the checkpoint, whatever
// the run delivers".
func TestChangeStartStartsFromTheBaseCommitUntilARoundAdvancedTheCheckpoint(t *testing.T) {
	for _, run := range []*jsjson.Object{jsjson.NewObject(), jsjson.Obj("checkpoint", jsjson.Undefined{}),
		jsjson.Obj("changes", []any{jsjson.Obj("path", "a")})} {
		if got, want := changeStart(t, run), `{"round":null,"changes":[]}`; got != want {
			t.Fatalf("%s: got %s, want %s", jsjson.MustStringify(run), got, want)
		}
	}
}
