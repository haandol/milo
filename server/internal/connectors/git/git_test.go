package git

import (
	"context"
	"errors"
	"net"
	"net/http"
	"net/http/cgi"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"reflect"
	"slices"
	"strconv"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/haandol/milo/server/internal/connectors/internal/gittest"
	"github.com/haandol/milo/server/internal/connectors/source"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
)

func code(err error) domain.Code {
	var public *domain.Error
	if errors.As(err, &public) {
		return public.Code
	}
	return ""
}

type fixture struct {
	t          *testing.T
	remote     *gittest.Remote
	repository *Repository
	connection cstore.SourceConnection
	files      map[string]string
}

func repository(t *testing.T, prepare func(seed string)) *fixture {
	files := map[string]string{"a.txt": "original A\n", "b.txt": "original B\n"}
	remote := gittest.New(t, files, prepare)
	repo := New(nil)
	// Only the transport address is substituted; tree construction and pushes are the production ones.
	repo.Remote = func(cstore.SourceConnection) (string, error) { return remote.URL, nil }
	connection := cstore.SourceConnection{
		Provider: cstore.ProviderGithub, Origin: "https://api.github.com", Repository: "fixture/repo",
		RepositoryID: "fixture", CloneURL: "https://fixture.invalid/repo.git", Branch: "main", CredentialID: "fixture",
	}
	return &fixture{t: t, remote: remote, repository: repo, connection: connection, files: files}
}

func change(path, content string) cstore.FileChange {
	return cstore.FileChange{Path: path, Content: &content, Encoding: cstore.Utf8}
}

func (f *fixture) publishOn(base string, changes []cstore.FileChange, expectedHead *string, authorize source.Authorize) (string, error) {
	if authorize == nil {
		authorize = func(context.Context) error { return nil }
	}
	return f.repository.Publish(context.Background(), f.connection, source.Credential{Token: "fixture-only"},
		PublishInput{Branch: "milo/test", BaseSHA: base, ExpectedHead: expectedHead, TaskID: "fixture", Changes: changes}, authorize)
}

func (f *fixture) publish(changes []cstore.FileChange, expectedHead *string, authorize source.Authorize) string {
	f.t.Helper()
	head, err := f.publishOn(f.remote.Base, changes, expectedHead, authorize)
	if err != nil {
		f.t.Fatalf("publish: %v", err)
	}
	return head
}

func (f *fixture) git(args ...string) string { return gittest.Git(f.t, f.remote.Remote, args...) }

