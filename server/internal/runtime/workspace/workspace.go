// Package workspace prepares a round's Git workspace from the fixed source snapshot and reads back what the
// round changed.
//
// A workspace is materialized with Git that runs no hooks, filters, inherited configuration or global ignore
// rules, so repository content cannot run code or rewrite what is read back. Its tree is always read from
// the file system after the round, never from candidate-reported diffs. The package also keeps one request's
// workspace in session storage as a cache reused across that request's rounds (OpenRound, CloseRound,
// DiscardCache).
package workspace

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"errors"
	"fmt"
	"io/fs"
	"os"
	"path/filepath"
	"strings"
	"time"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/runtime/process"
)

// ChangeContentMax is the most UTF-16 code units a file change's content may have, the contract's bound on
// a change and on one changed file a round may return.
const ChangeContentMax = 4_000_000

// pathMax is the most UTF-16 code units a repository path may have.
const pathMax = 2000

// gitTimeout is each Git command's deadline.
const gitTimeout = 15 * time.Second

// gitPath is the image's Git; the workspace never resolves Git through PATH.
const gitPath = "/usr/bin/git"

// Error is a workspace the runtime refused or could not settle, with the runtime contract's error code. Its
// message is the code alone, so it never carries file content, command output or paths.
type Error struct {
	Code contract.RuntimeError
	Err  error
}

func (e *Error) Error() string { return string(e.Code) }

// Unwrap returns the cause, for errors.Is and errors.As; it is never meant for logs.
func (e *Error) Unwrap() error { return e.Err }

func failure(code contract.RuntimeError) error { return &Error{Code: code} }

// isRuntimeFailure reports whether err is a refusal with a runtime error code rather than a storage failure.
func isRuntimeFailure(err error) bool {
	var own *Error
	var proc *process.Error
	return errors.As(err, &own) || errors.As(err, &proc)
}

// File is one regular file of a tree: its bytes and whether any execute bit is set.
type File struct {
	Bytes      []byte
	Executable bool
}

func (f File) same(other File) bool {
	return f.Executable == other.Executable && bytes.Equal(f.Bytes, other.Bytes)
}

// Tree is the regular files of a workspace outside .git, by repository path.
type Tree map[string]File

// Paths lists the tree's paths in the order of a sorted depth-first walk of the workspace.
func (t Tree) Paths() []string {
	paths := make([]string, 0, len(t))
	for path := range t {
		paths = append(paths, path)
	}
	sortWalkOrder(paths)
	return paths
}

// SameTree reports whether a and b hold the same paths with the same bytes and modes.
func SameTree(a, b Tree) bool { return len(a) == len(b) && UnchangedSource(a, b) }

// UnchangedSource reports whether every file of before is still in after with the same bytes and mode. Build
// artifacts may be added; registered checks cannot rewrite any source they were meant to verify.
func UnchangedSource(before, after Tree) bool {
	for path, file := range before {
		next, ok := after[path]
		if !ok || !file.same(next) {
			return false
		}
	}
	return true
}

// Workspace is one round's task workspace and the fixed start point it was made from.
type Workspace struct {
	// Path is the workspace directory.
	Path string
	// Original is the base snapshot's materialized files.
	Original Tree
	// Unavailable holds the base snapshot's paths it cannot materialize (no content, symlinks, submodules);
	// a round that leaves any of them is refused.
	Unavailable map[string]struct{}
	// baseline is set once something other than Codex changed the tree (workspace hooks before Codex, trusted
	// checks between turns): every entry's stamp at that moment and the candidate view to keep. An entry
	// whose stamp is unchanged since keeps its view value, so a file only a hook or a check changed never
	// enters the candidate, while anything Codex touches afterwards is read as it is.
	baseline *baseline
}

type baseline struct {
	stamps stamps
	view   Tree
}

// Rebase makes the current tree the new baseline with view as its candidate view: what changed since view
// was taken (by a hook or a trusted check) stays out of later candidate trees and changes.
func (w *Workspace) Rebase(view Tree) error {
	stamps, err := workspaceStamps(w.Path)
	if err != nil {
		return err
	}
	w.baseline = &baseline{stamps: stamps, view: view}
	return nil
}

// repositoryPath refuses a path that is not a relative repository path, or that names .git in any case.
func repositoryPath(path string) error {
	if !validPath(path) {
		return failure(contract.InvalidInput)
	}
	for _, part := range strings.Split(path, "/") {
		if strings.ToLower(part) == ".git" {
			return failure(contract.InvalidInput)
		}
	}
	return nil
}

