package source

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"reflect"
	"slices"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/baseline"
)

func textFile(path string, size int) runtime.RuntimeSnapshotFile {
	return SnapshotFile(path, bytes.Repeat([]byte("t"), size), false)
}

// binaryFile is a binary file of size bytes whose content differs by path.
func binaryFile(path string, size int) runtime.RuntimeSnapshotFile {
	content := bytes.Repeat([]byte{0, 1}, size/2+1)[:size]
	copy(content, path)
	return SnapshotFile(path, content, false)
}

func cloned(files []runtime.RuntimeSnapshotFile) []runtime.RuntimeSnapshotFile {
	raw, err := json.Marshal(files)
	if err != nil {
		panic(err)
	}
	var copied []runtime.RuntimeSnapshotFile
	if err := json.Unmarshal(raw, &copied); err != nil {
		panic(err)
	}
	return copied
}

// encodedJSON is how many bytes the snapshot of files takes as JSON, as a work input writes it.
func encodedJSON(t *testing.T, files []runtime.RuntimeSnapshotFile) int {
	t.Helper()
	var out bytes.Buffer
	encoder := json.NewEncoder(&out)
	encoder.SetEscapeHTML(false)
	if err := encoder.Encode(runtime.RuntimeSnapshot{SHA: strings.Repeat("a", 64), Complete: true, Files: files}); err != nil {
		t.Fatal(err)
	}
	return out.Len() - 1
}

func omittedPaths(files []runtime.RuntimeSnapshotFile) []string {
	paths := []string{}
	for _, file := range files {
		if file.Content == nil && file.Reason != nil && *file.Reason == SnapshotTooLargeReason {
			paths = append(paths, file.Path)
		}
	}
	slices.Sort(paths)
	return paths
}

func byPath(files []runtime.RuntimeSnapshotFile, path string) runtime.RuntimeSnapshotFile {
	for _, file := range files {
		if file.Path == path {
			return file
		}
	}
	panic("no " + path)
}

func TestASnapshotWithinTheLimitKeepsEveryContent(t *testing.T) {
	t.Parallel()
	files := []runtime.RuntimeSnapshotFile{textFile("a.txt", 100), binaryFile("logo.png", 3000)}
	want := cloned(files)
	if err := fitSnapshot(files, 10_000); err != nil {
		t.Fatal(err)
	}
	if !reflect.DeepEqual(files, want) {
		t.Fatalf("a snapshot within its limit changed: %+v", files)
	}
}

func TestLeavesOutBinaryContentLargestFirstOnlyUntilTheSnapshotFits(t *testing.T) {
	t.Parallel()
	const limit = 30_000
	files := []runtime.RuntimeSnapshotFile{
		textFile("src/a.ts", 4_000), binaryFile("img/small.png", 3_000), textFile("src/b.ts", 4_000),
		binaryFile("img/large.png", 9_000), binaryFile("img/medium.png", 6_000), binaryFile("img/big.png", 8_000),
	}
	original := cloned(files)
	if err := fitSnapshot(files, limit); err != nil {
		t.Fatal(err)
	}
	// Leaving out the two largest is the least that fits: the third largest stays.
	if got := omittedPaths(files); !reflect.DeepEqual(got, []string{"img/big.png", "img/large.png"}) {
		t.Fatalf("left out %v", got)
	}
	if size := encodedJSON(t, files); size > limit {
		t.Fatalf("the fitted snapshot takes %d bytes, past %d", size, limit)
	}
	restored := cloned(files)
	for i := range restored {
		if restored[i].Path == "img/big.png" {
			restored[i] = byPath(original, "img/big.png")
		}
	}
	if size := encodedJSON(t, restored); size <= limit {
		t.Fatalf("keeping the smaller left-out binary would also fit (%d bytes): more was left out than needed", size)
	}
	for _, path := range []string{"src/a.ts", "src/b.ts", "img/small.png", "img/medium.png"} {
		if !reflect.DeepEqual(byPath(files, path), byPath(original, path)) {
			t.Errorf("%s changed", path)
		}
	}
	if len(files) != len(original) {
		t.Fatalf("listed %d files of %d", len(files), len(original))
	}
	for i := range files {
		if files[i].Path != original[i].Path {
			t.Fatalf("the listing order changed at %d: %s", i, files[i].Path)
		}
	}
}

