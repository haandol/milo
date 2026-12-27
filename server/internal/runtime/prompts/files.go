package prompts

import (
	"strings"

	"github.com/haandol/milo/server/internal/contract/runtime"
)

const (
	// fileListMax bounds the paths a prompt lists, in bytes. A session reads its prompt again on every turn, so
	// a longer list costs more than the listing the model can run itself in the workspace.
	fileListMax = 40_000
	// directoryListMax bounds the paths of the directories a prompt counts files in instead.
	directoryListMax = 4_000
)

// fileNote is a listed file that is not plain text or came without its content.
type fileNote struct {
	Path   string                          `json:"path"`
	Kind   runtime.RuntimeSnapshotFileKind `json:"kind"`
	Reason *string                         `json:"reason"`
}

// fileNoteGroup are the files that share a kind and a reason.
type fileNoteGroup struct {
	Kind   runtime.RuntimeSnapshotFileKind `json:"kind"`
	Reason *string                         `json:"reason"`
	Paths  []string                        `json:"paths"`
}

type directoryCount struct {
	Path  string `json:"path"`
	Files int    `json:"files"`
}

type fileCounts struct {
	Total       int              `json:"total"`
	Directories []directoryCount `json:"directories"`
}

// listFiles are the snapshot's files without their digests: every path, and a note for each exception. When
// the paths pass fileListMax they are counted instead: the number of files under each directory down to the
// deepest level that fits directoryListMax, and the exceptions still by path, grouped by what they share.
func listFiles(files []runtime.RuntimeSnapshotFile) (listed, notes any, counted bool) {
	size := 0
	for _, f := range files {
		size += len(f.Path)
	}
	if size > fileListMax {
		return countFiles(files), groupNotes(files), true
	}
	paths, exceptions := make([]string, 0, len(files)), []fileNote{}
	for _, f := range files {
		paths = append(paths, f.Path)
		if noted(f) {
			exceptions = append(exceptions, fileNote{Path: f.Path, Kind: f.Kind, Reason: f.Reason})
		}
	}
	return paths, exceptions, false
}

func noted(f runtime.RuntimeSnapshotFile) bool {
	return f.Kind != runtime.RuntimeSnapshotFileKindText || f.Reason != nil
}

func countFiles(files []runtime.RuntimeSnapshotFile) fileCounts {
	counts := fileCounts{Total: len(files), Directories: []directoryCount{}}
	for depth := 1; ; depth++ {
		level, size, deeper := countDirectories(files, depth)
		if size > directoryListMax {
			return counts
		}
		counts.Directories = level
		if !deeper {
			return counts
		}
	}
}

// countDirectories are the directories of at most depth names in the order of their first files, the bytes
// their paths take, and whether a file lies deeper.
func countDirectories(files []runtime.RuntimeSnapshotFile, depth int) (directories []directoryCount, size int, deeper bool) {
	index := map[string]int{}
	directories = []directoryCount{}
	for _, f := range files {
		end := 0
		for level := 1; ; level++ {
			next := strings.IndexByte(f.Path[end:], '/')
			if next < 0 {
				break
			}
			if level > depth {
				deeper = true
				break
			}
			end += next
			path := f.Path[:end]
			at, known := index[path]
			if !known {
				at = len(directories)
				index[path] = at
				directories = append(directories, directoryCount{Path: path})
				size += len(path)
			}
			directories[at].Files++
			end++
		}
	}
	return directories, size, deeper
}

func groupNotes(files []runtime.RuntimeSnapshotFile) []fileNoteGroup {
	type shared struct {
		kind   runtime.RuntimeSnapshotFileKind
		reason string
		given  bool
	}
	groups, index := []fileNoteGroup{}, map[shared]int{}
	for _, f := range files {
		if !noted(f) {
			continue
		}
		key := shared{kind: f.Kind}
		if f.Reason != nil {
			key.reason, key.given = *f.Reason, true
		}
		at, known := index[key]
		if !known {
			at = len(groups)
			index[key] = at
			groups = append(groups, fileNoteGroup{Kind: f.Kind, Reason: f.Reason})
		}
		groups[at].Paths = append(groups[at].Paths, f.Path)
	}
	return groups
}
