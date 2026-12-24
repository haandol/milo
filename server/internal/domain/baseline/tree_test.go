package baseline

import (
	"reflect"
	"testing"

	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
)

// Ported from tests/source-tree-comparison.test.ts: the one "base tree plus changes is the head tree"
// comparison that baseline renewal, CI repair and the read-back of a lost publication share, with one file-mode
// default rule.

func ptr[T any](value T) *T { return &value }

func file(path string, content *string, edit ...func(*runtime.RuntimeSnapshotFile)) runtime.RuntimeSnapshotFile {
	digest := "digest:" + path
	if content != nil {
		digest = "digest:" + *content
	}
	f := runtime.RuntimeSnapshotFile{Path: path, Content: content, Digest: digest, Encoding: runtime.Utf8, Kind: runtime.RuntimeSnapshotFileKindText}
	for _, change := range edit {
		change(&f)
	}
	return f
}

func mode(m runtime.RuntimeSnapshotFileMode) func(*runtime.RuntimeSnapshotFile) {
	return func(f *runtime.RuntimeSnapshotFile) { f.Mode = &m }
}

func tree(files ...runtime.RuntimeSnapshotFile) runtime.RuntimeSnapshot {
	return runtime.RuntimeSnapshot{SHA: "sha", Files: files, Complete: true}
}

func incomplete(s runtime.RuntimeSnapshot) runtime.RuntimeSnapshot {
	s.Complete = false
	return s
}

func change(path string, content *string) cstore.FileChange {
	return cstore.FileChange{Path: path, Content: content, Encoding: cstore.Utf8}
}

func TestFileWithoutModeIsRegularEverywhere(t *testing.T) {
	// 'treats a file without a mode as a regular non-executable file everywhere'
	unmoded := file("a.md", ptr("A\n"))
	regular := file("a.md", ptr("A\n"), mode(runtime.The100644))
	executable := file("a.md", ptr("A\n"), mode(runtime.The100755))
	if !SameSourceFile(&unmoded, &regular) || SameSourceFile(&unmoded, &executable) {
		t.Error("a file without a mode is not the regular file")
	}
	if changes, ok := ChangesBetween(tree(unmoded), tree(regular), nil); !ok || len(changes) != 0 {
		t.Errorf("%v %v", changes, ok)
	}
	if !TreeIsSourcePlusChanges(tree(unmoded), nil, tree(regular)) {
		t.Error("the regular tree is not the unmoded source")
	}
}

func TestChangeWithoutExecutableBitKeepsTheBaseMode(t *testing.T) {
	// 'keeps the base mode for a change that does not state the executable bit'
	base := tree(file("run.sh", ptr("old\n"), mode(runtime.The100755)))
	edit := change("run.sh", ptr("new\n"))
	executable := tree(file("run.sh", ptr("new\n"), mode(runtime.The100755)))
	if !TreeIsSourcePlusChanges(base, []cstore.FileChange{edit}, executable) {
		t.Error("the executable result is not the base plus the change")
	}
	if TreeIsSourcePlusChanges(base, []cstore.FileChange{edit}, tree(file("run.sh", ptr("new\n")))) {
		t.Error("a result that lost the executable bit matches")
	}
	changes, ok := ChangesBetween(base, executable, nil)
	want := []cstore.FileChange{{Path: "run.sh", Content: ptr("new\n"), Encoding: cstore.Utf8, Executable: ptr(true)}}
	if !ok || !reflect.DeepEqual(changes, want) {
		t.Errorf("%+v %v", changes, ok)
	}
}

func TestOnlyTheExactTreeMatches(t *testing.T) {
	// 'matches only the exact tree: no extra, missing or differently written file'
	base := tree(file("a.md", ptr("A\n")), file("b.md", ptr("B\n")))
	changes := []cstore.FileChange{
		change("a.md", ptr("A2\n")),
		change("b.md", nil),
		// A change that leaves the base as it is changes nothing.
		change("c.md", nil),
	}
	for _, c := range []struct {
		name  string
		tree  runtime.RuntimeSnapshot
		match bool
	}{
		{"exact", tree(file("a.md", ptr("A2\n"))), true},
		{"extra file", tree(file("a.md", ptr("A2\n")), file("x.md", ptr("X\n"))), false},
		{"kept deleted file", tree(file("a.md", ptr("A2\n")), file("b.md", ptr("B\n"))), false},
		{"other bytes", tree(file("a.md", ptr("A3\n"))), false},
		{"incomplete", incomplete(tree(file("a.md", ptr("A2\n")))), false},
	} {
		if got := TreeIsSourcePlusChanges(base, changes, c.tree); got != c.match {
			t.Errorf("%s: %v", c.name, got)
		}
	}
}

func TestNoDifferenceItCannotRead(t *testing.T) {
	// 'states no difference it cannot read, and leaves the paths it is told to leave'
	base := tree(file("a.md", ptr("A\n")), file("big.bin", nil, func(f *runtime.RuntimeSnapshotFile) { f.Digest = "old" }))
	unreadable := tree(file("a.md", ptr("A\n")), file("big.bin", nil, func(f *runtime.RuntimeSnapshotFile) { f.Digest = "new" }))
	if _, ok := ChangesBetween(base, unreadable, nil); ok {
		t.Error("an unreadable change is stated")
	}
	if changes, ok := ChangesBetween(base, unreadable, map[string]bool{"big.bin": true}); !ok || len(changes) != 0 {
		t.Errorf("a left path is compared: %v %v", changes, ok)
	}
	if _, ok := ChangesBetween(base, tree(file("a.md", ptr("A\n")), file("a.md", ptr("A\n"))), nil); ok {
		t.Error("a repeated path is stated")
	}
	if _, ok := ChangesBetween(base, incomplete(tree(file("a.md", ptr("A\n")))), nil); ok {
		t.Error("an incomplete tree is stated")
	}
	changes, ok := ChangesBetween(base, tree(file("big.bin", nil, func(f *runtime.RuntimeSnapshotFile) { f.Digest = "old" })), nil)
	if want := []cstore.FileChange{{Path: "a.md", Encoding: cstore.Utf8}}; !ok || !reflect.DeepEqual(changes, want) {
		t.Errorf("%+v %v", changes, ok)
	}
}

func TestTreeEdgesAnswerAsTypeScript(t *testing.T) {
	// Paths sort by UTF-16 code units, and only regular files are written.
	changes := result[[]cstore.FileChange](t, "tree/code unit order", "changesBetween")
	var paths []string
	for _, item := range changes {
		paths = append(paths, item.Path)
	}
	if want := []string{"B", "_", "a", "𝒳", "ｂ"}; !reflect.DeepEqual(paths, want) {
		t.Errorf("%q", paths)
	}
	if result[[]cstore.FileChange](t, "tree/symlink change", "changesBetween") != nil {
		t.Error("a symlink change is stated")
	}
	if result[bool](t, "tree/repeated change", "treeIsSourcePlusChanges") {
		t.Error("changes that repeat a path confirm a tree")
	}
	if !result[bool](t, "keeps/absent deletion", "changeKeepsSource") || result[bool](t, "keeps/symlink", "changeKeepsSource") {
		t.Error("ChangeKeepsSource")
	}
}