// git-publication.test.ts: keeps binary, link, submodule, oversized, sensitive and generated files with their reasons
func TestSnapshotKeepsEveryTrackedEntryWithItsReason(t *testing.T) {
	f := repository(t, func(seed string) {
		write := func(path string, content []byte, mode os.FileMode) {
			full := filepath.Join(seed, path)
			if err := os.MkdirAll(filepath.Dir(full), 0o755); err != nil {
				t.Fatal(err)
			}
			if err := os.WriteFile(full, content, mode); err != nil {
				t.Fatal(err)
			}
		}
		write("blob.bin", []byte{0, 1, 2, 3, 0}, 0o644)
		if err := os.Symlink("a.txt", filepath.Join(seed, "link")); err != nil {
			t.Fatal(err)
		}
		write("big.txt", []byte(strings.Repeat("x", 2*1024*1024+1)), 0o644)
		write(".env", []byte("NOT_A_SECRET=fixture\n"), 0o644)
		write("dist/bundle.js", []byte("generated()\n"), 0o644)
		write("run.sh", []byte("#!/bin/sh\n"), 0o755)
		gittest.Git(t, seed, "add", "--all")
		gittest.Git(t, seed, "update-index", "--add", "--cacheinfo", "160000,"+strings.Repeat("1", 40)+",vendor/sub")
	})
	tracked := strings.Split(f.git("ls-tree", "-r", "--name-only", "--full-tree", f.remote.Base), "\n")
	slices.Sort(tracked)
	listed, err := f.repository.Snapshot(context.Background(), f.connection, source.Credential{Token: "fixture-only"}, f.remote.Base)
	if err != nil {
		t.Fatal(err)
	}
	if !listed.Complete {
		t.Fatal("the snapshot is incomplete")
	}
	var paths []string
	byPath := map[string]int{}
	for i, file := range listed.Files {
		paths = append(paths, file.Path)
		byPath[file.Path] = i
	}
	slices.Sort(paths)
	if !slices.Equal(paths, tracked) {
		t.Fatalf("listed %v, tracked %v", paths, tracked)
	}
	file := func(path string) (kind, encoding string, hasContent bool, reason *string, mode string) {
		entry := listed.Files[byPath[path]]
		if entry.Mode != nil {
			mode = string(*entry.Mode)
		}
		return string(entry.Kind), string(entry.Encoding), entry.Content != nil, entry.Reason, mode
	}
	if kind, encoding, _, _, _ := file("blob.bin"); kind != "binary" || encoding != "base64" {
		t.Errorf("blob.bin is %s/%s", kind, encoding)
	}
	if kind, _, content, _, _ := file("link"); kind != "symlink" || content {
		t.Errorf("link is %s with content %v", kind, content)
	}
	if kind, _, content, _, _ := file("vendor/sub"); kind != "submodule" || content {
		t.Errorf("vendor/sub is %s with content %v", kind, content)
	}
	if kind, _, content, _, _ := file("big.txt"); kind != "text" || content {
		t.Errorf("big.txt is %s with content %v", kind, content)
	}
	if _, _, content, _, _ := file(".env"); content {
		t.Error(".env keeps its content")
	}
	if kind, _, _, reason, mode := file("dist/bundle.js"); kind != "text" || reason != nil || mode != "100644" {
		t.Errorf("dist/bundle.js is %s %v %s", kind, reason, mode)
	}
	if kind, _, _, reason, mode := file("run.sh"); kind != "text" || reason != nil || mode != "100755" {
		t.Errorf("run.sh is %s %v %s", kind, reason, mode)
	}
	for _, path := range []string{"blob.bin", "link", "vendor/sub", "big.txt", ".env"} {
		if _, _, _, reason, _ := file(path); reason == nil || *reason == "" {
			t.Errorf("%s has no reason", path)
		}
	}
}

// git-publication.test.ts: reuses an unchanged checked PR head so draft/ready metadata can change without an empty commit
func TestReusesAnUnchangedCheckedHead(t *testing.T) {
	f := repository(t, nil)
	changes := []cstore.FileChange{change("a.txt", "checked result\n")}
	first := f.publish(changes, nil, nil)
	if again := f.publish(changes, &first, nil); again != first {
		t.Fatalf("republished %s, want %s", again, first)
	}
	if count := f.git("rev-list", "--count", f.remote.Base+"..refs/heads/milo/test"); count != "1" {
		t.Fatalf("branch has %s commits", count)
	}
	if head := f.git("rev-parse", "refs/heads/milo/test"); head != first {
		t.Fatalf("branch at %s", head)
	}
}

// git-publication.test.ts: opens no branch and sends nothing for a first publication whose changes leave the base as it is
func TestOpensNoBranchForChangesThatLeaveTheBase(t *testing.T) {
	f := repository(t, nil)
	authorized := 0
	_, err := f.publishOn(f.remote.Base, []cstore.FileChange{change("a.txt", "original A\n")}, nil, func(context.Context) error {
		authorized++
		return nil
	})
	if code(err) != domain.NotReady {
		t.Fatalf("publish answered %v, want not_ready", err)
	}
	if authorized != 0 {
		t.Fatal("authorized")
	}
	if refs := f.git("for-each-ref", "--format=%(refname)", "refs/heads/milo"); refs != "" {
		t.Fatalf("branches %q", refs)
	}
}

// git-publication.test.ts: replaces prior PR-only content with the complete candidate based on the frozen source
func TestReplacesPriorContentWithTheCompleteCandidate(t *testing.T) {
	f := repository(t, nil)
	first := f.publish([]cstore.FileChange{change("a.txt", "first task A\n")}, nil, nil)
	second := f.publish([]cstore.FileChange{change("b.txt", "second task B\n")}, &first, nil)
	tested := map[string]string{"a.txt": "original A", "b.txt": "second task B"}
	for path := range f.files {
		if got := f.git("show", second+":"+path); got != tested[path] {
			t.Errorf("%s holds %q", path, got)
		}
	}
	if parent := f.git("rev-parse", second+"^"); parent != first {
		t.Fatalf("parent %s, want %s", parent, first)
	}
}

