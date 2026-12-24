// Package gittest serves a local bare repository over git daemon on loopback for connector tests.
package gittest

import (
	"context"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"testing"
	"time"
)

// Git runs git in dir and returns its trimmed output, failing the test on error.
func Git(t testing.TB, dir string, args ...string) string {
	t.Helper()
	output, err := TryGit(dir, args...)
	if err != nil {
		t.Fatalf("git %v: %v", args, err)
	}
	return output
}

// TryGit runs git in dir and returns its trimmed output.
func TryGit(dir string, args ...string) (string, error) {
	command := exec.Command("git", args...)
	command.Dir = dir
	output, err := command.Output()
	return strings.TrimSpace(string(output)), err
}

// ClosedPort is a loopback port nothing listens on, for a remote that cannot be reached.
func ClosedPort(t testing.TB) int {
	t.Helper()
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	port := listener.Addr().(*net.TCPAddr).Port
	listener.Close()
	return port
}

// Remote is a bare repository seeded with files on main and served by git daemon.
type Remote struct {
	t      testing.TB
	Root   string
	Seed   string
	Remote string
	// Base is the seed commit on main.
	Base string
	// URL is the git:// address the daemon serves the repository at.
	URL string
}

// New seeds a repository with files on main (prepare may add more tracked entries to the seed commit) and
// serves it on loopback until the test ends.
func New(t testing.TB, files map[string]string, prepare func(seed string)) *Remote {
	t.Helper()
	root := t.TempDir()
	seed, remote := filepath.Join(root, "seed"), filepath.Join(root, "remote.git")
	if err := os.Mkdir(seed, 0o755); err != nil {
		t.Fatal(err)
	}
	Git(t, seed, "init", "-b", "main")
	Git(t, seed, "config", "user.name", "Local fixture")
	Git(t, seed, "config", "user.email", "fixture@localhost")
	for path, content := range files {
		full := filepath.Join(seed, path)
		if err := os.MkdirAll(filepath.Dir(full), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(full, []byte(content), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	Git(t, seed, "add", "--all")
	if prepare != nil {
		prepare(seed)
	}
	Git(t, seed, "commit", "-m", "Local test fixture")
	base := Git(t, seed, "rev-parse", "HEAD")
	Git(t, root, "clone", "--bare", seed, remote)
	port := ClosedPort(t)
	ctx, cancel := context.WithCancel(context.Background())
	daemon := exec.CommandContext(ctx, "git", "daemon", "--reuseaddr", "--listen=127.0.0.1", "--port="+strconv.Itoa(port),
		"--base-path="+root, "--export-all", "--enable=receive-pack", root)
	if err := daemon.Start(); err != nil {
		cancel()
		t.Fatal(err)
	}
	t.Cleanup(func() {
		cancel()
		_ = daemon.Wait()
	})
	url := "git://127.0.0.1:" + strconv.Itoa(port) + "/remote.git"
	deadline := time.Now().Add(10 * time.Second)
	for {
		if _, err := TryGit(root, "ls-remote", url); err == nil {
			break
		}
		if time.Now().After(deadline) {
			t.Fatal("git daemon did not start")
		}
		time.Sleep(50 * time.Millisecond)
	}
	return &Remote{t: t, Root: root, Seed: seed, Remote: remote, Base: base, URL: url}
}

// Land commits another change to the remote main, as one merged elsewhere, and returns the new base commit.
func (r *Remote) Land(path, content string) string {
	r.t.Helper()
	if err := os.WriteFile(filepath.Join(r.Seed, path), []byte(content), 0o644); err != nil {
		r.t.Fatal(err)
	}
	Git(r.t, r.Seed, "add", "--all")
	Git(r.t, r.Seed, "commit", "-m", "Change merged elsewhere: "+path)
	Git(r.t, r.Seed, "push", r.Remote, "HEAD:main")
	return Git(r.t, r.Seed, "rev-parse", "HEAD")
}

// Ref is the commit the remote's branch points to, or "" when it has none.
func (r *Remote) Ref(branch string) string {
	output, err := TryGit(r.Remote, "rev-parse", "--verify", "refs/heads/"+branch)
	if err != nil {
		return ""
	}
	return output
}
