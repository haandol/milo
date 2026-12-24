package workspace

import (
	"os"
	"path/filepath"
	"testing"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
)

// The fixed source snapshot is materialized with the complete candidate on top of it: unchanged files hold
// the frozen source and changed ones the candidate.
func TestPreparesTheCompleteCandidateOnTheFrozenSource(t *testing.T) {
	files := map[string]string{"a.txt": "original A\n", "b.txt": "original B\n"}
	changes := []contract.Change{{Path: "b.txt", Content: text("second task B\n"), Encoding: contract.Utf8}}
	root := filepath.Join(t.TempDir(), "prepared")
	if err := os.Mkdir(root, 0o755); err != nil {
		t.Fatal(err)
	}
	prepared, err := Prepare(background(), root, snapshot(files, sha("base")), changes)
	if err != nil {
		t.Fatalf("prepare: %v", err)
	}
	assertEqual(t, readText(t, filepath.Join(prepared.Path, "a.txt")), "original A\n")
	assertEqual(t, readText(t, filepath.Join(prepared.Path, "b.txt")), "second task B\n")
}

func TestRejectsCandidateSymlinksAndProtectsRepositoryPathMaterialization(t *testing.T) {
	mode := contract.The100644
	source := contract.RuntimeSnapshot{
		SHA:      sha("revision"),
		Complete: true,
		Files: []contract.RuntimeSnapshotFile{{
			Path:     "answer.txt",
			Content:  text("before"),
			Digest:   digest("before"),
			Encoding: contract.Utf8,
			Kind:     contract.RuntimeSnapshotFileKindText,
			Mode:     &mode,
		}},
	}
	prepared, err := Prepare(background(), t.TempDir(), source, nil)
	if err != nil {
		t.Fatalf("prepare: %v", err)
	}
	if err := os.Symlink("/etc/passwd", filepath.Join(prepared.Path, "outside")); err != nil {
		t.Fatal(err)
	}
	_, err = prepared.Changes()
	assertCode(t, err, contract.InvalidInput)
	other := t.TempDir()
	planted := source
	planted.Files = []contract.RuntimeSnapshotFile{source.Files[0]}
	planted.Files[0].Path = ".git/config"
	_, err = Prepare(background(), other, planted, nil)
	assertCode(t, err, contract.InvalidInput)
}

// A file the source snapshot carries without content — a binary the snapshot limit left out — is never written to
// the workspace and never becomes a change: a round that leaves it alone has no change for it, so the published
// commit keeps the base's file, and a round or a carried change that names its path is refused.
func TestASnapshotFileWithoutContentNeverBecomesAChange(t *testing.T) {
	mode, reason := contract.The100644, "스냅샷 전체 분석 한도를 초과합니다."
	source := snapshot(map[string]string{"src/app.ts": "export const app = 1\n"}, sha("images"))
	source.Files = append(source.Files, contract.RuntimeSnapshotFile{
		Path: "site-images/hero.png", Content: nil, Digest: digest("hero image bytes"), Encoding: contract.Base64,
		Kind: contract.RuntimeSnapshotFileKindBinary, Mode: &mode, Reason: &reason,
	})
	prepared, err := Prepare(background(), t.TempDir(), source, nil)
	if err != nil {
		t.Fatalf("prepare: %v", err)
	}
	assertMissing(t, filepath.Join(prepared.Path, "site-images", "hero.png"))
	writeText(t, filepath.Join(prepared.Path, "src", "app.ts"), "export const app = 2\n")
	changes, err := prepared.Changes()
	if err != nil {
		t.Fatal(err)
	}
	executable := false
	assertEqual(t, changes, []contract.Change{{Path: "src/app.ts", Content: text("export const app = 2\n"), Encoding: contract.Utf8, Executable: &executable}})
	writeText(t, filepath.Join(prepared.Path, "site-images", "hero.png"), "a guessed image")
	_, err = prepared.Changes()
	assertCode(t, err, contract.InvalidInput)
	_, err = Prepare(background(), t.TempDir(), source, []contract.Change{{Path: "site-images/hero.png", Encoding: contract.Utf8}})
	assertCode(t, err, contract.InvalidInput)
}

// A probe's copy holds the working tree Prepare would hold, without the repository metadata.
func TestMaterializesThePreparedTreeWithoutTheRepository(t *testing.T) {
	files := map[string]string{"a.txt": "original A\n", "b.txt": "original B\n", "dir/c.txt": "original C\n"}
	executable := true
	changes := []contract.Change{
		{Path: "b.txt", Content: text("candidate B\n"), Encoding: contract.Utf8, Executable: &executable},
		{Path: "dir/c.txt", Encoding: contract.Utf8},
		{Path: "new/d.txt", Content: text("candidate D\n"), Encoding: contract.Utf8},
	}
	prepared, err := Prepare(background(), t.TempDir(), snapshot(files, sha("base")), changes)
	if err != nil {
		t.Fatalf("prepare: %v", err)
	}
	if err := os.RemoveAll(filepath.Join(prepared.Path, ".git")); err != nil {
		t.Fatal(err)
	}
	path, err := Materialize(background(), t.TempDir(), snapshot(files, sha("base")), changes)
	if err != nil {
		t.Fatalf("materialize: %v", err)
	}
	if _, err := os.Lstat(filepath.Join(path, ".git")); !os.IsNotExist(err) {
		t.Fatalf("the copy has repository metadata: %v", err)
	}
	want, err := ReadTree(prepared.Path)
	if err != nil {
		t.Fatal(err)
	}
	got, err := ReadTree(path)
	if err != nil {
		t.Fatal(err)
	}
	if len(got) != len(want) {
		t.Fatalf("materialized %d entries, prepared %d", len(got), len(want))
	}
	for name, entry := range want {
		if other, ok := got[name]; !ok || string(other.Bytes) != string(entry.Bytes) || other.Executable != entry.Executable {
			t.Errorf("%s: materialized %+v, prepared %+v", name, other, entry)
		}
	}
	planted := snapshot(map[string]string{".git/config": "x"}, sha("planted"))
	_, err = Materialize(background(), t.TempDir(), planted, nil)
	assertCode(t, err, contract.InvalidInput)
}