// git-publication.test.ts: updates a branch after the base moved with the tested base as a parent, so the PR diff holds only the candidate
func TestUpdatesAfterTheBaseMovedWithTheBaseAsAParent(t *testing.T) {
	f := repository(t, nil)
	first := f.publish([]cstore.FileChange{change("a.txt", "first task A\n")}, nil, nil)
	moved := f.remote.Land("upstream.txt", "merged elsewhere\n")
	second, err := f.publishOn(moved, []cstore.FileChange{change("a.txt", "second task A\n")}, &first, nil)
	if err != nil {
		t.Fatal(err)
	}
	expect := func(got, want string) {
		t.Helper()
		if got != want {
			t.Fatalf("got %q, want %q", got, want)
		}
	}
	expect(f.git("rev-list", "--parents", "-n", "1", second), second+" "+first+" "+moved)
	expect(f.git("rev-parse", "refs/heads/milo/test"), second)
	expect(f.git("rev-parse", "refs/heads/main"), moved)
	expect(f.git("merge-base", "main", second), moved)
	expect(f.git("diff", "--name-only", "main..."+second), "a.txt")
	expect(f.git("show", second+":upstream.txt"), "merged elsewhere")
	expect(f.git("show", second+":a.txt"), "second task A")
	expect(f.git("show", second+":b.txt"), "original B")
	third, err := f.publishOn(moved, []cstore.FileChange{change("a.txt", "third task A\n")}, &second, nil)
	if err != nil {
		t.Fatal(err)
	}
	expect(f.git("rev-list", "--parents", "-n", "1", third), third+" "+second)
}

// git-publication.test.ts: rejects a stale expected head without overwriting an existing branch
func TestRejectsAStaleExpectedHead(t *testing.T) {
	f := repository(t, nil)
	first := f.publish([]cstore.FileChange{change("a.txt", "first\n")}, nil, nil)
	base := f.remote.Base
	if _, err := f.publishOn(base, []cstore.FileChange{change("b.txt", "second\n")}, &base, nil); code(err) != domain.Conflict {
		t.Fatalf("publish answered %v, want conflict", err)
	}
	if head := f.git("rev-parse", "refs/heads/milo/test"); head != first {
		t.Fatalf("branch moved to %s", head)
	}
}

// git-publication.test.ts: does not overwrite a concurrent human commit at the push boundary
func TestDoesNotOverwriteAConcurrentHumanCommit(t *testing.T) {
	f := repository(t, nil)
	first := f.publish([]cstore.FileChange{change("a.txt", "first\n")}, nil, nil)
	human := ""
	_, err := f.publishOn(f.remote.Base, []cstore.FileChange{change("b.txt", "second\n")}, &first, func(context.Context) error {
		tree := f.git("rev-parse", first+"^{tree}")
		human = f.git("-c", "user.name=Human fixture", "-c", "user.email=human@localhost", "commit-tree", tree, "-p", first, "-m", "Concurrent human commit")
		f.git("update-ref", "refs/heads/milo/test", human, first)
		return nil
	})
	if code(err) != domain.OutcomeUnknown {
		t.Fatalf("publish answered %v, want outcome_unknown", err)
	}
	if human == "" {
		t.Fatal("authorize did not run")
	}
	if head := f.git("rev-parse", "refs/heads/milo/test"); head != human {
		t.Fatalf("branch at %s, want the human commit", head)
	}
}

// The clone runs git with the fixed safety options and environment: a git that cannot start is
// tool_unavailable, so nothing is cloned.
func TestAGitThatCannotStartIsToolUnavailable(t *testing.T) {
	t.Setenv("PATH", t.TempDir())
	if _, err := exec.LookPath("git"); err == nil {
		t.Skip("git found outside PATH")
	}
	_, err := run(context.Background(), t.TempDir(), []string{"version"}, nil, nil)
	if code(err) != domain.ToolUnavailable {
		t.Fatalf("run answered %v, want tool_unavailable", err)
	}
}

