// Package process runs native child processes under the runtime's ownership, deadline, output and
// termination rules.
//
// Each process leads its own session and process group, and a result settles only once the process and its
// whole group are gone, or the termination window passed without proof. Native sandbox launchers also own a
// PID namespace, so a generated setsid cannot outlive namespace teardown. Output is bounded and returned
// privately; callers must never log it on an error path.
package process

import (
	"bytes"
	"context"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"syscall"
	"time"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/runtime/watch"
)

// TerminationGrace is the most a stopped process has to end: the grace a stopped execution has.
const TerminationGrace = domain.TerminationGraceMS * time.Millisecond

// DefaultMaxOutputBytes bounds the output a process may write when its options set no bound.
const DefaultMaxOutputBytes = 16 * 1024 * 1024

// Error is a process the runtime refused to run or could not start, with the runtime contract's error code.
// Its message is the code alone, so it never carries command output or provider detail.
type Error struct {
	Code contract.RuntimeError
	Err  error
}

func (e *Error) Error() string { return string(e.Code) }

// Unwrap returns the cause, for errors.Is and errors.As; it is never meant for logs.
func (e *Error) Unwrap() error { return e.Err }

func failure(code string, cause error) error {
	return &Error{Code: contract.RuntimeError(code), Err: cause}
}

// Result is how a process ended and what it wrote.
type Result struct {
	// Code is the exit code; nil when a signal ended the process or its end was never observed.
	Code   *int
	Stdout string
	Stderr string
	// Terminated is true once the process and its whole group are confirmed gone.
	Terminated bool
	// TimedOut is true when the process reached its deadline and was stopped.
	TimedOut bool
	// Aborted is true when the caller's context ended and the process was stopped.
	Aborted bool
	// Overflow is true when the collected output passed its bound and the process was stopped.
	Overflow bool
	// Stalled is true when the conductor step judged the process stalled — it wrote nothing for the stall
	// time — and it was stopped.
	Stalled bool
}

// Options are the limits and plumbing of one process.
type Options struct {
	// Dir is the working directory; empty means the caller's.
	Dir string
	// Timeout is the process's deadline; a process without a positive one is refused as budget_exhausted.
	Timeout time.Duration
	// Watch reports how long the process has written nothing, for the conductor step to judge a stall by; a
	// stall it orders stops the process as stalled. The process itself is never timed for a stall.
	Watch *watch.Watch
	// Env adds to, or overrides, CommandEnvironment.
	Env map[string]string
	// MaxOutputBytes bounds the standard output and error collected together; zero means
	// DefaultMaxOutputBytes. Output passed to OnStdout or discarded does not count.
	MaxOutputBytes int
	// Termination is the window a stopped process has to end, at most TerminationGrace; zero means
	// TerminationGrace, and anything below a millisecond means one millisecond.
	Termination time.Duration
	// OnStdout receives standard output as it arrives instead of collecting it; the consumer bounds what it
	// keeps. It is never called once the result settled, and must not wait for the result.
	OnStdout func(chunk []byte)
	// DiscardStderr discards standard error instead of collecting it. Discarded output still counts as
	// activity for the watch.
	DiscardStderr bool
	// Input is written to the process's input by Run, which then closes it.
	Input string
	// ExtraFiles are the child's descriptors 3, 4, … in order. Start owns them: it closes its copies once the
	// child started, and on every path that fails before or at the start.
	ExtraFiles []*os.File
}

// CommandEnvironment is the whole environment a child starts from: it inherits no user, cloud, model,
// loader, proxy or credential variable.
func CommandEnvironment() map[string]string {
	return map[string]string{"PATH": "/usr/local/bin:/usr/bin:/bin", "LANG": "C.UTF-8", "LC_ALL": "C.UTF-8"}
}

// Run starts a process, writes opts.Input to it, closes its input and waits for its result.
func Run(ctx context.Context, command string, args []string, opts Options) (Result, error) {
	handle, err := Start(ctx, command, args, opts)
	if err != nil {
		return Result{}, err
	}
	handle.Write(opts.Input)
	handle.End()
	return handle.Wait(), nil
}

