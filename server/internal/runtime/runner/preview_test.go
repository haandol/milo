package runner

import (
	"bytes"
	"context"
	"encoding/base64"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"testing"
	"time"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/runtime/process"
)

var pngFixture = append(append([]byte{}, pngSignature...), []byte("fixture-image")...)

func freePort(t *testing.T) int {
	t.Helper()
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	port := listener.Addr().(*net.TCPAddr).Port
	listener.Close()
	return port
}

func TestPreviewScriptStartsThePreviewWaitsForItsPortCapturesEachRouteAndStopsThePreview(t *testing.T) {
	node := nodePath(t)
	bash, err := exec.LookPath("bash")
	if err != nil {
		t.Skip("the preview script runs with bash, which this host lacks")
	}
	bin, output := t.TempDir(), t.TempDir()
	// A stand-in browser that proves the preview answered before it writes a PNG for the requested route.
	write(t, filepath.Join(bin, "chromium"), "#!/bin/bash\n"+
		`for arg in "$@"; do case "$arg" in --screenshot=*) out="${arg#--screenshot=}";; http*) url="$arg";; esac; done`+"\n"+
		`port="${url#http://127.0.0.1:}"; port="${port%%/*}"`+"\n"+
		`(exec 3<>/dev/tcp/127.0.0.1/$port) || exit 1`+"\n"+
		`printf '\x89PNG\r\n\x1a\n%s' "$url" > "$out"`+"\n")
	if err := os.Chmod(filepath.Join(bin, "chromium"), 0o755); err != nil {
		t.Fatal(err)
	}
	port := freePort(t)
	server := "require('http').createServer((q,r)=>r.end('ok')).listen(" + strconv.Itoa(port) + ",'127.0.0.1')"
	script := PreviewScript([]string{node, "-e", server}, int64(port), []string{"/", "/it's"}, 10, output)
	started := time.Now()
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
	defer cancel()
	command := exec.CommandContext(ctx, bash, "-c", script)
	command.Env = append(os.Environ(), "PATH="+bin+":"+os.Getenv("PATH"))
	if out, err := command.CombinedOutput(); err != nil {
		t.Fatalf("the script failed: %v: %s", err, out)
	}
	equal(t, "captures", entries(t, output), []string{"0.png", "1.png"})
	if time.Since(started) >= 15*time.Second {
		t.Fatal("the capture took too long")
	}
	// The preview process was stopped: its port is free again.
	listener, err := net.Listen("tcp", "127.0.0.1:"+strconv.Itoa(port))
	if err != nil {
		t.Fatalf("the preview still holds its port: %v", err)
	}
	listener.Close()
}

func TestCapturesTheBaseAndTheCandidateSeparatelyAndRecordsFailuresWithoutFailingTheRound(t *testing.T) {
	h := newHarness(t, harnessOptions{})
	root := directory(t)
	type previewCall struct {
		workspace string
		mounts    int
	}
	var calls []previewCall
	h.iso.commandFn = func(_ context.Context, call commandCall) (process.Result, error) {
		calls = append(calls, previewCall{workspace: call.workspace, mounts: len(call.opts.Mounts)})
		output := call.opts.Mounts[0].Source
		candidate := exists(filepath.Join(call.workspace, "docs", "new.md"))
		// The candidate renders both routes; the base renders the first only, and too large for the second.
		write(t, filepath.Join(output, "0.png"), string(pngFixture))
		second := pngFixture
		if !candidate {
			second = append(slices.Clone(pngFixture), bytes.Repeat([]byte{1}, 1_100_000)...)
		}
		write(t, filepath.Join(output, "1.png"), string(second))
		return completed(""), nil
	}
	work := decode[contract.RuntimeWorkInput](t, map[string]any{
		"run": map[string]any{"profile": map[string]any{"factory": map[string]any{
			"preview": map[string]any{"command": []any{"serve"}, "port": 4173, "routes": []any{"/", "/orders"}},
		}}},
		"snapshot": map[string]any{"sha": strings.Repeat("a", 40), "complete": true, "files": []any{snapshotFile("docs/guide.md", "guide\n")}},
	})
	task := &task{r: h.runner, opts: h.runner.opts, iso: h.iso, deadline: h.runner.now() + 60_000}
	changes := decode[[]contract.Change](t, []any{map[string]any{"path": "docs/new.md", "content": "new\n", "encoding": "utf8"}})
	captures, err := task.captureScreens(context.Background(), root, &work, changes)
	if err != nil {
		t.Fatal(err)
	}
	if len(calls) != 2 || calls[0].workspace == calls[1].workspace {
		t.Fatalf("calls = %v", calls)
	}
	outcomes := []any{}
	for _, capture := range captures {
		outcomes = append(outcomes, []any{string(capture.Side), capture.Route, string(capture.Status)})
	}
	equal(t, "captures", outcomes, []any{
		[]any{"base", "/", "captured"}, []any{"base", "/orders", "failed"},
		[]any{"candidate", "/", "captured"}, []any{"candidate", "/orders", "captured"},
	})
	contains(t, "reason", *captures[1].Reason, "size")
	if *captures[0].PNG != base64.StdEncoding.EncodeToString(pngFixture) {
		t.Fatal("the capture is not the image")
	}
	// Without a declared preview nothing is captured.
	work.Run.Profile.Factory = nil
	none, err := task.captureScreens(context.Background(), root, &work, nil)
	if err != nil || none != nil {
		t.Fatalf("captures without a preview = %v, %v", none, err)
	}
}
