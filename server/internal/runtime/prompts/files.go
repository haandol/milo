package prompts

import (
	"iter"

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

// fileListing is a snapshot's files as a prompt lists them.
type fileListing struct {
	// files are the paths, or their fileCounts when the paths pass fileListMax.
	files any
	// notes are the exceptions: each by itself, or grouped by what they share when the files are counted.
	notes   any
	counted bool
}

// listFiles are the snapshot's files without their digests: every path, and a note for each exception. When
// the paths pass fileListMax they are counted instead: the number of files under each directory down to the
// deepest level that fits directoryListMax, and the exceptions still by path, grouped by what they share.
func listFiles(files []runtime.RuntimeSnapshotFile) fileListing {
	size := 0
	for _, f := range files {
		size += len(f.Path)
	}
	if size > fileListMax {
		return fileListing{files: countFiles(files), notes: groupNotes(files), counted: true}
	}
	paths, notes := make([]string, 0, len(files)), []fileNote{}
	for _, f := range files {
		paths = append(paths, f.Path)
		if noted(f) {
			notes = append(notes, fileNote{Path: f.Path, Kind: f.Kind, Reason: f.Reason})
		}
	}
	return fileListing{files: paths, notes: notes}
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
		level := 0
		for path := range directoriesOf(f.Path) {
			if level++; level > depth {
				deeper = true
				break
			}
			at, known := index[path]
			if !known {
				at = len(directories)
				index[path] = at
				directories = append(directories, directoryCount{Path: path})
				size += len(path)
			}
			directories[at].Files++
		}
	}
	return directories, size, deeper
}

// directoriesOf are the directories a file's path lies in, the topmost first.
func directoriesOf(path string) iter.Seq[string] {
	return func(yield func(string) bool) {
		for i := range len(path) {
			if path[i] == '/' && !yield(path[:i]) {
				return
			}
		}
	}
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
