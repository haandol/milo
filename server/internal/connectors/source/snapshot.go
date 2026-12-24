package source

import (
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"sort"

	"github.com/haandol/milo/server/internal/connectors/values"
	"github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The fixed reasons a snapshot file carries no content or is not read as text.
const (
	SensitiveReason        = "민감한 파일은 분석에서 제외합니다."
	LinkReason             = "연결 파일은 실행·분석 범위를 별도로 확인해야 합니다."
	FileTooLargeReason     = "파일 크기가 개별 분석 한도를 초과합니다."
	SnapshotTooLargeReason = "스냅샷 전체 분석 한도를 초과합니다."
	BinaryReason           = "바이너리 의미는 별도로 검토합니다."
)

// SnapshotMaxBytes is the largest encoded size of a snapshot: what its files take as JSON in a work input. The
// work input holds at most 64 MiB; the other 16 MiB are left for the rest of the input.
const SnapshotMaxBytes = 48 * 1024 * 1024

// snapshotOverhead is what a snapshot's JSON takes besides its files: its keys, commit and flag.
const snapshotOverhead = 128

// SnapshotFile is a snapshot file with its content, base64 encoded when binary, its sha256 digest and its
// mode.
func SnapshotFile(path string, content []byte, executable bool) runtime.RuntimeSnapshotFile {
	digest := sha256.Sum256(content)
	mode := runtime.The100644
	if executable {
		mode = runtime.The100755
	}
	file := runtime.RuntimeSnapshotFile{Path: path, Digest: hex.EncodeToString(digest[:]), Mode: &mode}
	if values.IsBinary(content) {
		text, reason := base64.StdEncoding.EncodeToString(content), BinaryReason
		file.Content, file.Encoding, file.Kind, file.Reason = &text, runtime.Base64, runtime.RuntimeSnapshotFileKindBinary, &reason
	} else {
		text := string(content)
		file.Content, file.Encoding, file.Kind = &text, runtime.Utf8, runtime.RuntimeSnapshotFileKindText
	}
	return file
}

// quoted is what an optional text takes in JSON: quoted, or null.
func quoted(s *string) int {
	if s == nil {
		return len("null")
	}
	return jsjson.QuotedLength(*s)
}

// encodedSize is what one file takes in a snapshot's JSON: its entry with every key, the separator before it
// included.
func encodedSize(file *runtime.RuntimeSnapshotFile) int {
	size := len(`,{"content":,"digest":,"encoding":,"kind":,"path":,"reason":}`) + quoted(file.Content) +
		jsjson.QuotedLength(file.Digest) + jsjson.QuotedLength(string(file.Encoding)) +
		jsjson.QuotedLength(string(file.Kind)) + jsjson.QuotedLength(file.Path) + quoted(file.Reason)
	if file.Mode != nil {
		size += len(`,"mode":`) + jsjson.QuotedLength(string(*file.Mode))
	}
	return size
}

// omissible reports whether the snapshot limit may leave the file's content out: a binary file that has it.
func omissible(file *runtime.RuntimeSnapshotFile) bool {
	return file.Kind == runtime.RuntimeSnapshotFileKindBinary && file.Content != nil
}

// omit leaves a binary file's content out for the snapshot limit. Its path, kind, encoding, mode and content
// digest stay, so the file compares as the same file whether or not a snapshot kept its content.
func omit(file *runtime.RuntimeSnapshotFile) {
	reason := SnapshotTooLargeReason
	file.Content, file.Reason = nil, &reason
}

// omittedSize is what an omissible file takes once its content is left out.
func omittedSize(file *runtime.RuntimeSnapshotFile) int {
	omitted := *file
	omit(&omitted)
	return encodedSize(&omitted)
}

// SnapshotSize keeps the least a snapshot being read can take, every binary file's content left out, so an
// adapter stops reading a commit as soon as its text alone is past SnapshotMaxBytes.
type SnapshotSize struct {
	floor int
}

// Add counts a file the snapshot lists: SnapshotTooLarge once what cannot be left out is past
// SnapshotMaxBytes.
func (s *SnapshotSize) Add(file *runtime.RuntimeSnapshotFile) error {
	if s.floor == 0 {
		s.floor = snapshotOverhead
	}
	if omissible(file) {
		s.floor += omittedSize(file)
	} else {
		s.floor += encodedSize(file)
	}
	if s.floor > SnapshotMaxBytes {
		return &domain.SnapshotTooLarge{}
	}
	return nil
}

// FitSnapshot fits a commit's files in SnapshotMaxBytes. Files that already fit are left as they are.
// Otherwise binary files lose their content, the largest encoded content first and paths in UTF-16 order among
// equals, until the snapshot fits; text never does. When the text alone is past the limit nothing changes and
// the answer is SnapshotTooLarge. Which files lose their content depends only on their sizes and paths, never
// on the order they are listed in.
func FitSnapshot(files []runtime.RuntimeSnapshotFile) error {
	return fitSnapshot(files, SnapshotMaxBytes)
}

func fitSnapshot(files []runtime.RuntimeSnapshotFile, limit int) error {
	type candidate struct {
		index   int
		content int
		saving  int
	}
	total := snapshotOverhead
	candidates := []candidate{}
	saving := 0
	for i := range files {
		size := encodedSize(&files[i])
		total += size
		if omissible(&files[i]) {
			c := candidate{index: i, content: jsjson.QuotedLength(*files[i].Content), saving: size - omittedSize(&files[i])}
			candidates = append(candidates, c)
			saving += c.saving
		}
	}
	if total <= limit {
		return nil
	}
	if total-saving > limit {
		return &domain.SnapshotTooLarge{}
	}
	sort.Slice(candidates, func(a, b int) bool {
		if candidates[a].content != candidates[b].content {
			return candidates[a].content > candidates[b].content
		}
		return js.CompareUTF16(files[candidates[a].index].Path, files[candidates[b].index].Path) < 0
	})
	for _, c := range candidates {
		if total <= limit {
			break
		}
		omit(&files[c.index])
		total -= c.saving
	}
	return nil
}
