// Package git reads and publishes repositories with the git command, only in controller-owned bare
// repositories: the system and global configuration are not read, hooks never run, the file protocol is
// refused and redirects are not followed, so candidate configuration and hooks never execute.
package git

import (
	"bytes"
	"context"
	"encoding/base64"
	"errors"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"time"

	"github.com/haandol/milo/server/internal/connectors/source"
	"github.com/haandol/milo/server/internal/connectors/values"
	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

const (
	// Timeout bounds one git command; it is killed past it.
	Timeout = 120 * time.Second
	// MaxOutputBytes bounds one git command's output; it is killed past it.
	MaxOutputBytes = 64 * 1024 * 1024
	// MaxFileBytes is the largest file a snapshot keeps the content of.
	MaxFileBytes = 2 * 1024 * 1024
)

type limitedBuffer struct {
	bytes.Buffer
	exceeded bool
	kill     func()
}

func (b *limitedBuffer) Write(p []byte) (int, error) {
	if b.exceeded {
		return len(p), nil
	}
	if b.Len()+len(p) > MaxOutputBytes {
		b.exceeded = true
		b.kill()
		return len(p), nil
	}
	return b.Buffer.Write(p)
}

// commandTimeout is Timeout, shorter in tests.
var commandTimeout = Timeout

// run runs git in cwd with a fixed environment: PATH and LANG only, no system or global configuration, no
// terminal prompt, hooks pointed at /dev/null and, with a credential, its HTTP basic authorization as an extra
// header. A git that cannot start is tool_unavailable; a failure, a timeout or too much output is
// provider_unavailable.
func run(ctx context.Context, cwd string, args []string, credential *source.Credential, input []byte) ([]byte, error) {
	return execute(ctx, cwd, args, credential, input, io.Discard)
}

// execute is run with git's diagnostics written to stderr.
func execute(ctx context.Context, cwd string, args []string, credential *source.Credential, input []byte, stderr io.Writer) ([]byte, error) {
	env := []string{
		"PATH=" + os.Getenv("PATH"),
		"LANG=C.UTF-8",
		"GIT_CONFIG_NOSYSTEM=1",
		"GIT_CONFIG_GLOBAL=/dev/null",
		"GIT_TERMINAL_PROMPT=0",
	}
	if credential != nil {
		env = append(env, "GIT_CONFIG_COUNT=2")
	} else {
		env = append(env, "GIT_CONFIG_COUNT=1")
	}
	env = append(env, "GIT_CONFIG_KEY_0=core.hooksPath", "GIT_CONFIG_VALUE_0=/dev/null")
	if credential != nil {
		username := credential.Username
		if username == "" {
			username = "oauth2"
		}
		basic := base64.StdEncoding.EncodeToString([]byte(jsjson.WellFormed(username + ":" + credential.Token)))
		env = append(env, "GIT_CONFIG_KEY_1=http.extraHeader", "GIT_CONFIG_VALUE_1=Authorization: Basic "+basic)
	}
	ctx, cancel := context.WithTimeout(ctx, commandTimeout)
	defer cancel()
	command := exec.CommandContext(ctx, "git", append([]string{"-c", "protocol.file.allow=never", "-c", "http.followRedirects=false"}, args...)...)
	command.Dir = cwd
	command.Env = env
	command.Stdin = bytes.NewReader(input)
	command.Stderr = stderr
	output := &limitedBuffer{kill: cancel}
	command.Stdout = output
	if err := command.Start(); err != nil {
		return nil, domain.NewError(domain.ToolUnavailable)
	}
	err := command.Wait()
	if err != nil || output.exceeded || ctx.Err() != nil {
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	return output.Bytes(), nil
}

// Repository fetches repositories from allowed hosts into temporary bare repositories, only as much history
// as each operation needs.
type Repository struct {
	allowedHosts []string
	// Remote substitutes the transport address of a connection's repository, for a local remote; nil uses
	// the connection's clone URL, which must be https without credentials on an allowed host.
	Remote func(connection cstore.SourceConnection) (string, error)
}

// New returns a repository reader and publisher for clone URLs on the allowed hosts.
func New(allowedHosts []string) *Repository {
	return &Repository{allowedHosts: slices.Clone(allowedHosts)}
}

func (r *Repository) url(connection cstore.SourceConnection) (string, error) {
	if r.Remote != nil {
		return r.Remote(connection)
	}
	u, err := values.ParseWebURL(connection.CloneURL)
	if err != nil {
		return "", err
	}
	if u.Scheme != "https" || u.User != nil || !slices.Contains(r.allowedHosts, u.Hostname()) {
		return "", domain.NewError(domain.InvalidInput)
	}
	return values.Href(u), nil
}

func username(connection cstore.SourceConnection) string {
	if connection.Provider == cstore.ProviderGithub {
		return "x-access-token"
	}
	return "oauth2"
}

// session is one controller-owned bare repository whose origin is the connection's remote. A shallow session
// holds only the history its operation fetched; a full clone holds all of it.
type session struct {
	ctx        context.Context
	dir        string
	credential *source.Credential
	shallow    bool
	// wants are the refspecs the shallow fetch named, fetched again deeper when an answer needs more history.
	wants []string
}

// git runs a local command in the repository: it sends nothing and carries no credential.
func (s *session) git(args ...string) (string, error) {
	output, err := run(s.ctx, s.dir, args, nil, nil)
	if err != nil {
		return "", err
	}
	return trimmed(output), nil
}

// errRefused is a shallow fetch the server refused as a request it does not serve; it never leaves the
// package: withRepository answers it with the full clone and behind with provider_unavailable.
var errRefused = errors.New("shallow fetch refused")

// refusals are git's own messages for a server that does not serve a commit by its id or shallow history.
// Only they lead to the full clone; a network failure, a timeout or a refused credential answers its
// category after the one attempt.
var refusals = []string{
	"not our ref",
	"server does not allow request for unadvertised object",
	"does not support shallow",
}

// diagnostics keeps the start of git's diagnostics to recognize a refusal; it is never logged or answered.
type diagnostics struct{ bytes.Buffer }

func (d *diagnostics) Write(p []byte) (int, error) {
	if room := 64*1024 - d.Len(); room > 0 {
		d.Buffer.Write(p[:min(len(p), room)])
	}
	return len(p), nil
}

func (d *diagnostics) refused() bool {
	text := strings.ToLower(d.String())
	return slices.ContainsFunc(refusals, func(refusal string) bool { return strings.Contains(text, refusal) })
}

// fetch fetches wants from origin no deeper than depth commits from each, or all their history for 0. A
// fetch the server refuses is errRefused.
func (s *session) fetch(depth int, wants ...string) error {
	args := []string{"fetch", "--quiet", "--no-tags", "--no-auto-maintenance"}
	if depth > 0 {
		args = append(args, "--depth="+strconv.Itoa(depth))
	} else {
		args = append(args, "--unshallow")
	}
	stderr := &diagnostics{}
	if _, err := execute(s.ctx, s.dir, append(append(args, "origin"), wants...), s.credential, nil, stderr); err != nil {
		var public *domain.Error
		if errors.As(err, &public) && public.Code == domain.ProviderUnavailable && s.ctx.Err() == nil && stderr.refused() {
			return errRefused
		}
		return err
	}
	s.wants = wants
	return nil
}

// withRepository runs operation in a temporary bare repository holding what prepare fetched, prepare starting
// from an empty repository whose origin is the connection's remote. A server that refuses the shallow fetch
// (one that does not let a commit that no branch points to be fetched, or that cannot serve shallow history)
// gets the full clone instead, so the operation sees the same commits either way; any other failure answers
// its category without another attempt.
func (r *Repository) withRepository(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, prepare func(s *session) error, operation func(s *session) error) error {
	root, err := os.MkdirTemp("", "milo-source-")
	if err != nil {
		return err
	}
	defer os.RemoveAll(root)
	directory := filepath.Join(root, "repository.git")
	remote, err := r.url(connection)
	if err != nil {
		return err
	}
	authenticated := credential
	authenticated.Username = username(connection)
	s := &session{ctx: ctx, dir: directory, credential: &authenticated, shallow: true}
	err = func() error {
		if _, err := run(ctx, root, []string{"init", "--bare", "--quiet", "--", directory}, nil, nil); err != nil {
			return err
		}
		if _, err := s.git("config", "remote.origin.url", remote); err != nil {
			return err
		}
		return prepare(s)
	}()
	if err != nil {
		if !errors.Is(err, errRefused) {
			return err
		}
		if err := os.RemoveAll(directory); err != nil {
			return err
		}
		if _, err := run(ctx, root, []string{"clone", "--bare", "--no-local", "--no-hardlinks", "--", remote, directory}, &authenticated, nil); err != nil {
			return err
		}
		s.shallow, s.wants = false, nil
	}
	return operation(s)
}

// Deepening a shallow publication starts at firstDeepen commits and multiplies by deepenFactor; past
// maxDeepen it fetches all history.
var (
	firstDeepen  = 32
	deepenFactor = 8
	maxDeepen    = 2048
)

// behind is whether base is neither head nor in its history. Commits found in fetched history are real, so
// base found from head answers false at once; true needs every path from head checked, which a shallow
// boundary cuts. The walk from head may stop at any ancestor of base other than base, which cannot lead back
// to base, so only boundaries reached from head before base's own history leave the answer open, and both
// histories are fetched deeper until none is left.
func (s *session) behind(base, head string) (bool, error) {
	for depth := firstDeepen; ; depth *= deepenFactor {
		ahead, err := s.git("rev-list", "--max-count=1", base, "^"+head)
		if err != nil {
			return false, err
		}
		if ahead == "" || !s.shallow {
			return ahead != "", nil
		}
		// A bare repository lists its shallow boundaries in its shallow file, which a complete one lacks.
		file, err := os.ReadFile(filepath.Join(s.dir, "shallow"))
		if errors.Is(err, os.ErrNotExist) {
			return true, nil
		}
		if err != nil {
			return false, err
		}
		shallow := map[string]bool{}
		for _, line := range strings.Fields(string(file)) {
			shallow[line] = true
		}
		walked, err := s.git("rev-list", head, "^"+base)
		if err != nil {
			return false, err
		}
		open := false
		for _, commit := range strings.Fields(walked) {
			open = open || shallow[commit]
		}
		if !open {
			return true, nil
		}
		if depth > maxDeepen {
			depth = 0
		}
		if err := s.fetch(depth, s.wants...); err != nil {
			if errors.Is(err, errRefused) {
				return false, domain.NewError(domain.ProviderUnavailable)
			}
			return false, err
		}
		if depth == 0 {
			s.shallow = false
		}
	}
}

// snapshotCommit fetches the commit sha alone: its tree and files are all a snapshot reads.
func snapshotCommit(sha string) func(s *session) error {
	return func(s *session) error { return s.fetch(1, sha+":refs/milo/snapshot") }
}

var treeEntry = regexp.MustCompile(`^(\d+) (\w+) ([a-f0-9]+)\t([\s\S]+)$`)

// Snapshot lists every file of the commit sha with its content: sensitive files, symbolic links and
// submodules without content and with the reason, a file over MaxFileBytes without content, a binary file
// base64 encoded. Text and binary files carry their sha256 digest and mode. The snapshot fits
// source.SnapshotMaxBytes as source.FitSnapshot leaves binary content out; a commit whose text alone does not
// fit is domain.SnapshotTooLarge.
func (r *Repository) Snapshot(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, sha string) (*runtime.RuntimeSnapshot, error) {
	if !source.SHA.MatchString(sha) {
		return nil, domain.NewError(domain.InvalidInput)
	}
	var snapshot *runtime.RuntimeSnapshot
	err := r.withRepository(ctx, connection, credential, snapshotCommit(sha), func(s *session) error {
		dir := s.dir
		listing, err := run(ctx, dir, []string{"ls-tree", "-rz", "--full-tree", sha}, nil, nil)
		if err != nil {
			return err
		}
		files := []runtime.RuntimeSnapshotFile{}
		var size source.SnapshotSize
		for _, entry := range strings.Split(jsjson.DecodeUTF8(listing), "\x00") {
			if entry == "" {
				continue
			}
			match := treeEntry.FindStringSubmatch(entry)
			if match == nil {
				return domain.NewError(domain.ProviderUnavailable)
			}
			mode, kind, objectID, path := match[1], match[2], match[3], match[4]
			if err := source.CheckPath(path); err != nil {
				return err
			}
			sensitive := domain.IsSensitivePath(path)
			if kind == "commit" || mode == "120000" || sensitive {
				fileKind := runtime.RuntimeSnapshotFileKindText
				if kind == "commit" {
					fileKind = runtime.Submodule
				} else if mode == "120000" {
					fileKind = runtime.Symlink
				}
				reason := source.LinkReason
				if sensitive {
					reason = source.SensitiveReason
				}
				files = append(files, runtime.RuntimeSnapshotFile{Path: path, Digest: objectID, Encoding: runtime.Utf8, Kind: fileKind, Reason: &reason})
			} else if length, err := run(ctx, dir, []string{"cat-file", "-s", objectID}, nil, nil); err != nil {
				return err
			} else if values.JSNumber(jsjson.DecodeUTF8(length)) > MaxFileBytes {
				reason := source.FileTooLargeReason
				files = append(files, runtime.RuntimeSnapshotFile{Path: path, Digest: objectID, Encoding: runtime.Utf8, Kind: runtime.RuntimeSnapshotFileKindText, Reason: &reason})
			} else {
				content, err := run(ctx, dir, []string{"cat-file", "blob", objectID}, nil, nil)
				if err != nil {
					return err
				}
				files = append(files, source.SnapshotFile(path, content, mode == "100755"))
			}
			// A commit whose text alone is past the limit is refused before the rest is read.
			if err := size.Add(&files[len(files)-1]); err != nil {
				return err
			}
		}
		if err := source.FitSnapshot(files); err != nil {
			return err
		}
		snapshot = &runtime.RuntimeSnapshot{SHA: sha, Files: files, Complete: true}
		return nil
	})
	if err != nil {
		return nil, err
	}
	return snapshot, nil
}

// publicationRefs fetches the branch, when it exists, and the tested base, one commit each; behind fetches
// as much more of both histories as telling whether the base moved needs.
func publicationRefs(name, base string) func(s *session) error {
	branch := "refs/heads/" + name
	return func(s *session) error {
		listed, err := run(s.ctx, s.dir, []string{"ls-remote", "origin", branch}, s.credential, nil)
		if err != nil {
			return err
		}
		wants := []string{base + ":refs/milo/base"}
		for _, line := range strings.Split(trimmed(listed), "\n") {
			if sha, ref, found := strings.Cut(line, "\t"); found && ref == branch {
				wants = append(wants, sha+":"+branch)
			}
		}
		return s.fetch(1, wants...)
	}
}

// PublishInput is what a Git publication writes: the candidate changes over the tested base onto a Milo
// branch expected at ExpectedHead (nil for a new branch).
type PublishInput struct {
	Branch       string
	BaseSHA      string
	ExpectedHead *string
	Changes      []cstore.FileChange
	TaskID       string
}

func trimmed(output []byte) string { return jsjson.Trim(jsjson.DecodeUTF8(output)) }

// Publish pushes the tested base tree plus the candidate changes to the branch and answers the pushed
// commit. A normal fast-forward push rejects a concurrent human commit; force-push is never used. When the
// base branch moved after the branch was last published, the update commit also names the tested base as a
// parent, so the pull request compares against the current base and shows only the candidate changes.
// Cloning and building the tree send nothing; authorize runs right before the push, whose failure is
// outcome_unknown. A branch not at ExpectedHead is conflict; changes that leave the branch's tree as it is
// answer the branch's head, or not_ready for a new branch.
func (r *Repository) Publish(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, input PublishInput, authorize source.Authorize) (string, error) {
	if !source.MiloBranch.MatchString(input.Branch) || !source.SHA.MatchString(input.BaseSHA) {
		return "", domain.NewError(domain.InvalidInput)
	}
	var head string
	err := r.withRepository(ctx, connection, credential, publicationRefs(input.Branch, input.BaseSHA), func(s *session) error {
		dir, git := s.dir, s.git
		refs, err := git("for-each-ref", "--format=%(refname) %(objectname)")
		if err != nil {
			return err
		}
		var existing *string
		for _, line := range strings.Split(refs, "\n") {
			if strings.HasPrefix(line, "refs/heads/"+input.Branch+" ") {
				if parts := strings.Split(line, " "); len(parts) > 1 {
					existing = &parts[1]
				} else {
					existing = nil
				}
				break
			}
		}
		if !source.SameHead(existing, input.ExpectedHead) {
			return domain.NewError(domain.Conflict)
		}
		parent := input.BaseSHA
		if existing != nil {
			parent = *existing
		}
		// Commits reachable from the tested base but not from the branch mean the base moved since then.
		behind := false
		if existing != nil {
			if behind, err = s.behind(input.BaseSHA, *existing); err != nil {
				return err
			}
		}
		// Candidate changes describe the tested base tree, not an incremental patch over the previous PR.
		if _, err := git("read-tree", input.BaseSHA); err != nil {
			return err
		}
		for _, change := range input.Changes {
			if err := source.CheckPath(change.Path); err != nil {
				return err
			}
			if strings.HasPrefix(change.Path, ".git/") {
				return domain.NewError(domain.InvalidInput)
			}
			if change.Content == nil {
				if _, err := git("update-index", "--force-remove", "--", change.Path); err != nil {
					return err
				}
				continue
			}
			content := values.ContentBytes(*change.Content, change.Encoding == cstore.Base64)
			written, err := run(ctx, dir, []string{"hash-object", "-w", "--stdin"}, nil, content)
			if err != nil {
				return err
			}
			oid := trimmed(written)
			prior, err := run(ctx, dir, []string{"ls-tree", input.BaseSHA, "--", change.Path}, nil, nil)
			if err != nil {
				return err
			}
			mode := "100644"
			if change.Executable == nil {
				if strings.HasPrefix(jsjson.DecodeUTF8(prior), "100755") {
					mode = "100755"
				}
			} else if *change.Executable {
				mode = "100755"
			}
			if _, err := git("update-index", "--add", "--cacheinfo", mode, oid, change.Path); err != nil {
				return err
			}
		}
		tree, err := git("write-tree")
		if err != nil {
			return err
		}
		oldTree, err := git("rev-parse", parent+"^{tree}")
		if err != nil {
			return err
		}
		if tree == oldTree && !behind {
			if existing == nil {
				return domain.NewError(domain.NotReady)
			}
			head = *existing
			return nil
		}
		if _, err := git("config", "user.name", "Milo"); err != nil {
			return err
		}
		if _, err := git("config", "user.email", "milo@localhost"); err != nil {
			return err
		}
		parents := []string{"-p", parent}
		if behind {
			parents = append(parents, "-p", input.BaseSHA)
		}
		commit, err := git(append(append([]string{"commit-tree", tree}, parents...), "-m", "Milo task "+input.TaskID)...)
		if err != nil {
			return err
		}
		old := strings.Repeat("0", 40)
		if existing != nil {
			old = *existing
		}
		if _, err := git("update-ref", "refs/heads/"+input.Branch, commit, old); err != nil {
			return err
		}
		if err := authorize(ctx); err != nil {
			return err
		}
		authenticated := credential
		authenticated.Username = username(connection)
		if _, err := run(ctx, dir, []string{"push", "origin", commit + ":refs/heads/" + input.Branch}, &authenticated, nil); err != nil {
			return domain.NewError(domain.OutcomeUnknown)
		}
		head = commit
		return nil
	})
	if err != nil {
		return "", err
	}
	return head, nil
}