// Handle is a started process whose input stays open; the caller writes to it and owns its termination.
type Handle struct {
	cmd         *exec.Cmd
	opts        Options
	termination time.Duration
	input       *inputPipe
	stdout      *os.File
	stderr      *os.File
	done        chan struct{}
	result      Result

	// deliver serializes standard output delivery with settling, so no chunk reaches OnStdout after it.
	deliver sync.Mutex

	mu         sync.Mutex
	out, err   bytes.Buffer
	collected  int
	timedOut   bool
	aborted    bool
	overflow   bool
	stalled    bool
	settled    bool
	stopping   bool
	timer      *time.Timer
	killTimer  *time.Timer
	stopTimer  *time.Timer
	unwatch    func()
	stopAbort  func() bool
	readersEnd sync.WaitGroup
}

// Start starts a process under the same ownership, deadline, output and termination rules as Run, keeping
// its input open for a long-lived protocol peer. It refuses a process whose context already ended
// (cancelled) or that has no positive timeout (budget_exhausted), and reports one that cannot be started as
// tool_unavailable.
func Start(ctx context.Context, command string, args []string, opts Options) (*Handle, error) {
	// A started child holds its own copies, so the parent's are closed on every path.
	defer closeFiles(opts.ExtraFiles)
	if ctx.Err() != nil {
		return nil, failure("cancelled", ctx.Err())
	}
	if opts.Timeout <= 0 {
		return nil, failure("budget_exhausted", nil)
	}
	environment := CommandEnvironment()
	for key, value := range opts.Env {
		environment[key] = value
	}
	path, err := lookPath(command, environment["PATH"], opts.Dir)
	if err != nil {
		return nil, failure("tool_unavailable", err)
	}
	env := make([]string, 0, len(environment))
	for key, value := range environment {
		env = append(env, key+"="+value)
	}
	var pipes [6]*os.File
	closeAll := func() {
		for _, f := range pipes {
			if f != nil {
				f.Close()
			}
		}
	}
	for i := 0; i < 6; i += 2 {
		if pipes[i], pipes[i+1], err = os.Pipe(); err != nil {
			closeAll()
			return nil, failure("tool_unavailable", err)
		}
	}
	stdinR, stdinW, stdoutR, stdoutW, stderrR, stderrW := pipes[0], pipes[1], pipes[2], pipes[3], pipes[4], pipes[5]
	cmd := &exec.Cmd{
		Path:        path,
		Args:        append([]string{command}, args...),
		Dir:         opts.Dir,
		Env:         env,
		Stdin:       stdinR,
		Stdout:      stdoutW,
		Stderr:      stderrW,
		ExtraFiles:  opts.ExtraFiles,
		SysProcAttr: &syscall.SysProcAttr{Setsid: true},
	}
	if err := cmd.Start(); err != nil {
		closeAll()
		return nil, failure("tool_unavailable", err)
	}
	stdinR.Close()
	stdoutW.Close()
	stderrW.Close()
	termination := opts.Termination
	if termination == 0 || termination > TerminationGrace {
		termination = TerminationGrace
	}
	termination = max(time.Millisecond, termination)
	h := &Handle{
		cmd:         cmd,
		opts:        opts,
		termination: termination,
		input:       newInputPipe(stdinW),
		stdout:      stdoutR,
		stderr:      stderrR,
		done:        make(chan struct{}),
	}
	go h.input.run()

	h.mu.Lock()
	h.timer = time.AfterFunc(opts.Timeout, func() {
		h.mu.Lock()
		if !h.settled {
			h.timedOut = true
		}
		h.mu.Unlock()
		h.Stop()
	})
	// A stall order ends the wait at once, so the quiet time stops growing while the process is stopped.
	if opts.Watch != nil {
		h.unwatch = opts.Watch.Begin(func(time.Duration) {
			h.mu.Lock()
			if h.settled {
				h.mu.Unlock()
				return
			}
			h.stalled = true
			unwatch := h.unwatch
			h.mu.Unlock()
			unwatch()
			h.Stop()
		})
	}
	h.stopAbort = context.AfterFunc(ctx, func() {
		h.mu.Lock()
		if h.settled {
			h.mu.Unlock()
			return
		}
		h.aborted = true
		h.mu.Unlock()
		h.Stop()
	})
	h.mu.Unlock()

	h.readersEnd.Add(2)
	if opts.OnStdout != nil {
		go h.read(stdoutR, h.stream)
	} else {
		go h.read(stdoutR, func(chunk []byte) { h.collect(&h.out, chunk) })
	}
	if opts.DiscardStderr {
		go h.read(stderrR, func([]byte) { h.activity() })
	} else {
		go h.read(stderrR, func(chunk []byte) { h.collect(&h.err, chunk) })
	}
	go h.close()
	return h, nil
}

