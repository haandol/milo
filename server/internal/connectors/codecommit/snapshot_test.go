package codecommit

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"reflect"
	"testing"

	"github.com/haandol/milo/server/internal/connectors/source"
	"github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
)

func fileOf(snapshot *runtime.RuntimeSnapshot, path string) *runtime.RuntimeSnapshotFile {
	for i := range snapshot.Files {
		if snapshot.Files[i].Path == path {
			return &snapshot.Files[i]
		}
	}
	return nil
}

func TestPinsSnapshotsToTheCommitKeepsModesExcludesSensitiveFilesAndNeverReturnsAPartialTree(t *testing.T) {
	h := newHarness(t)
	ctx := context.Background()
	snapshot, err := h.adapter().Snapshot(ctx, connection(), credential, h.repo.base)
	if err != nil {
		t.Fatal(err)
	}
	var paths []string
	for _, f := range snapshot.Files {
		paths = append(paths, f.Path)
	}
	if !snapshot.Complete || !reflect.DeepEqual(paths, []string{".env", "README.md", "scripts/run.sh", "src/order.ts"}) {
		t.Fatalf("snapshot = %v %v", snapshot.Complete, paths)
	}
	if fileOf(snapshot, ".env").Content != nil {
		t.Fatal("a sensitive file kept its content")
	}
	if m := fileOf(snapshot, "scripts/run.sh").Mode; m == nil || *m != "100755" {
		t.Fatal("the executable mode was lost")
	}
	order := fileOf(snapshot, "src/order.ts")
	if order.Content == nil || *order.Content != "export const total = 1\n" || order.Kind != runtime.RuntimeSnapshotFileKindText {
		t.Fatalf("src/order.ts = %+v", order)
	}
	for _, c := range h.sent("GetFolder") {
		if c.input["commitSpecifier"] != h.repo.base {
			t.Fatalf("folder read at %v", c.input["commitSpecifier"])
		}
	}
	h.repo.before = func(name string, input map[string]any) error {
		if name == "GetFolder" && input["folderPath"] == "/src" {
			return fail("ThrottlingException")
		}
		return nil
	}
	_, err = h.adapter().Snapshot(ctx, connection(), credential, h.repo.base)
	wantCode(t, err, domain.ProviderUnavailable)
}

func TestReadsAThrottledSnapshotAgainAndKeepsItWhole(t *testing.T) {
	h := newHarness(t)
	throttled := 0
	h.repo.before = func(name string, input map[string]any) error {
		if name == "GetBlob" && throttled < 2 {
			throttled++
			return fail("ThrottlingException")
		}
		if name == "GetFolder" && input["folderPath"] == "/src" && throttled < 3 {
			throttled++
			return fail("ThrottlingException")
		}
		return nil
	}
	snapshot, err := h.adapter().Snapshot(context.Background(), connection(), credential, h.repo.base)
	if err != nil {
		t.Fatal(err)
	}
	if throttled != 3 || !snapshot.Complete || *fileOf(snapshot, "src/order.ts").Content != "export const total = 1\n" {
		t.Fatalf("throttled %d, snapshot %+v", throttled, snapshot)
	}
}

// A commit past the snapshot limit keeps every file listed and its text whole: binary files lose their content,
// the largest first, only until the snapshot fits, and keep their digest, kind and mode; a file over the per-file
// limit never counts toward it.
func TestFitsTheSnapshotLimitByLeavingOutTheLargestBinaryContent(t *testing.T) {
	h := newHarness(t)
	files := []struct {
		path string
		e    entry
	}{
		{"archive/huge.bin", entry{content: bytes.Repeat([]byte{1}, 3*1024*1024), mode: "NORMAL"}},
		{"src/app.ts", entry{content: []byte("export const app = 1\n"), mode: "NORMAL"}},
	}
	image := func(i int) []byte {
		content := bytes.Repeat([]byte{0, byte(i + 1)}, maxFileBytes/2)[:maxFileBytes-i*4096]
		copy(content, fmt.Sprintf("image %02d", i))
		return content
	}
	// Listed largest last, so the order a commit lists its files in does not decide what is left out.
	for i := 19; i >= 0; i-- {
		files = append(files, struct {
			path string
			e    entry
		}{fmt.Sprintf("img/%02d.png", 19-i), entry{content: image(i), mode: "NORMAL"}})
	}
	h.reset(files)
	snapshot, err := h.adapter().Snapshot(context.Background(), connection(), credential, h.repo.base)
	if err != nil {
		t.Fatal(err)
	}
	if !snapshot.Complete || len(snapshot.Files) != 22 {
		t.Fatalf("snapshot has %d files", len(snapshot.Files))
	}
	encoded, err := json.Marshal(snapshot)
	if err != nil || len(encoded) > source.SnapshotMaxBytes {
		t.Fatalf("the snapshot takes %d bytes (%v)", len(encoded), err)
	}
	huge := fileOf(snapshot, "archive/huge.bin")
	if huge.Content != nil || huge.Reason == nil || *huge.Reason != source.FileTooLargeReason {
		t.Fatalf("huge = %+v", huge)
	}
	if app := fileOf(snapshot, "src/app.ts"); app.Content == nil {
		t.Fatal("the text lost its content")
	}
	// img/19.png holds the largest image (index 0), img/00.png the smallest.
	var over []string
	for n := 19; n >= 0; n-- {
		file := fileOf(snapshot, fmt.Sprintf("img/%02d.png", n))
		sum := sha256.Sum256(image(19 - n))
		if file.Kind != runtime.RuntimeSnapshotFileKindBinary || file.Mode == nil || *file.Mode != runtime.The100644 ||
			file.Digest != hex.EncodeToString(sum[:]) {
			t.Fatalf("%s = %+v", file.Path, file)
		}
		if file.Content == nil {
			if *file.Reason != source.SnapshotTooLargeReason || len(over) != 19-n {
				t.Fatalf("%s left out out of order after %v", file.Path, over)
			}
			over = append(over, file.Path)
		}
	}
	if len(over) == 0 || len(over) == 20 {
		t.Fatalf("left out %v", over)
	}
}

// A commit whose text alone is past the snapshot limit makes no snapshot: the work that needs it fails with why.
func TestRefusesACommitWhoseTextAlonePassesTheSnapshotLimit(t *testing.T) {
	h := newHarness(t)
	big := bytes.Repeat([]byte("a"), 2*1024*1024)
	var files []struct {
		path string
		e    entry
	}
	for i := 0; i < 33; i++ {
		files = append(files, struct {
			path string
			e    entry
		}{fmt.Sprintf("data/part-%02d.txt", i), entry{content: big, mode: "NORMAL"}})
	}
	h.reset(files)
	snapshot, err := h.adapter().Snapshot(context.Background(), connection(), credential, h.repo.base)
	var tooLarge *domain.SnapshotTooLarge
	if snapshot != nil || !errors.As(err, &tooLarge) {
		t.Fatalf("snapshot %v, error %v", snapshot != nil, err)
	}
	wantCode(t, err, domain.InvalidInput)
}