// landing commits count changes to the remote main, as merged elsewhere, and answers the last.
func (f *fixture) landing(count int, prefix string) string {
	f.t.Helper()
	last := ""
	for i := range count {
		last = f.remote.Land(prefix+".txt", prefix+" "+strconv.Itoa(i)+"\n")
	}
	return last
}

func (f *fixture) parents(commit string) string {
	return f.git("rev-list", "--parents", "-n", "1", commit)
}

// A snapshot of one commit fetches that commit alone, at depth one, even far below the branch head, and lists
// the files of that commit.
func TestSnapshotFetchesOnlyTheCommit(t *testing.T) {
	f := repository(t, nil)
	old := f.remote.Base
	f.landing(5, "later")
	credential := source.Credential{Token: "fixture-only"}
	err := f.repository.withRepository(context.Background(), f.connection, credential, snapshotCommit(old), func(s *session) error {
		if !s.shallow {
			t.Error("the snapshot cloned all history")
		}
		if count, err := s.git("rev-list", "--count", "--all"); err != nil || count != "1" {
			t.Errorf("fetched %s commits (%v), want 1", count, err)
		}
		if shallow, err := os.ReadFile(filepath.Join(s.dir, "shallow")); err != nil || strings.TrimSpace(string(shallow)) != old {
			t.Errorf("shallow boundary %q (%v), want %s", shallow, err, old)
		}
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	listed, err := f.repository.Snapshot(context.Background(), f.connection, credential, old)
	if err != nil {
		t.Fatal(err)
	}
	var paths []string
	for _, file := range listed.Files {
		paths = append(paths, file.Path)
		if want := f.git("show", old+":"+file.Path); file.Content == nil || strings.TrimSpace(*file.Content) != want {
			t.Errorf("%s holds %v, want %q", file.Path, file.Content, want)
		}
	}
	slices.Sort(paths)
	if !slices.Equal(paths, []string{"a.txt", "b.txt"}) || listed.SHA != old {
		t.Fatalf("listed %v at %s", paths, listed.SHA)
	}
}

// The base is found in the branch's history, or proved absent from it, when it lies deeper than the first
// fetch: a base that moved more commits than the first deepening still becomes a second parent, a branch
// whose history holds the base many commits down still gets one parent.
func TestAnswersWhetherTheBaseMovedBelowTheFetchedHistory(t *testing.T) {
	f := repository(t, nil)
	first := f.publish([]cstore.FileChange{change("a.txt", "first task A\n")}, nil, nil)
	moved := f.landing(firstDeepen+8, "upstream")
	second, err := f.publishOn(moved, []cstore.FileChange{change("a.txt", "second task A\n")}, &first, nil)
	if err != nil {
		t.Fatal(err)
	}
	if got, want := f.parents(second), second+" "+first+" "+moved; got != want {
		t.Fatalf("parents %q, want %q", got, want)
	}
	// People add commits on the branch past the first deepening; the base stays in its history.
	human := second
	for i := range firstDeepen + 8 {
		tree := f.git("rev-parse", human+"^{tree}")
		human = f.git("-c", "user.name=Human fixture", "-c", "user.email=human@localhost", "commit-tree", tree, "-p", human, "-m", "Human "+strconv.Itoa(i))
	}
	f.git("update-ref", "refs/heads/milo/test", human, second)
	third, err := f.publishOn(moved, []cstore.FileChange{change("a.txt", "third task A\n")}, &human, nil)
	if err != nil {
		t.Fatal(err)
	}
	if got, want := f.parents(third), third+" "+human; got != want {
		t.Fatalf("parents %q, want %q", got, want)
	}
	if got := f.git("show", third+":upstream.txt"); got != "upstream "+strconv.Itoa(firstDeepen+7) {
		t.Fatalf("upstream.txt holds %q", got)
	}
}

// Past the largest deepening the whole history of the base and the branch is fetched, and the answer stays
// the same.
func TestFetchesAllHistoryPastTheLargestDeepening(t *testing.T) {
	saved := []int{firstDeepen, deepenFactor, maxDeepen}
	firstDeepen, deepenFactor, maxDeepen = 2, 2, 3
	t.Cleanup(func() { firstDeepen, deepenFactor, maxDeepen = saved[0], saved[1], saved[2] })
	f := repository(t, nil)
	first := f.publish([]cstore.FileChange{change("a.txt", "first task A\n")}, nil, nil)
	moved := f.landing(12, "upstream")
	err := f.repository.withRepository(context.Background(), f.connection, source.Credential{Token: "fixture-only"}, publicationRefs("milo/test", moved), func(s *session) error {
		behind, err := s.behind(moved, first)
		if err != nil || !behind {
			t.Errorf("behind %v (%v), want true", behind, err)
		}
		if _, err := os.Stat(filepath.Join(s.dir, "shallow")); s.shallow || !errors.Is(err, os.ErrNotExist) {
			t.Errorf("the history is still shallow (%v)", err)
		}
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	second, err := f.publishOn(moved, []cstore.FileChange{change("a.txt", "second task A\n")}, &first, nil)
	if err != nil {
		t.Fatal(err)
	}
	if got, want := f.parents(second), second+" "+first+" "+moved; got != want {
		t.Fatalf("parents %q, want %q", got, want)
	}
	unchanged, err := f.publishOn(moved, []cstore.FileChange{change("a.txt", "second task A\n")}, &second, nil)
	if err != nil || unchanged != second {
		t.Fatalf("republished %s (%v), want %s", unchanged, err, second)
	}
}

// smartHTTP serves the fixture's remote through git http-backend with the protocol version header dropped,
// so the server speaks protocol version 0 and, without uploadpack.allowReachableSHA1InWant, refuses to send
// a commit no ref points to.
func smartHTTP(t *testing.T, remote *gittest.Remote) string {
	t.Helper()
	executable, err := exec.LookPath("git")
	if err != nil {
		t.Skip("git not found")
	}
	gittest.Git(t, remote.Remote, "config", "http.receivepack", "true")
	backend := &cgi.Handler{Path: executable, Args: []string{"http-backend"}, Env: []string{"GIT_PROJECT_ROOT=" + remote.Root, "GIT_HTTP_EXPORT_ALL=1"}}
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		r.Header.Del("Git-Protocol")
		backend.ServeHTTP(w, r)
	}))
	t.Cleanup(server.Close)
	return server.URL + "/remote.git"
}

// A server that refuses to send a commit by its id gets the full clone, with the same snapshot and the same
// publication as a shallow fetch from a server that sends it.
func TestFallsBackToTheFullCloneWhenFetchingACommitIsRefused(t *testing.T) {
	f := repository(t, nil)
	old := f.remote.Base
	f.landing(3, "later")
	refusing := smartHTTP(t, f.remote)
	probe := t.TempDir()
	gittest.Git(t, probe, "init", "--bare", "--quiet")
	if _, err := gittest.TryGit(probe, "-c", "protocol.version=2", "fetch", "--depth=1", refusing, old); err == nil {
		t.Fatal("the fixture server sent a commit no ref points to")
	}
	credential := source.Credential{Token: "fixture-only"}
	shallow, err := f.repository.Snapshot(context.Background(), f.connection, credential, old)
	if err != nil {
		t.Fatal(err)
	}
	full := New(nil)
	full.Remote = func(cstore.SourceConnection) (string, error) { return refusing, nil }
	err = full.withRepository(context.Background(), f.connection, credential, snapshotCommit(old), func(s *session) error {
		if s.shallow {
			t.Error("the refused fetch was used")
		}
		if count, err := s.git("rev-list", "--count", "--all"); err != nil || count != "4" {
			t.Errorf("cloned %s commits (%v), want 4", count, err)
		}
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	cloned, err := full.Snapshot(context.Background(), f.connection, credential, old)
	if err != nil {
		t.Fatal(err)
	}
	if !reflect.DeepEqual(cloned, shallow) {
		t.Fatalf("full clone snapshot %+v, shallow snapshot %+v", cloned, shallow)
	}
	// The same publication over the old base through each server: the same tree, parents and message.
	changes := []cstore.FileChange{change("a.txt", "task A\n")}
	input := func(branch string) PublishInput {
		return PublishInput{Branch: branch, BaseSHA: old, TaskID: "fixture", Changes: changes}
	}
	authorize := func(context.Context) error { return nil }
	viaFetch, err := f.repository.Publish(context.Background(), f.connection, credential, input("milo/fetched"), authorize)
	if err != nil {
		t.Fatal(err)
	}
	viaClone, err := full.Publish(context.Background(), f.connection, credential, input("milo/cloned"), authorize)
	if err != nil {
		t.Fatal(err)
	}
	if f.git("rev-parse", "refs/heads/milo/cloned") != viaClone || f.git("rev-parse", "refs/heads/milo/fetched") != viaFetch {
		t.Fatal("a branch is not at its published commit")
	}
	describe := func(commit string) string { return f.git("log", "-1", "--format=%T %P %an <%ae> %cn <%ce> %B", commit) }
	if describe(viaClone) != describe(viaFetch) {
		t.Fatalf("full clone published %q, shallow fetch %q", describe(viaClone), describe(viaFetch))
	}
	// A nonexistent commit stays provider_unavailable through the full clone.
	if _, err := full.Snapshot(context.Background(), f.connection, credential, strings.Repeat("e", 40)); code(err) != domain.ProviderUnavailable {
		t.Fatalf("snapshot of a missing commit answered %v, want provider_unavailable", err)
	}
}

// A remote that stalls, hangs up or refuses the credential is tried once and answers provider_unavailable:
// only a refused shallow request gets the full clone.
func TestTriesAFailingRemoteOnce(t *testing.T) {
	saved := commandTimeout
	commandTimeout = 2 * time.Second
	t.Cleanup(func() { commandTimeout = saved })
	serve := func(t *testing.T, handle func(net.Conn)) (string, *atomic.Int32) {
		listener, err := net.Listen("tcp", "127.0.0.1:0")
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { listener.Close() })
		var connections atomic.Int32
		go func() {
			for {
				conn, err := listener.Accept()
				if err != nil {
					return
				}
				connections.Add(1)
				go handle(conn)
			}
		}()
		return "git://" + listener.Addr().String() + "/remote.git", &connections
	}
	stalled := make(chan struct{})
	t.Cleanup(func() { close(stalled) })
	stalls, stalledConnections := serve(t, func(conn net.Conn) {
		<-stalled
		conn.Close()
	})
	hangsUp, hungUpConnections := serve(t, func(conn net.Conn) { conn.Close() })
	var requests atomic.Int32
	denying := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		requests.Add(1)
		w.Header().Set("WWW-Authenticate", `Basic realm="fixture"`)
		w.WriteHeader(http.StatusUnauthorized)
	}))
	t.Cleanup(denying.Close)
	cases := []struct {
		name     string
		url      string
		attempts *atomic.Int32
	}{
		{"stalled", stalls, stalledConnections},
		{"hangs up", hangsUp, hungUpConnections},
		{"denies the credential", denying.URL + "/remote.git", &requests},
	}
	connection := cstore.SourceConnection{Provider: cstore.ProviderGithub, CloneURL: "https://fixture.invalid/repo.git", Branch: "main"}
	credential := source.Credential{Token: "fixture-only"}
	sha := strings.Repeat("1", 40)
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			repo := New(nil)
			repo.Remote = func(cstore.SourceConnection) (string, error) { return c.url, nil }
			for _, operation := range []func() error{
				func() error { _, err := repo.Snapshot(context.Background(), connection, credential, sha); return err },
				func() error {
					_, err := repo.Publish(context.Background(), connection, credential, PublishInput{Branch: "milo/test", BaseSHA: sha, TaskID: "fixture",
						Changes: []cstore.FileChange{change("a.txt", "A\n")}}, func(context.Context) error { return errors.New("authorized") })
					return err
				},
			} {
				c.attempts.Store(0)
				start := time.Now()
				if err := operation(); code(err) != domain.ProviderUnavailable {
					t.Fatalf("answered %v, want provider_unavailable", err)
				}
				if elapsed := time.Since(start); elapsed > commandTimeout+commandTimeout/2 {
					t.Errorf("took %v, more than one command timeout", elapsed)
				}
				if attempts := c.attempts.Load(); attempts != 1 {
					t.Errorf("tried the remote %d times, want once", attempts)
				}
			}
		})
	}
}
