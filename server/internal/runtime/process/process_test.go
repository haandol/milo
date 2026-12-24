package process

import (
	"bufio"
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"os/signal"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"testing"
	"time"

	"github.com/haandol/milo/server/internal/runtime/watch"
)

// The test binary is also the child program: with helperVariable set it runs the helper its arguments name
// instead of the tests.
const helperVariable = "MILO_PROCESS_TEST_HELPER"

func TestMain(m *testing.M) {
	if os.Getenv(helperVariable) != "" {
		os.Exit(helper(os.Args[1:]))
	}
	os.Exit(m.Run())
}

func helper(args []string) int {
	ms := func(i int) time.Duration {
		n, _ := strconv.Atoi(args[i])
		return time.Duration(n) * time.Millisecond
	}
	switch args[0] {
	case "sleep":
		time.Sleep(ms(1))
	case "dots":
		for range 6 {
			time.Sleep(100 * time.Millisecond)
			os.Stdout.WriteString(".")
		}
	case "ignore-term":
		signal.Ignore(syscall.SIGTERM)
		time.Sleep(time.Hour)
	case "flood":
		n, _ := strconv.Atoi(args[1])
		os.Stdout.WriteString(strings.Repeat("x", n))
	case "secret-exit":
		os.Stderr.WriteString("token=secret-value\n")
		return 3
	case "print-after":
		time.Sleep(ms(1))
		fmt.Println(args[2])
	case "check-answer":
		// Prints a secret, assembled at run time, and passes only when answer.txt says after.
		secret := strings.Join([]string{"TEST", "SECRET", "0f3a9c"}, "-")
		os.Stdout.WriteString(secret)
		os.Stderr.WriteString(secret)
		if answer, _ := os.ReadFile("answer.txt"); string(answer) != "after" {
			return 1
		}
	case "peer":
		scanner := bufio.NewScanner(os.Stdin)
		for scanner.Scan() {
			fmt.Println("got " + scanner.Text())
		}
	case "spawn-background":
		self, _ := os.Executable()
		child := exec.Command(self, "append", args[1])
		child.Env = []string{helperVariable + "=1"}
		if err := child.Start(); err != nil {
			return 9
		}
		fmt.Printf("pids %d %d\n", os.Getpid(), child.Process.Pid)
		time.Sleep(time.Hour)
	case "append":
		for {
			file, err := os.OpenFile(args[1], os.O_APPEND|os.O_WRONLY|os.O_CREATE, 0o600)
			if err == nil {
				file.WriteString("x")
				file.Close()
			}
			time.Sleep(5 * time.Millisecond)
		}
	case "env":
		for _, entry := range os.Environ() {
			fmt.Println(entry)
		}
	default:
		return 2
	}
	return 0
}

// child is the command and arguments that run a helper.
func child(t *testing.T, args ...string) (string, []string) {
	t.Helper()
	self, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	return self, args
}

func withHelper(opts Options) Options {
	opts.Env = map[string]string{helperVariable: "1"}
	return opts
}

func run(t *testing.T, ctx context.Context, opts Options, args ...string) Result {
	t.Helper()
	command, arguments := child(t, args...)
	result, err := Run(ctx, command, arguments, withHelper(opts))
	if err != nil {
		t.Fatalf("run %v: %v", args, err)
	}
	return result
}

func start(t *testing.T, ctx context.Context, opts Options, args ...string) *Handle {
	t.Helper()
	command, arguments := child(t, args...)
	handle, err := Start(ctx, command, arguments, withHelper(opts))
	if err != nil {
		t.Fatalf("start %v: %v", args, err)
	}
	t.Cleanup(func() {
		handle.Stop()
		handle.Wait()
	})
	return handle
}

func code(result Result) string {
	if result.Code == nil {
		return "none"
	}
	return strconv.Itoa(*result.Code)
}

func gone(pid int) bool { return errors.Is(syscall.Kill(pid, 0), syscall.ESRCH) }

func eventually(t *testing.T, within time.Duration, condition func() bool) {
	t.Helper()
	deadline := time.Now().Add(within)
	for !condition() {
		if time.Now().After(deadline) {
			t.Fatal("condition not reached in time")
		}
		time.Sleep(10 * time.Millisecond)
	}
}