func TestALeftOutBinaryKeepsItsIdentityAndComparesUnchanged(t *testing.T) {
	t.Parallel()
	content := bytes.Repeat([]byte{0, 7, 9}, 4_000)
	sum := sha256.Sum256(content)
	kept := []runtime.RuntimeSnapshotFile{textFile("README.md", 10), SnapshotFile("bin/tool", content, true)}
	files := cloned(kept)
	if err := fitSnapshot(files, 1_000); err != nil {
		t.Fatal(err)
	}
	left := byPath(files, "bin/tool")
	if left.Content != nil || left.Reason == nil || *left.Reason != SnapshotTooLargeReason {
		t.Fatalf("bin/tool = %+v", left)
	}
	if left.Kind != runtime.RuntimeSnapshotFileKindBinary || left.Encoding != runtime.Base64 || left.Mode == nil ||
		*left.Mode != runtime.The100755 || left.Digest != hex.EncodeToString(sum[:]) {
		t.Fatalf("bin/tool lost its identity: %+v", left)
	}
	// The same file compares as unchanged whether a snapshot kept its content or left it out, either way.
	before := runtime.RuntimeSnapshot{SHA: strings.Repeat("1", 40), Complete: true, Files: kept}
	after := runtime.RuntimeSnapshot{SHA: strings.Repeat("2", 40), Complete: true, Files: files}
	for _, pair := range [][2]runtime.RuntimeSnapshot{{before, after}, {after, before}} {
		if changes, ok := baseline.ChangesBetween(pair[0], pair[1], nil); !ok || len(changes) != 0 {
			t.Fatalf("changes %+v, ok %v", changes, ok)
		}
	}
	// A tree published from a snapshot that left the file out is that snapshot plus the candidate's changes.
	readme := "changed\n"
	changes := []cstore.FileChange{{Path: "README.md", Content: &readme, Encoding: cstore.Utf8}}
	published := cloned(kept)
	published[0] = SnapshotFile("README.md", []byte(readme), false)
	if !baseline.TreeIsSourcePlusChanges(after, changes, runtime.RuntimeSnapshot{SHA: strings.Repeat("3", 40), Complete: true, Files: published}) {
		t.Fatal("the published tree is not the source plus the changes")
	}
}

func TestBinariesOfEqualSizeAreLeftOutInPathOrderWhateverTheListingOrder(t *testing.T) {
	t.Parallel()
	listed := []runtime.RuntimeSnapshotFile{
		textFile("z.txt", 1_000), binaryFile("b/second.bin", 5_000), binaryFile("a/first.bin", 5_000),
		binaryFile("c/third.bin", 5_000), binaryFile("d/small.bin", 1_000),
	}
	const limit = 16_000
	var want []runtime.RuntimeSnapshotFile
	for _, order := range [][]int{{0, 1, 2, 3, 4}, {4, 3, 2, 1, 0}, {2, 0, 4, 1, 3}, {3, 1, 0, 4, 2}} {
		files := make([]runtime.RuntimeSnapshotFile, 0, len(order))
		for _, i := range order {
			files = append(files, cloned(listed[i : i+1])[0])
		}
		if err := fitSnapshot(files, limit); err != nil {
			t.Fatal(err)
		}
		if got := omittedPaths(files); !reflect.DeepEqual(got, []string{"a/first.bin", "b/second.bin"}) {
			t.Fatalf("order %v left out %v", order, got)
		}
		slices.SortFunc(files, func(a, b runtime.RuntimeSnapshotFile) int { return strings.Compare(a.Path, b.Path) })
		if want == nil {
			want = files
		} else if !reflect.DeepEqual(files, want) {
			t.Fatalf("order %v fitted the files differently", order)
		}
	}
}

func TestTextPastTheLimitRefusesTheSnapshotWithoutChangingIt(t *testing.T) {
	t.Parallel()
	files := []runtime.RuntimeSnapshotFile{textFile("a.txt", 6_000), textFile("b.txt", 6_000), binaryFile("c.png", 9_000)}
	want := cloned(files)
	err := fitSnapshot(files, 10_000)
	var tooLarge *domain.SnapshotTooLarge
	if !errors.As(err, &tooLarge) || domain.Safe(err).Code != domain.InvalidInput {
		t.Fatalf("error = %v", err)
	}
	if !reflect.DeepEqual(files, want) {
		t.Fatal("a refused snapshot was changed")
	}
}

func TestTheSnapshotLimitIsFortyEightMiBOfEncodedJSON(t *testing.T) {
	t.Parallel()
	const mib = 1024 * 1024
	files := []runtime.RuntimeSnapshotFile{textFile("docs/all.txt", 40*mib)}
	for i := 0; i < 6; i++ {
		files = append(files, binaryFile(fmt.Sprintf("img/%d.png", i), 2*mib-i*1024))
	}
	if err := FitSnapshot(files); err != nil {
		t.Fatal(err)
	}
	size := encodedJSON(t, files)
	if size > SnapshotMaxBytes || SnapshotMaxBytes != 48*mib {
		t.Fatalf("the fitted snapshot takes %d bytes of %d", size, SnapshotMaxBytes)
	}
	if got := omittedPaths(files); !reflect.DeepEqual(got, []string{"img/0.png", "img/1.png", "img/2.png"}) {
		t.Fatalf("left out %v", got)
	}
	if byPath(files, "docs/all.txt").Content == nil {
		t.Fatal("the text lost its content")
	}
	var size2 SnapshotSize
	for i := 0; ; i++ {
		file := textFile(fmt.Sprintf("text/%02d.txt", i), 2*mib)
		if err := size2.Add(&file); err != nil {
			var tooLarge *domain.SnapshotTooLarge
			// 23 files of 2 MiB fit; the 24th, with every file's metadata, is past 48 MiB.
			if !errors.As(err, &tooLarge) || i != 23 {
				t.Fatalf("text refused at file %d with %v", i, err)
			}
			break
		}
		if i > 23 {
			t.Fatal("text past 48 MiB was never refused")
		}
	}
}