// closeFiles closes each file; one already closed stays closed.
func closeFiles(files []*os.File) {
	for _, f := range files {
		if f != nil {
			_ = f.Close()
		}
	}
}

// lookPath finds a command as the child's own PATH resolves it; a name with a slash is taken as it is,
// relative to the working directory.
func lookPath(command, path, dir string) (string, error) {
	if command == "" {
		return "", exec.ErrNotFound
	}
	if strings.Contains(command, "/") {
		return command, nil
	}
	for _, directory := range filepath.SplitList(path) {
		if directory == "" {
			directory = "."
		}
		candidate := filepath.Join(directory, command)
		resolved := candidate
		if !filepath.IsAbs(resolved) && dir != "" {
			resolved = filepath.Join(dir, resolved)
		}
		if info, err := os.Stat(resolved); err == nil && !info.IsDir() && info.Mode()&0o111 != 0 {
			return candidate, nil
		}
	}
	return "", exec.ErrNotFound
}

// Pid is the process leader; a sandbox launcher owns every descendant through it.
func (h *Handle) Pid() int { return h.cmd.Process.Pid }

// Write writes to the process's input without waiting for the process to read it. It reports false once the
// input is closed or the process has ended.
func (h *Handle) Write(data string) bool { return h.input.write(data) }

// End closes the process's input once what was written reached it.
func (h *Handle) End() { h.input.end() }

// Stop stops the process group: it asks it to terminate, kills it shortly after, and settles the result
// once termination is confirmed or the termination window passes.
func (h *Handle) Stop() {
	h.mu.Lock()
	defer h.mu.Unlock()
	if h.stopping || h.settled {
		return
	}
	h.stopping = true
	pid := h.Pid()
	_ = syscall.Kill(-pid, syscall.SIGTERM)
	h.killTimer = time.AfterFunc(min(500*time.Millisecond, h.termination/4), func() {
		_ = syscall.Kill(-pid, syscall.SIGKILL)
	})
	h.stopTimer = time.AfterFunc(h.termination, func() { h.finish(nil, false) })
}

// Done is closed once the result settled.
func (h *Handle) Done() <-chan struct{} { return h.done }

// Wait returns the result once the process and its group are gone, or the termination window passed without
// proof.
func (h *Handle) Wait() Result {
	<-h.done
	return h.result
}

// activity tells the watch the process wrote something.
func (h *Handle) activity() {
	h.mu.Lock()
	defer h.mu.Unlock()
	if !h.settled && h.opts.Watch != nil {
		h.opts.Watch.Output()
	}
}

func (h *Handle) collect(target *bytes.Buffer, chunk []byte) {
	h.activity()
	h.mu.Lock()
	h.collected += len(chunk)
	limit := h.opts.MaxOutputBytes
	if limit == 0 {
		limit = DefaultMaxOutputBytes
	}
	over := h.collected > limit
	if over {
		h.overflow = true
	} else {
		target.Write(chunk)
	}
	h.mu.Unlock()
	if over {
		h.Stop()
	}
}

func (h *Handle) stream(chunk []byte) {
	h.deliver.Lock()
	defer h.deliver.Unlock()
	h.activity()
	h.mu.Lock()
	settled := h.settled
	h.mu.Unlock()
	if !settled {
		h.opts.OnStdout(bytes.Clone(chunk))
	}
}

