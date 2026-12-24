package workspace

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"os"
	"path/filepath"
	"reflect"
	"sort"
	"testing"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
)

// sha is the fixtures' commit identity for a label: the first 40 hex digits of its SHA-256.
func sha(text string) string { return digest(text)[:40] }

func digest(text string) string {
	sum := sha256.Sum256([]byte(text))
	return hex.EncodeToString(sum[:])
}

// snapshot is a complete source snapshot of text files, listed in path order.
func snapshot(files map[string]string, sourceSHA string) contract.RuntimeSnapshot {
	paths := make([]string, 0, len(files))
	for path := range files {
		paths = append(paths, path)
	}
	sort.Strings(paths)
	listed := make([]contract.RuntimeSnapshotFile, 0, len(paths))
	for _, path := range paths {
		content := files[path]
		listed = append(listed, contract.RuntimeSnapshotFile{
			Path:     path,
			Content:  &content,
			Digest:   digest(content),
			Encoding: contract.Utf8,
			Kind:     contract.RuntimeSnapshotFileKindText,
		})
	}
	return contract.RuntimeSnapshot{SHA: sourceSHA, Complete: true, Files: listed}
}

func text(content string) *string { return &content }

func flag(value bool) *bool { return &value }

func readText(t *testing.T, path string) string {
	t.Helper()
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatalf("read %s: %v", path, err)
	}
	return string(data)
}

func writeText(t *testing.T, path, content string) {
	t.Helper()
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(path, []byte(content), 0o644); err != nil {
		t.Fatal(err)
	}
}

func assertMissing(t *testing.T, path string) {
	t.Helper()
	if _, err := os.Lstat(path); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("%s still exists (%v)", path, err)
	}
}

func assertCode(t *testing.T, err error, code contract.RuntimeError) {
	t.Helper()
	var failure *Error
	if !errors.As(err, &failure) || failure.Code != code {
		t.Fatalf("error = %v, want runtime failure %s", err, code)
	}
}

func assertEqual[T any](t *testing.T, got, want T) {
	t.Helper()
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("got %#v\nwant %#v", got, want)
	}
}

func background() context.Context { return context.Background() }