// validPath is the contract's repository path: 1 to 2000 UTF-16 code units, relative, without backslashes,
// empty, "." or ".." segments, or control characters.
func validPath(path string) bool {
	if length := jsjson.DecodedLength(path); length < 1 || length > pathMax {
		return false
	}
	if strings.HasPrefix(path, "/") || strings.Contains(path, "\\") {
		return false
	}
	for _, part := range strings.Split(path, "/") {
		if part == "" || part == "." || part == ".." {
			return false
		}
	}
	for _, r := range path {
		if r < 32 {
			return false
		}
	}
	return true
}

// validChange is the contract's file change.
func validChange(change contract.Change) bool {
	if !validPath(change.Path) {
		return false
	}
	if change.Encoding != contract.Utf8 && change.Encoding != contract.Base64 {
		return false
	}
	return change.Content == nil || jsjson.DecodedLength(*change.Content) <= ChangeContentMax
}

// contentBytes decodes content; base64 content must be canonical standard base64.
func contentBytes(content string, encoding contract.EEncoding) ([]byte, error) {
	if encoding != contract.Base64 {
		return []byte(content), nil
	}
	decoded, err := base64.StdEncoding.DecodeString(content)
	if err != nil || base64.StdEncoding.EncodeToString(decoded) != content {
		return nil, failure(contract.InvalidInput)
	}
	return decoded, nil
}

// start is the fixed start point as files: the base snapshot (original), the paths it cannot materialize,
// and the tree the base commit plus the changes yields (expected, in the order its paths were first named).
type start struct {
	original    Tree
	originalAt  []string
	unavailable map[string]struct{}
	missingAt   []string
	expected    Tree
	expectedAt  []string
}

// startTree validates the whole start point. Materialization and reuse both go through it.
func startTree(snapshot contract.RuntimeSnapshot, changes []contract.Change) (start, error) {
	s := start{original: Tree{}, unavailable: map[string]struct{}{}, expected: Tree{}}
	total := 0
	for _, file := range snapshot.Files {
		if err := repositoryPath(file.Path); err != nil {
			return start{}, err
		}
		_, known := s.original[file.Path]
		if _, missing := s.unavailable[file.Path]; known || missing {
			return start{}, failure(contract.InvalidInput)
		}
		if file.Content == nil || file.Kind == contract.Symlink || file.Kind == contract.Submodule {
			s.unavailable[file.Path] = struct{}{}
			s.missingAt = append(s.missingAt, file.Path)
			continue
		}
		data, err := contentBytes(*file.Content, file.Encoding)
		if err != nil {
			return start{}, err
		}
		total += len(data)
		sum := sha256.Sum256(data)
		if total > contract.InputMaxBytes || hex.EncodeToString(sum[:]) != file.Digest {
			return start{}, failure(contract.InvalidInput)
		}
		s.original[file.Path] = File{Bytes: data, Executable: file.Mode != nil && *file.Mode == contract.The100755}
		s.originalAt = append(s.originalAt, file.Path)
	}
	for path, file := range s.original {
		s.expected[path] = file
	}
	s.expectedAt = append([]string(nil), s.originalAt...)
	changed := map[string]struct{}{}
	for _, change := range changes {
		if !validChange(change) {
			return start{}, failure(contract.InvalidInput)
		}
		if err := repositoryPath(change.Path); err != nil {
			return start{}, err
		}
		_, seen := changed[change.Path]
		if _, missing := s.unavailable[change.Path]; seen || missing {
			return start{}, failure(contract.InvalidInput)
		}
		changed[change.Path] = struct{}{}
		if change.Content == nil {
			delete(s.expected, change.Path)
			continue
		}
		data, err := contentBytes(*change.Content, change.Encoding)
		if err != nil {
			return start{}, err
		}
		executable := s.original[change.Path].Executable
		if change.Executable != nil {
			executable = *change.Executable
		}
		if _, ok := s.original[change.Path]; !ok {
			s.expectedAt = append(s.expectedAt, change.Path)
		}
		s.expected[change.Path] = File{Bytes: data, Executable: executable}
	}
	return s, nil
}