func TestStopsAProcessAsStalledOnlyOnAnOrderOnceItWroteNothingForThatLong(t *testing.T) {
	ctx := context.Background()
	// A quiet process is never timed for a stall: without an order it runs to its own end.
	unordered := watch.New(nil, nil)
	quiet := run(t, ctx, Options{Timeout: 10 * time.Second, Watch: unordered}, "sleep", "600")
	if quiet.Stalled || code(quiet) != "0" || !quiet.Terminated {
		t.Fatalf("quiet process = %+v", quiet)
	}
	if _, waiting := unordered.Quiet(); waiting {
		t.Fatal("an ended process still waits")
	}
	// The conductor step's order stops a process that wrote nothing for the stall time.
	w := watch.New(nil, nil)
	silent := start(t, ctx, Options{Timeout: 10 * time.Second, Watch: w, Termination: 2 * time.Second}, "sleep", "10000")
	if w.Stall(200 * time.Millisecond) {
		t.Fatal("a process quiet for less than the stall time was stopped")
	}
	eventually(t, 5*time.Second, func() bool {
		quiet, _ := w.Quiet()
		return quiet >= 200*time.Millisecond
	})
	if !w.Stall(200 * time.Millisecond) {
		t.Fatal("a process quiet for the stall time was not stopped")
	}
	if result := silent.Wait(); !result.Stalled || !result.Terminated || result.TimedOut {
		t.Fatalf("stalled process = %+v", result)
	}
	// Regular output keeps the quiet time short, so the same order leaves the process running.
	talking := watch.New(nil, nil)
	writer := start(t, ctx, Options{Timeout: 10 * time.Second, Watch: talking}, "dots")
	time.Sleep(350 * time.Millisecond)
	if talking.Stall(300 * time.Millisecond) {
		t.Fatal("a writing process was stopped as stalled")
	}
	if written := writer.Wait(); written.Stalled || code(written) != "0" || !written.Terminated || written.Stdout != "......" {
		t.Fatalf("writing process = %+v", written)
	}
}

func TestTerminatesAnIgnoringProcessGroupWithinTheCleanupLimitAndBoundsRawOutput(t *testing.T) {
	ctx, abort := context.WithCancel(context.Background())
	defer abort()
	work := start(t, ctx, Options{Timeout: 10 * time.Second, Termination: 2 * time.Second}, "ignore-term")
	time.Sleep(50 * time.Millisecond)
	started := time.Now()
	abort()
	stopped := work.Wait()
	if !stopped.Aborted || !stopped.Terminated {
		t.Fatalf("aborted process = %+v", stopped)
	}
	if elapsed := time.Since(started); elapsed >= 2_500*time.Millisecond {
		t.Fatalf("termination took %v", elapsed)
	}
	overflow := run(t, context.Background(), Options{Timeout: time.Second, MaxOutputBytes: 32}, "flood", "10000")
	if !overflow.Overflow || !overflow.Terminated || overflow.Stdout != "" {
		t.Fatalf("overflowing process = overflow %v, terminated %v, %d bytes", overflow.Overflow, overflow.Terminated, len(overflow.Stdout))
	}
}

func TestStopsAProcessAtItsDeadline(t *testing.T) {
	result := run(t, context.Background(), Options{Timeout: 200 * time.Millisecond, Termination: 2 * time.Second}, "sleep", "10000")
	if !result.TimedOut || !result.Terminated || result.Code != nil || result.Aborted || result.Stalled {
		t.Fatalf("timed-out process = %+v", result)
	}
}

func TestWaitsForAColdProcessBeyondTenSecondsWithinItsTimeout(t *testing.T) {
	t.Parallel()
	// No limit but the caller's timeout bounds a process: a cold CLI may report its version late.
	ctx, cancel := context.WithTimeout(context.Background(), 60*time.Second)
	defer cancel()
	// Any late line will do; a synthetic release keeps this test independent of the pinned CLI.
	const version = "codex-cli 9.9.9"
	result := run(t, ctx, Options{Timeout: 60 * time.Second}, "print-after", "12000", version)
	if code(result) != "0" || result.Stdout != version+"\n" || result.TimedOut {
		t.Fatalf("cold process = %+v", result)
	}
}

func TestReportsHowAProcessEndedWithoutTheOutputItDiscarded(t *testing.T) {
	var mu sync.Mutex
	var streamed []byte
	handle := start(t, context.Background(), Options{
		Timeout:       10 * time.Second,
		DiscardStderr: true,
		OnStdout: func(chunk []byte) {
			mu.Lock()
			streamed = append(streamed, chunk...)
			mu.Unlock()
		},
	}, "secret-exit")
	result := handle.Wait()
	if code(result) != "3" || result.TimedOut || !result.Terminated {
		t.Fatalf("result = %+v", result)
	}
	if strings.Contains(fmt.Sprintf("%+v", result), "secret-value") || result.Stderr != "" || result.Stdout != "" {
		t.Fatalf("result carries discarded output: %+v", result)
	}
	mu.Lock()
	defer mu.Unlock()
	if len(streamed) != 0 {
		t.Fatalf("streamed %q", streamed)
	}
}

