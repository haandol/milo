package workspace

import (
	"crypto/sha256"
	"encoding/base64"
	"fmt"
	"io/fs"
	"os"
	"path/filepath"
	"sort"
	"syscall"
	"time"
	"unicode/utf8"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/js"
)

// stampEntriesMax bounds the entries a stamped tree may have: hook-installed trees such as dependencies can
// be large, and beyond this many entries the round is refused.
const stampEntriesMax = 1_000_000

// stamp is an entry's identity and change state. Any write or metadata change moves its change time, which
// an unprivileged process cannot set back.
type stamp struct {
	kind         byte
	dev, ino     uint64
	size         int64
	mtime, ctime int64
	mode         uint32
	nlink        uint64
}

func stampOf(info fs.FileInfo) stamp {
	kind := byte('o')
	switch {
	case info.Mode().IsRegular():
		kind = 'f'
	case info.Mode()&fs.ModeSymlink != 0:
		kind = 'l'
	}
	s := stamp{kind: kind, size: info.Size()}
	if sys, ok := info.Sys().(*syscall.Stat_t); ok {
		s.dev, s.ino = uint64(sys.Dev), uint64(sys.Ino)
		s.mtime = int64(sys.Mtim.Sec)*1e9 + int64(sys.Mtim.Nsec)
		s.ctime = int64(sys.Ctim.Sec)*1e9 + int64(sys.Ctim.Nsec)
		s.mode, s.nlink = uint32(sys.Mode), uint64(sys.Nlink)
	}
	return s
}

// links is a file's hard link count.
func links(info fs.FileInfo) uint64 {
	if sys, ok := info.Sys().(*syscall.Stat_t); ok {
		return uint64(sys.Nlink)
	}
	return 0
}

// walk visits every entry of a workspace outside the top-level .git in a sorted depth-first walk, without
// following symbolic links. visit returns whether to descend into a directory entry.
func walk(root string, visit func(path, target string, info fs.FileInfo) (bool, error)) error {
	var each func(directory, prefix string) error
	each = func(directory, prefix string) error {
		entries, err := os.ReadDir(directory)
		if err != nil {
			return fmt.Errorf("read workspace directory: %w", err)
		}
		names := make([]string, 0, len(entries))
		for _, entry := range entries {
			if !utf8.ValidString(entry.Name()) {
				// Such a name has no repository path; it cannot be read back as one.
				return fmt.Errorf("read workspace directory: an entry name is not UTF-8")
			}
			names = append(names, entry.Name())
		}
		sort.Slice(names, func(i, j int) bool { return js.DecodedLess(names[i], names[j]) })
		for _, name := range names {
			if prefix == "" && name == ".git" {
				continue
			}
			path := name
			if prefix != "" {
				path = prefix + "/" + name
			}
			target := filepath.Join(directory, name)
			info, err := os.Lstat(target)
			if err != nil {
				return fmt.Errorf("read workspace entry: %w", err)
			}
			descend, err := visit(path, target, info)
			if err != nil {
				return err
			}
			if descend {
				if err := each(target, path); err != nil {
					return err
				}
			}
		}
		return nil
	}
	return each(root, "")
}

// racyWindow is how close to a baseline an entry's change time may be for a later write to leave it the same:
// file timestamps advance in kernel ticks (up to 10 ms), so a rewrite of the same size within the tick in which
// the entry was stamped keeps its stamp. Git calls such entries racily clean.
const racyWindow = 20 * time.Millisecond

// stamps are a baseline's entry stamps, with the content digest of each entry that changed within racyWindow
// before it was stamped: such an entry is unchanged only while its content still has that digest.
type stamps struct {
	// racy is the change time from which an entry counts as racily clean.
	racy    int64
	entries map[string]stamp
	digests map[string][sha256.Size]byte
}

// workspaceStamps stamps every non-directory entry outside .git, without validating names; it reads only the
// regular files whose change time is within racyWindow of the walk, whose digests it keeps.
func workspaceStamps(root string) (stamps, error) {
	racy := time.Now().Add(-racyWindow).UnixNano()
	result := stamps{racy: racy, entries: map[string]stamp{}, digests: map[string][sha256.Size]byte{}}
	err := walk(root, func(path, target string, info fs.FileInfo) (bool, error) {
		if !info.IsDir() {
			s := stampOf(info)
			result.entries[path] = s
			if s.kind == 'f' && (s.ctime >= racy || s.mtime >= racy) {
				if data, err := os.ReadFile(target); err == nil {
					result.digests[path] = sha256.Sum256(data)
				}
			}
		}
		if len(result.entries) > stampEntriesMax {
			return false, failure(contract.InvalidInput)
		}
		return info.IsDir(), nil
	})
	if err != nil {
		return stamps{}, err
	}
	return result, nil
}

// unchanged reports whether the entry at path, with info, is as the baseline stamped it: the same stamp, and
// for an entry stamped within racyWindow of its last change, the same content.
func (b *baseline) unchanged(path, target string, info fs.FileInfo) bool {
	before, ok := b.stamps.entries[path]
	if !ok || before != stampOf(info) {
		return false
	}
	digest, racy := b.stamps.digests[path]
	if !racy {
		if before.kind == 'f' && (before.ctime >= b.stamps.racy || before.mtime >= b.stamps.racy) {
			// Racy, but its content could not be read when stamped: read it as changed.
			return false
		}
		return true
	}
	data, err := os.ReadFile(target)
	return err == nil && sha256.Sum256(data) == digest
}