// safeGit runs Git in a task workspace without hooks, filters, inherited configuration or global ignore
// rules, and returns its standard output. A Git that never confirmed its end is outcome_unknown; one that
// failed is tool_unavailable.
func safeGit(ctx context.Context, dir string, args ...string) (string, error) {
	result, err := process.Run(ctx, gitPath, append([]string{
		"-c", "init.templateDir=",
		"-c", "core.hooksPath=/dev/null",
		"-c", "core.fsmonitor=false",
		"-c", "core.attributesFile=/dev/null",
		"-c", "core.excludesFile=/dev/null",
		"-c", "core.autocrlf=false",
		"-c", "commit.gpgSign=false",
		"-c", "user.name=Milo",
		"-c", "user.email=milo@localhost",
	}, args...), process.Options{
		Dir:     dir,
		Timeout: gitTimeout,
		Env:     map[string]string{"GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": "/dev/null", "GIT_TERMINAL_PROMPT": "0"},
	})
	if err != nil {
		var refused *process.Error
		if errors.As(err, &refused) {
			return "", &Error{Code: refused.Code, Err: err}
		}
		return "", fmt.Errorf("run git: %w", err)
	}
	if !result.Terminated {
		return "", failure(contract.RuntimeErrorOutcomeUnknown)
	}
	if result.Code == nil || *result.Code != 0 {
		return "", failure(contract.ToolUnavailable)
	}
	return result.Stdout, nil
}

// Prepare materializes the fixed start point in root/workspace: the base snapshot committed as one commit,
// with changes applied on top of it in the working tree. The workspace has no remote, Git hooks, credential
// helper or inherited Git configuration. The whole start point is validated before anything is written;
// a start point that does not match the contract is invalid_input, and a cancelled context is cancelled.
func Prepare(
	ctx context.Context,
	root string,
	snapshot contract.RuntimeSnapshot,
	changes []contract.Change,
) (*Workspace, error) {
	s, err := startTree(snapshot, changes)
	if err != nil {
		return nil, err
	}
	path, err := writeStart(ctx, root, s)
	if err != nil {
		return nil, err
	}
	if _, err := safeGit(ctx, path, "init", "--quiet"); err != nil {
		return nil, err
	}
	// Every supplied materialized file was tracked, even if its own .gitignore now excludes it.
	if _, err := safeGit(ctx, path, "add", "--force", "--all"); err != nil {
		return nil, err
	}
	if _, err := safeGit(ctx, path, "commit", "--quiet", "--allow-empty", "-m", "Fixed source snapshot"); err != nil {
		return nil, err
	}
	if err := applyChanges(path, changes); err != nil {
		return nil, err
	}
	return &Workspace{Path: path, Original: s.original, Unavailable: s.unavailable}, nil
}

// Materialize writes the same working tree as Prepare in root/workspace, without the repository: no .git, so
// nothing tells the base from the changes but the files themselves. It validates the start point as Prepare
// does and returns the workspace's path.
func Materialize(
	ctx context.Context,
	root string,
	snapshot contract.RuntimeSnapshot,
	changes []contract.Change,
) (string, error) {
	s, err := startTree(snapshot, changes)
	if err != nil {
		return "", err
	}
	path, err := writeStart(ctx, root, s)
	if err != nil {
		return "", err
	}
	if err := applyChanges(path, changes); err != nil {
		return "", err
	}
	return path, nil
}

// writeStart creates root/workspace and writes the start point's original files in it.
func writeStart(ctx context.Context, root string, s start) (string, error) {
	path := filepath.Join(root, "workspace")
	if err := os.Mkdir(path, 0o700); err != nil {
		return "", fmt.Errorf("create workspace: %w", err)
	}
	for _, file := range s.originalAt {
		if ctx.Err() != nil {
			return "", &Error{Code: contract.RuntimeErrorCancelled, Err: ctx.Err()}
		}
		materialized := s.original[file]
		mode := os.FileMode(0o644)
		if materialized.Executable {
			mode = 0o755
		}
		if err := writeNew(filepath.Join(path, file), materialized.Bytes, mode); err != nil {
			return "", err
		}
	}
	return path, nil
}