func TestRunsInItsWorkingDirectoryAndReportsTheExitCode(t *testing.T) {
	root := t.TempDir()
	for _, answer := range []struct{ content, code string }{{"after", "0"}, {"before", "1"}} {
		if err := os.WriteFile(filepath.Join(root, "answer.txt"), []byte(answer.content), 0o600); err != nil {
			t.Fatal(err)
		}
		result := run(t, context.Background(), Options{Dir: root, Timeout: 5 * time.Second}, "check-answer")
		if code(result) != answer.code || !result.Terminated {
			t.Fatalf("answer %q: result = %+v", answer.content, result)
		}
		// The output is the caller's, privately.
		if result.Stdout != "TEST-SECRET-0f3a9c" || result.Stderr != "TEST-SECRET-0f3a9c" {
			t.Fatalf("answer %q: output = %q, %q", answer.content, result.Stdout, result.Stderr)
		}
	}
}

func TestKeepsInputOpenForAProtocolPeer(t *testing.T) {
	lines := make(chan string, 16)
	var mu sync.Mutex
	var pending string
	handle := start(t, context.Background(), Options{
		Timeout:       10 * time.Second,
		DiscardStderr: true,
		OnStdout: func(chunk []byte) {
			mu.Lock()
			defer mu.Unlock()
			pending += string(chunk)
			for {
				line, rest, found := strings.Cut(pending, "\n")
				if !found {
					return
				}
				pending = rest
				lines <- line
			}
		},
	}, "peer")
	receive := func() string {
		select {
		case line := <-lines:
			return line
		case <-time.After(5 * time.Second):
			t.Fatal("the peer did not answer")
			return ""
		}
	}
	if handle.Pid() <= 0 {
		t.Fatal("a started process has no leader")
	}
	for _, message := range []string{"initialize", "thread/start"} {
		if !handle.Write(message + "\n") {
			t.Fatalf("writing %q was refused", message)
		}
		if got := receive(); got != "got "+message {
			t.Fatalf("peer answered %q", got)
		}
	}
	handle.End()
	if handle.Write("late\n") {
		t.Fatal("a write after the input closed was accepted")
	}
	result := handle.Wait()
	if code(result) != "0" || !result.Terminated || result.Stdout != "" {
		t.Fatalf("peer result = %+v", result)
	}
	if handle.Write("after\n") {
		t.Fatal("a write after the process ended was accepted")
	}
}

func TestPausesEveryProcessOfTheTreeUntilResumedAndStopEndsTheWholeGroup(t *testing.T) {
	activity := filepath.Join(t.TempDir(), "activity.log")
	pids := make(chan [2]int, 1)
	handle := start(t, context.Background(), Options{
		Timeout: 30 * time.Second,
		OnStdout: func(chunk []byte) {
			var server, background int
			if _, err := fmt.Sscanf(string(chunk), "pids %d %d", &server, &background); err == nil {
				pids <- [2]int{server, background}
			}
		},
	}, "spawn-background", activity)
	var started [2]int
	select {
	case started = <-pids:
	case <-time.After(5 * time.Second):
		t.Fatal("the session did not start its background process")
	}
	size := func() int64 {
		info, err := os.Stat(activity)
		if err != nil {
			return 0
		}
		return info.Size()
	}
	eventually(t, 5*time.Second, func() bool { return size() > 0 })
	// While checks run nothing of the session may write to the workspace.
	if !PauseTree(context.Background(), handle.Pid(), 0) {
		t.Fatal("the session's tree did not settle")
	}
	before := size()
	time.Sleep(200 * time.Millisecond)
	if after := size(); after != before {
		t.Fatalf("the paused tree wrote %d bytes", after-before)
	}
	ResumeTree(handle.Pid())
	eventually(t, 5*time.Second, func() bool { return size() > before })
	// The session ends at round end with every process it started.
	handle.Stop()
	if result := handle.Wait(); !result.Terminated {
		t.Fatalf("stopped session = %+v", result)
	}
	if handle.Pid() != started[0] {
		t.Fatalf("leader %d reported pid %d", handle.Pid(), started[0])
	}
	eventually(t, 2*time.Second, func() bool { return gone(started[0]) && gone(started[1]) })
}

func TestPauseTreeReportsAMissingRoot(t *testing.T) {
	// Past the kernel's largest process identifier, so no process has it.
	if PauseTree(context.Background(), 1<<22+7, 1) {
		t.Fatal("a missing root was reported paused")
	}
}

func TestStopEndsASilentPeerWhoseInputIsOpen(t *testing.T) {
	handle := start(t, context.Background(), Options{Timeout: 10 * time.Second, DiscardStderr: true, OnStdout: func([]byte) {}}, "sleep", "10000")
	pid := handle.Pid()
	handle.Stop()
	result := handle.Wait()
	if !result.Terminated || result.TimedOut || result.Aborted || result.Code != nil {
		t.Fatalf("stopped peer = %+v", result)
	}
	eventually(t, 2*time.Second, func() bool { return gone(pid) })
}