// ReadTree reads the regular files of the workspace at root. Read it only after namespace cleanup; it never
// uses candidate-reported diffs or repository-controlled Git filters. Symbolic links, special files, hard
// links, paths that are not repository paths, and trees over contract.InputMaxBytes are invalid_input.
func ReadTree(root string) (Tree, error) {
	files := Tree{}
	total := int64(0)
	err := walk(root, func(path, target string, info fs.FileInfo) (bool, error) {
		if err := repositoryPath(path); err != nil {
			return false, err
		}
		if info.Mode()&fs.ModeSymlink != 0 {
			return false, failure(contract.InvalidInput)
		}
		if info.IsDir() {
			return true, nil
		}
		if !info.Mode().IsRegular() || links(info) != 1 {
			return false, failure(contract.InvalidInput)
		}
		total += info.Size()
		if total > contract.InputMaxBytes {
			return false, failure(contract.InvalidInput)
		}
		data, err := os.ReadFile(target)
		if err != nil {
			return false, fmt.Errorf("read workspace file: %w", err)
		}
		files[path] = File{Bytes: data, Executable: info.Mode().Perm()&0o111 != 0}
		return false, nil
	})
	if err != nil {
		return nil, err
	}
	return files, nil
}

// Tree reads the workspace as ReadTree does. A workspace with a baseline yields its candidate view instead:
// entries unchanged since the baseline keep their view value (or stay out), and everything else is read and
// validated as it is.
func (w *Workspace) Tree() (Tree, error) {
	if w.baseline == nil {
		return ReadTree(w.Path)
	}
	files := Tree{}
	present := map[string]struct{}{}
	total := int64(0)
	err := walk(w.Path, func(path, target string, info fs.FileInfo) (bool, error) {
		if info.IsDir() {
			return true, nil
		}
		present[path] = struct{}{}
		if len(present) > stampEntriesMax {
			return false, failure(contract.InvalidInput)
		}
		if w.baseline.unchanged(path, target, info) {
			if kept, ok := w.baseline.view[path]; ok {
				total += int64(len(kept.Bytes))
				files[path] = kept
			}
			return false, nil
		}
		if err := repositoryPath(path); err != nil {
			return false, err
		}
		if !info.Mode().IsRegular() || links(info) != 1 {
			return false, failure(contract.InvalidInput)
		}
		total += info.Size()
		if total > contract.InputMaxBytes {
			return false, failure(contract.InvalidInput)
		}
		data, err := os.ReadFile(target)
		if err != nil {
			return false, fmt.Errorf("read workspace file: %w", err)
		}
		files[path] = File{Bytes: data, Executable: info.Mode().Perm()&0o111 != 0}
		return false, nil
	})
	if err != nil {
		return nil, err
	}
	// A view entry that was absent at the baseline (a hook removed it) and is still absent keeps its value.
	for path, file := range w.baseline.view {
		_, now := present[path]
		if _, then := w.baseline.stamps.entries[path]; !now && !then {
			total += int64(len(file.Bytes))
			files[path] = file
		}
	}
	if total > contract.InputMaxBytes {
		return nil, failure(contract.InvalidInput)
	}
	return files, nil
}

// Changes are the round's file changes against the base snapshot, in path order: a removed file has null
// content, and a changed or added file holds its content as UTF-8 text, or as base64 when it holds a NUL
// byte or is not valid UTF-8, with its execute bit. A round that leaves a path the snapshot could not
// materialize, or a changed file over ChangeContentMax bytes, is invalid_input.
func (w *Workspace) Changes() ([]contract.Change, error) {
	changes, _, err := w.ChangesAndTree()
	return changes, err
}

// ChangesAndTree are Changes and the Tree they were taken from, read in one walk of the workspace.
func (w *Workspace) ChangesAndTree() ([]contract.Change, Tree, error) {
	current, err := w.Tree()
	if err != nil {
		return nil, nil, err
	}
	changes, err := w.changesFrom(current)
	if err != nil {
		return nil, nil, err
	}
	return changes, current, nil
}

// changesFrom are the changes from the original files to current.
func (w *Workspace) changesFrom(current Tree) ([]contract.Change, error) {
	union := map[string]struct{}{}
	for path := range w.Original {
		union[path] = struct{}{}
	}
	for path := range current {
		union[path] = struct{}{}
	}
	paths := make([]string, 0, len(union))
	for path := range union {
		paths = append(paths, path)
	}
	sort.Slice(paths, func(i, j int) bool { return js.DecodedLess(paths[i], paths[j]) })
	changes := []contract.Change{}
	for _, path := range paths {
		if _, missing := w.Unavailable[path]; missing {
			return nil, failure(contract.InvalidInput)
		}
		before, existed := w.Original[path]
		after, exists := current[path]
		if !exists {
			changes = append(changes, contract.Change{Path: path, Content: nil, Encoding: contract.Utf8})
			continue
		}
		if existed && before.same(after) {
			continue
		}
		if len(after.Bytes) > ChangeContentMax {
			return nil, failure(contract.InvalidInput)
		}
		content, encoding := string(after.Bytes), contract.Utf8
		if binary(after.Bytes) {
			content, encoding = base64.StdEncoding.EncodeToString(after.Bytes), contract.Base64
		}
		executable := after.Executable
		changes = append(changes, contract.Change{
			Path:       path,
			Content:    &content,
			Encoding:   encoding,
			Executable: &executable,
		})
	}
	return changes, nil
}

// binary reports whether data cannot be carried as UTF-8 text: it holds a NUL byte or is not valid UTF-8.
func binary(data []byte) bool {
	for _, b := range data {
		if b == 0 {
			return true
		}
	}
	return !utf8.Valid(data)
}