// applyChanges writes the changes over the start point's files in the working tree at path.
func applyChanges(path string, changes []contract.Change) error {
	for _, change := range changes {
		destination := filepath.Join(path, change.Path)
		if change.Content == nil {
			if err := removeFile(destination); err != nil {
				return err
			}
			continue
		}
		data, err := contentBytes(*change.Content, change.Encoding)
		if err != nil {
			return err
		}
		if err := os.MkdirAll(filepath.Dir(destination), 0o777); err != nil {
			return fmt.Errorf("create change directory: %w", err)
		}
		if err := os.WriteFile(destination, data, 0o666); err != nil {
			return fmt.Errorf("write change: %w", err)
		}
		if change.Executable != nil {
			mode := os.FileMode(0o644)
			if *change.Executable {
				mode = 0o755
			}
			if err := os.Chmod(destination, mode); err != nil {
				return fmt.Errorf("set change mode: %w", err)
			}
		}
	}
	return nil
}

// writeNew writes a file that must not exist yet, creating its directories.
func writeNew(path string, data []byte, mode os.FileMode) error {
	if err := os.MkdirAll(filepath.Dir(path), 0o777); err != nil {
		return fmt.Errorf("create snapshot directory: %w", err)
	}
	file, err := os.OpenFile(path, os.O_WRONLY|os.O_CREATE|os.O_EXCL, mode)
	if err != nil {
		return fmt.Errorf("create snapshot file: %w", err)
	}
	if _, err := file.Write(data); err != nil {
		file.Close()
		return fmt.Errorf("write snapshot file: %w", err)
	}
	if err := file.Close(); err != nil {
		return fmt.Errorf("write snapshot file: %w", err)
	}
	return nil
}

// removeFile removes a file if it is there; a directory in its place is an error.
func removeFile(path string) error {
	info, err := os.Lstat(path)
	if errors.Is(err, fs.ErrNotExist) {
		return nil
	}
	if err == nil && info.IsDir() {
		return fmt.Errorf("remove change: %w", &fs.PathError{Op: "remove", Path: path, Err: errors.New("is a directory")})
	}
	if err == nil {
		err = os.Remove(path)
	}
	if err != nil && !errors.Is(err, fs.ErrNotExist) {
		return fmt.Errorf("remove change: %w", err)
	}
	return nil
}

// Reuse reuses the workspace at path that an earlier round of the same request left in session storage. It
// reports false when the workspace is not exactly the fixed start point: every file of the base commit plus
// changes with the same bytes and mode, nothing the start point removes, and no other file Git would track.
// What the start point's ignore rules exclude (installed dependencies, build output) stays as the cache. The
// candidate view is the start point itself, so a cached file enters the candidate only if Codex changes it.
func Reuse(
	ctx context.Context,
	path string,
	snapshot contract.RuntimeSnapshot,
	changes []contract.Change,
) (*Workspace, bool, error) {
	s, err := startTree(snapshot, changes)
	if err != nil {
		return nil, false, err
	}
	for _, file := range s.expectedAt {
		want, ok := s.expected[file]
		if !ok {
			continue
		}
		if ctx.Err() != nil {
			return nil, false, &Error{Code: contract.RuntimeErrorCancelled, Err: ctx.Err()}
		}
		target := filepath.Join(path, file)
		info, err := os.Lstat(target)
		if err != nil || !info.Mode().IsRegular() || links(info) != 1 || info.Size() != int64(len(want.Bytes)) {
			return nil, false, nil
		}
		data, err := os.ReadFile(target)
		if err != nil {
			return nil, false, fmt.Errorf("read cached file: %w", err)
		}
		if !bytes.Equal(data, want.Bytes) || (info.Mode().Perm()&0o111 != 0) != want.Executable {
			return nil, false, nil
		}
	}
	for _, file := range append(append([]string(nil), s.originalAt...), s.missingAt...) {
		if _, kept := s.expected[file]; kept {
			continue
		}
		if _, err := os.Lstat(filepath.Join(path, file)); err == nil {
			return nil, false, nil
		}
	}
	untracked, err := safeGit(ctx, path, "ls-files", "--others", "--exclude-standard", "-z")
	if err != nil {
		return nil, false, err
	}
	for _, file := range strings.Split(untracked, "\x00") {
		if _, kept := s.expected[file]; file != "" && !kept {
			return nil, false, nil
		}
	}
	stamps, err := workspaceStamps(path)
	if err != nil {
		return nil, false, err
	}
	return &Workspace{
		Path:        path,
		Original:    s.original,
		Unavailable: s.unavailable,
		baseline:    &baseline{stamps: stamps, view: s.expected},
	}, true, nil
}