func (h *Handle) read(file *os.File, handle func([]byte)) {
	defer h.readersEnd.Done()
	buffer := make([]byte, 64*1024)
	for {
		n, err := file.Read(buffer)
		if n > 0 {
			handle(buffer[:n])
		}
		if err != nil {
			return
		}
	}
}

// close waits for the process to exit and its output to close, then for its whole group to be gone.
func (h *Handle) close() {
	_ = h.cmd.Wait()
	// The input of a process that exited is closed, as nothing can read it any more.
	h.input.destroy()
	h.readersEnd.Wait()
	// A process a signal ended has no exit code.
	var code *int
	if state := h.cmd.ProcessState; state != nil && state.ExitCode() >= 0 {
		c := state.ExitCode()
		code = &c
	}
	terminated := TerminateGroup(context.Background(), h.Pid(), h.termination)
	h.finish(code, terminated)
}

func (h *Handle) finish(code *int, terminated bool) {
	h.deliver.Lock()
	h.mu.Lock()
	if h.settled {
		h.mu.Unlock()
		h.deliver.Unlock()
		return
	}
	h.settled = true
	h.timer.Stop()
	if h.killTimer != nil {
		h.killTimer.Stop()
	}
	if h.stopTimer != nil {
		h.stopTimer.Stop()
	}
	h.stopAbort()
	unwatch := h.unwatch
	h.result = Result{
		Code:       code,
		Stdout:     jsjson.DecodeUTF8(h.out.Bytes()),
		Stderr:     jsjson.DecodeUTF8(h.err.Bytes()),
		Terminated: terminated,
		TimedOut:   h.timedOut,
		Aborted:    h.aborted,
		Overflow:   h.overflow,
		Stalled:    h.stalled,
	}
	if unwatch != nil {
		unwatch()
	}
	h.mu.Unlock()
	h.deliver.Unlock()
	h.input.destroy()
	if !terminated {
		// The process may outlive its result; nothing it still writes is read.
		h.stdout.Close()
		h.stderr.Close()
	}
	close(h.done)
}

// inputPipe is a process's input: writes queue without waiting for the process to read them, as a
// protocol peer's messages must never block the caller.
type inputPipe struct {
	mu     sync.Mutex
	cond   *sync.Cond
	file   *os.File
	queue  [][]byte
	open   bool
	ending bool
	closed bool
}

func newInputPipe(file *os.File) *inputPipe {
	p := &inputPipe{file: file, open: true}
	p.cond = sync.NewCond(&p.mu)
	return p
}

func (p *inputPipe) write(data string) bool {
	p.mu.Lock()
	defer p.mu.Unlock()
	if !p.open {
		return false
	}
	if data != "" {
		p.queue = append(p.queue, []byte(data))
		p.cond.Signal()
	}
	return true
}

func (p *inputPipe) end() {
	p.mu.Lock()
	defer p.mu.Unlock()
	p.open = false
	p.ending = true
	p.cond.Signal()
}

// destroy closes the input at once and drops what was not written yet.
func (p *inputPipe) destroy() {
	p.mu.Lock()
	defer p.mu.Unlock()
	p.open = false
	p.queue = nil
	p.closeFile()
	p.cond.Signal()
}

func (p *inputPipe) closeFile() {
	if !p.closed {
		p.closed = true
		p.file.Close()
	}
}

func (p *inputPipe) run() {
	p.mu.Lock()
	defer p.mu.Unlock()
	for {
		for len(p.queue) == 0 && !p.ending && !p.closed {
			p.cond.Wait()
		}
		if p.closed {
			return
		}
		if len(p.queue) == 0 {
			p.closeFile()
			return
		}
		chunk := p.queue[0]
		p.queue = p.queue[1:]
		p.mu.Unlock()
		_, err := p.file.Write(chunk)
		p.mu.Lock()
		if err != nil {
			// A process that closed its input reads nothing more.
			p.open = false
			p.queue = nil
			p.closeFile()
			return
		}
	}
}
