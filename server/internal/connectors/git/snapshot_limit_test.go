package git

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"testing"

	"github.com/haandol/milo/server/internal/connectors/internal/gittest"
	"github.com/haandol/milo/server/internal/connectors/source"
	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
)

// imageBytes is the content of the fixture's i-th image: binary, 2 MiB less 4 KiB per index, distinct per index.
func imageBytes(i int) []byte {
	content := bytes.Repeat([]byte{0, byte(i + 1)}, MaxFileBytes/2)[:MaxFileBytes-i*4096]
	copy(content, fmt.Sprintf("image %02d", i))
	return content
}

func writeSeed(t *testing.T, seed, path string, content []byte) {
	t.Helper()
	full := filepath.Join(seed, path)
	if err := os.MkdirAll(filepath.Dir(full), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(full, content, 0o644); err != nil {
		t.Fatal(err)
	}
}

func snapshotJSON(t *testing.T, snapshot *runtime.RuntimeSnapshot) []byte {
	t.Helper()
	var out bytes.Buffer
	encoder := json.NewEncoder(&out)
	encoder.SetEscapeHTML(false)
	if err := encoder.Encode(snapshot); err != nil {
		t.Fatal(err)
	}
	return bytes.TrimSuffix(out.Bytes(), []byte("\n"))
}

// A commit of 20 images of about 2 MiB (53 MiB as base64) and text fits the snapshot limit by leaving out the
// largest images' content only; the same commit reads the same every time, and a publication on it keeps the
// images it left out exactly as the base has them.
func TestSnapshotLeavesOutTheLargestImagesToFitTheLimitAndPublicationKeepsThem(t *testing.T) {
	const images = 20
	f := repository(t, func(seed string) {
		for i := 0; i < images; i++ {
			writeSeed(t, seed, fmt.Sprintf("site-images/%02d.png", i), imageBytes(i))
		}
		writeSeed(t, seed, "src/app.ts", []byte("export const app = 1\n"))
		writeSeed(t, seed, "big.txt", bytes.Repeat([]byte("x"), MaxFileBytes+1))
		gittest.Git(t, seed, "add", "--all")
	})
	read := func() *runtime.RuntimeSnapshot {
		listed, err := f.repository.Snapshot(context.Background(), f.connection, source.Credential{Token: "fixture-only"}, f.remote.Base)
		if err != nil {
			t.Fatal(err)
		}
		return listed
	}
	listed := read()
	encoded := snapshotJSON(t, listed)
	if !listed.Complete || len(encoded) > source.SnapshotMaxBytes {
		t.Fatalf("complete %v, %d encoded bytes", listed.Complete, len(encoded))
	}
	if again := snapshotJSON(t, read()); !bytes.Equal(again, encoded) {
		t.Fatal("the same commit read differently")
	}
	byPath := map[string]runtime.RuntimeSnapshotFile{}
	for _, file := range listed.Files {
		byPath[file.Path] = file
	}
	if len(byPath) != images+4 {
		t.Fatalf("listed %d files", len(byPath))
	}
	// The left-out images are the largest ones, the fewest that fit, and keep their identity.
	left := 0
	for i := 0; i < images; i++ {
		file := byPath[fmt.Sprintf("site-images/%02d.png", i)]
		sum := sha256.Sum256(imageBytes(i))
		if file.Kind != runtime.RuntimeSnapshotFileKindBinary || file.Encoding != runtime.Base64 || file.Mode == nil ||
			*file.Mode != runtime.The100644 || file.Digest != hex.EncodeToString(sum[:]) || file.Reason == nil {
			t.Fatalf("%s = %+v", file.Path, file)
		}
		if file.Content == nil {
			if i != left || *file.Reason != source.SnapshotTooLargeReason {
				t.Fatalf("%s left out out of order (%d before it), reason %q", file.Path, left, *file.Reason)
			}
			left++
		}
	}
	if left == 0 || left == images {
		t.Fatalf("%d images left out", left)
	}
	restored := *listed
	restored.Files = slices.Clone(listed.Files)
	for i, file := range restored.Files {
		if file.Path == fmt.Sprintf("site-images/%02d.png", left-1) {
			content := string(snapshotContent(t, f, file.Path))
			restored.Files[i].Content = &content
		}
	}
	if size := len(snapshotJSON(t, &restored)); size <= source.SnapshotMaxBytes {
		t.Fatalf("keeping the smallest left-out image also fits (%d bytes)", size)
	}
	if app := byPath["src/app.ts"]; app.Content == nil || *app.Content != "export const app = 1\n" {
		t.Fatalf("src/app.ts = %+v", app)
	}
	if big := byPath["big.txt"]; big.Content != nil || big.Reason == nil || *big.Reason != source.FileTooLargeReason {
		t.Fatalf("big.txt = %+v", big)
	}
	// A candidate never names a file the snapshot left out; publishing its changes keeps every left-out file.
	head := f.publish([]cstore.FileChange{change("src/app.ts", "export const app = 2\n")}, nil, nil)
	for path, file := range byPath {
		if file.Content != nil || path == "src/app.ts" {
			continue
		}
		if base, published := f.git("rev-parse", f.remote.Base+":"+path), f.git("rev-parse", head+":"+path); base != published {
			t.Fatalf("%s is %s in the published commit, %s in the base", path, published, base)
		}
	}
	if mode := f.git("ls-tree", head, "--", "site-images/00.png"); mode[:6] != "100644" {
		t.Fatalf("site-images/00.png is %q in the published commit", mode)
	}
}

// snapshotContent is the base64 content the snapshot would hold for a binary file of the fixture.
func snapshotContent(t *testing.T, f *fixture, path string) []byte {
	t.Helper()
	var i int
	if _, err := fmt.Sscanf(filepath.Base(path), "%02d.png", &i); err != nil {
		t.Fatal(err)
	}
	return []byte(*source.SnapshotFile(path, imageBytes(i), false).Content)
}

func TestSnapshotRefusesACommitWhoseTextAlonePassesTheLimit(t *testing.T) {
	f := repository(t, func(seed string) {
		for i := 0; i < 25; i++ {
			text := bytes.Repeat([]byte{byte('a' + i)}, MaxFileBytes)
			writeSeed(t, seed, fmt.Sprintf("generated/%02d.txt", i), text)
		}
		writeSeed(t, seed, "logo.png", imageBytes(0))
		gittest.Git(t, seed, "add", "--all")
	})
	listed, err := f.repository.Snapshot(context.Background(), f.connection, source.Credential{Token: "fixture-only"}, f.remote.Base)
	var tooLarge *domain.SnapshotTooLarge
	if listed != nil || !errors.As(err, &tooLarge) || code(err) != domain.InvalidInput {
		t.Fatalf("snapshot %v, error %v", listed != nil, err)
	}
}