func TestRefusesACancelledOrUnbudgetedProcessAndReportsAMissingTool(t *testing.T) {
	command, args := child(t, "sleep", "0")
	cancelled, cancel := context.WithCancel(context.Background())
	cancel()
	for name, attempt := range map[string]struct {
		ctx     context.Context
		command string
		opts    Options
		code    string
	}{
		"cancelled":    {cancelled, command, Options{Timeout: time.Second}, "cancelled"},
		"no budget":    {context.Background(), command, Options{}, "budget_exhausted"},
		"spent budget": {context.Background(), command, Options{Timeout: -time.Second}, "budget_exhausted"},
		"missing tool": {context.Background(), "milo-missing-tool", Options{Timeout: time.Second}, "tool_unavailable"},
	} {
		_, err := Start(attempt.ctx, attempt.command, args, attempt.opts)
		var failure *Error
		if !errors.As(err, &failure) || string(failure.Code) != attempt.code || err.Error() != attempt.code {
			t.Fatalf("%s: error = %v; want %s", name, err, attempt.code)
		}
	}
}

func TestChildrenInheritOnlyTheCommandEnvironment(t *testing.T) {
	t.Setenv("MILO_FIXTURE_CREDENTIAL", "inherited")
	result := run(t, context.Background(), Options{Timeout: 5 * time.Second}, "env")
	got := strings.Fields(result.Stdout)
	want := map[string]bool{
		"PATH=/usr/local/bin:/usr/bin:/bin": true,
		"LANG=C.UTF-8":                      true,
		"LC_ALL=C.UTF-8":                    true,
		helperVariable + "=1":               true,
	}
	if len(got) != len(want) {
		t.Fatalf("environment = %v", got)
	}
	for _, entry := range got {
		if !want[entry] {
			t.Fatalf("unexpected variable %q in %v", entry, got)
		}
	}
}

// pipe is a fresh pipe the test closes when it ends.
func pipe(t *testing.T) (*os.File, *os.File) {
	t.Helper()
	r, w, err := os.Pipe()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		r.Close()
		w.Close()
	})
	return r, w
}

func closed(f *os.File) bool {
	_, err := f.Write([]byte("x"))
	return errors.Is(err, os.ErrClosed)
}

func TestPassesExtraFilesAsDescriptorsFromThreeAndClosesTheParentCopies(t *testing.T) {
	t.Parallel()
	commandR, commandW := pipe(t)
	responseR, responseW := pipe(t)
	if _, err := commandW.WriteString("ping"); err != nil {
		t.Fatal(err)
	}
	commandW.Close()
	// The child reads descriptor 3 and writes descriptor 4, so the order of the files is the order of the
	// descriptors.
	result, err := Run(context.Background(), "bash", []string{"-c", "cat <&3 >&4"}, Options{
		Timeout: 10 * time.Second, ExtraFiles: []*os.File{commandR, responseW},
	})
	if err != nil {
		t.Fatal(err)
	}
	if code(result) != "0" || !result.Terminated {
		t.Fatalf("result = %+v", result)
	}
	if !closed(commandR) || !closed(responseW) {
		t.Fatal("the parent kept its copy of a descriptor it passed")
	}
	// With the child gone and the parent's copy closed, no writer is left: the reader sees the end.
	if err := responseR.SetReadDeadline(time.Now().Add(5 * time.Second)); err != nil {
		t.Fatal(err)
	}
	got, err := io.ReadAll(responseR)
	if err != nil {
		t.Fatalf("read the child's descriptor 4: %v", err)
	}
	if string(got) != "ping" {
		t.Fatalf("child wrote %q", got)
	}
}

func TestClosesExtraFilesWhenTheProcessCannotStart(t *testing.T) {
	t.Parallel()
	command, args := child(t, "sleep", "0")
	cancelled, cancel := context.WithCancel(context.Background())
	cancel()
	for name, attempt := range map[string]struct {
		ctx     context.Context
		command string
		opts    Options
	}{
		"cancelled":          {cancelled, command, Options{Timeout: time.Second}},
		"no budget":          {context.Background(), command, Options{}},
		"missing tool":       {context.Background(), "milo-missing-tool", Options{Timeout: time.Second}},
		"missing executable": {context.Background(), filepath.Join(t.TempDir(), "absent"), Options{Timeout: time.Second}},
	} {
		r, w := pipe(t)
		attempt.opts.ExtraFiles = []*os.File{r, w}
		if _, err := Start(attempt.ctx, attempt.command, args, attempt.opts); err == nil {
			t.Fatalf("%s: started", name)
		}
		if !closed(r) || !closed(w) {
			t.Fatalf("%s: a passed descriptor stayed open", name)
		}
	}
}
