// Package task runs one round of the runtime's work, a readiness probe or a cached workspace's removal in a
// separate worker process, and relays its readiness, start, steps, model process watch events and outcome.
//
// The worker leads its own session and process group, starts from the command environment alone and talks to
// the task only over a private channel (see ChannelFD). An outcome it reports is proof only once the worker
// exited normally and its whole process group is gone; anything else is outcome_unknown. A message outside
// the protocol, or out of its order, makes the round's later result untrusted.
package task

import (
	"context"
	"errors"
	"fmt"
	"math"
	"os"
	"os/exec"
	"sort"
	"syscall"
	"time"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/runtime/process"
	"github.com/haandol/milo/server/internal/runtime/sandbox"
	"github.com/haandol/milo/server/internal/runtime/watch"
)

const (
	// startupTimeout is how long a worker has from its launch to the work's actual start.
	startupTimeout = 60 * time.Second
	// forceAfter is how long a stopped worker has to end on its own before its group is killed.
	forceAfter = 20 * time.Second
	// termination is how long a stopped round waits for the worker before it settles as unknown.
	termination = domain.TerminationGraceMS * time.Millisecond
	// groupTimeout is how long the task waits for a worker's group to disappear.
	groupTimeout = 5 * time.Second
	// discardProbe is the removal's time for the worker's sandbox probe.
	discardProbe = 60 * time.Second
)

// discardDeadline is how long a removal may take: the worker's sandbox probe, the declared language tools'
// installation and the hook, each within the hook's time limit, then the termination grace.
func discardDeadline(hook *contract.DiscardHook) time.Duration {
	var hookMS int64
	if hook != nil {
		hookMS = hook.TimeoutMS
		if hook.Tools != nil {
			hookMS *= 2
		}
	}
	return discardProbe + time.Duration(hookMS)*time.Millisecond + termination
}

// Error is a task that failed with the runtime contract's error code. Its message is the code alone.
type Error struct {
	Code contract.RuntimeError
}

func (e *Error) Error() string { return string(e.Code) }

// codeOf is err's runtime error code when it is an *Error, and fallback otherwise.
func codeOf(err error, fallback contract.RuntimeError) contract.RuntimeError {
	var failure *Error
	if errors.As(err, &failure) {
		return failure.Code
	}
	return fallback
}

// Outcome is how a round ended. Result and Error hold only once Terminated proves the worker and its group
// ended; ActiveMS is the time the work actually ran, at least what the worker reported.
type Outcome struct {
	Result     *contract.RuntimeResult `json:"result"`
	Error      *contract.RuntimeError  `json:"error"`
	Terminated bool                    `json:"terminated"`
	ActiveMS   int64                   `json:"activeMs"`
}

// DiscardResult is a cached workspace's removal: whether one was removed, and its `before_remove` hook's
// result when it ran one.
type DiscardResult struct {
	Discarded bool                 `json:"discarded"`
	Hook      *contract.HookResult `json:"hook"`
}

// Hooks are what a round tells its runtime as it runs. Ready and Started are required; Phase and Watch are
// optional.
type Hooks struct {
	// Ready is called only after the worker's actual native probe passed, and answers the loopback model
	// gateway's base URL. The model key is resolved outside the worker. An *Error it returns stops the round
	// with its code; any other error stops it as tool_unavailable.
	Ready func(ctx context.Context, readiness contract.RuntimeProbeReadiness) (baseURL string, err error)
	// Started is called once the work actually started, with the worker's Unix time in milliseconds.
	Started func(at int64)
	// Phase receives the step the running work reports; observation only.
	Phase func(phase contract.RuntimeObservationPhase)
	// Watch is where the work's model processes report their quiet time, and through which a stall order the
	// conductor step sends stops them; the task never times a stall itself.
	Watch *watch.Watch
}

// Task runs the runtime's rounds and probes.
type Task interface {
	// Probe answers the runtime's readiness from an actual native probe.
	Probe(ctx context.Context) (contract.RuntimeProbeReadiness, error)
	// Run runs one round of input.
	Run(ctx context.Context, input contract.RuntimeInput, hooks Hooks) Outcome
}

// Discarder removes a session's cached workspace.
type Discarder interface {
	// Discard removes the session's cached workspace after its `before_remove` hook (nil for none), in a
	// round's isolation; Discarded is false when there is none or session storage is off.
	Discard(ctx context.Context, hook *contract.DiscardHook) (DiscardResult, error)
}

// Options configure a ProcessTask.
type Options struct {
	// Model is the model the work uses.
	Model string
	// Sandbox is the isolation the worker builds.
	Sandbox sandbox.Options
	// Worker is the runtime worker's executable and its arguments.
	Worker []string
	// WorkspaceCache is the session storage where one request's modifying workspace stays between its rounds;
	// empty means session storage is off.
	WorkspaceCache string
}

// ProcessTask runs each round, probe and removal in its own worker process. HTTP never runs work; the task
// owns the process and its private channel. It is safe for concurrent use.
type ProcessTask struct {
	opts Options
}

var (
	_ Task      = (*ProcessTask)(nil)
	_ Discarder = (*ProcessTask)(nil)
)

// New returns a task that starts its workers as opts say.
func New(opts Options) *ProcessTask { return &ProcessTask{opts: opts} }

// Probe runs a worker that only probes its isolation. It fails with the worker's error code, or
// outcome_unknown when the worker's end was not proven.
func (t *ProcessTask) Probe(ctx context.Context) (contract.RuntimeProbeReadiness, error) {
	outcome, readiness := t.execute(ctx, nil, nil)
	if !outcome.Terminated || outcome.Error != nil || readiness == nil {
		code := contract.RuntimeErrorOutcomeUnknown
		if outcome.Error != nil {
			code = *outcome.Error
		}
		return contract.RuntimeProbeReadiness{}, &Error{Code: code}
	}
	return *readiness, nil
}

// Run runs one round of input in a worker. Cancelling ctx asks the worker to stop; a round whose worker's end
// is not proven settles as outcome_unknown.
func (t *ProcessTask) Run(ctx context.Context, input contract.RuntimeInput, hooks Hooks) Outcome {
	outcome, _ := t.execute(ctx, &input, &hooks)
	return outcome
}

// Discard removes the cached workspace in a worker, after its hook, under the same isolation as a round. As
// for a round, the answer holds only once the worker and its group, the hook's included, ended; otherwise it
// fails as outcome_unknown.
func (t *ProcessTask) Discard(ctx context.Context, hook *contract.DiscardHook) (DiscardResult, error) {
	if t.opts.WorkspaceCache == "" {
		return DiscardResult{}, nil
	}
	if ctx.Err() != nil {
		return DiscardResult{}, &Error{Code: contract.RuntimeErrorCancelled}
	}
	unknown := &Error{Code: contract.RuntimeErrorOutcomeUnknown}
	w, err := t.spawn()
	if err != nil {
		return DiscardResult{}, unknown
	}
	defer w.release()
	stop := func() (DiscardResult, error) {
		go process.TerminateGroup(context.Background(), w.pid, groupTimeout)
		return DiscardResult{}, unknown
	}
	discard := contract.Null[contract.DiscardHook]()
	if hook != nil {
		discard = contract.Of(*hook)
	}
	deadline := time.NewTimer(discardDeadline(hook))
	defer deadline.Stop()
	var reported *DiscardResult
	for {
		select {
		case <-ctx.Done():
			return stop()
		case <-deadline.C:
			return stop()
		case <-w.channel.failed:
			return stop()
		case stopped := <-w.closed:
			if reported != nil && stopped && w.exitCode != nil && *w.exitCode == 0 {
				return *reported, nil
			}
			return DiscardResult{}, unknown
		case item := <-w.lines:
			if item.end {
				w.channelEnded()
				continue
			}
			m, internal, err := parseMessage(item.line)
			switch {
			case internal:
			case err != nil:
				return stop()
			case m.kind == MessageBoot:
				w.channel.send(Launch{
					Type:           MessageLaunch,
					Model:          t.opts.Model,
					Sandbox:        NewLaunchSandbox(t.opts.Sandbox),
					WorkspaceCache: t.opts.WorkspaceCache,
					Discard:        discard,
				}, contract.ToolUnavailable)
			case m.kind == MessageDiscarded && reported == nil:
				reported = &m.discarded
			default:
				return stop()
			}
		case code := <-w.exited:
			w.processExited(code)
		}
	}
}

// worker is a started worker process and its channel.
type worker struct {
	cmd     *exec.Cmd
	pid     int
	channel *channel
	lines   chan inbound
	exited  chan *int
	// closed receives whether the group is gone once the worker exited and its channel ended.
	closed chan bool

	exitCode     *int
	exitSeen     bool
	channelEnd   bool
	closeStarted bool
}

// environment is the worker's whole environment: the command environment and the channel's description.
func environment() []string {
	variables := process.CommandEnvironment()
	variables[ChannelVariable] = fmt.Sprint(ChannelFD)
	variables[SerializationVariable] = "json"
	env := make([]string, 0, len(variables))
	for key, value := range variables {
		env = append(env, key+"="+value)
	}
	sort.Strings(env)
	return env
}

// spawn starts the worker in its own session, with no standard streams and the channel as its only other
// descriptor.
func (t *ProcessTask) spawn() (*worker, error) {
	if len(t.opts.Worker) == 0 {
		return nil, errors.New("no runtime worker")
	}
	fds, err := syscall.Socketpair(syscall.AF_UNIX, syscall.SOCK_STREAM|syscall.SOCK_CLOEXEC, 0)
	if err != nil {
		return nil, fmt.Errorf("worker channel: %w", err)
	}
	parent, child := os.NewFile(uintptr(fds[0]), "worker-channel"), os.NewFile(uintptr(fds[1]), "worker-channel")
	cmd := exec.Command(t.opts.Worker[0], t.opts.Worker[1:]...)
	cmd.Env = environment()
	cmd.ExtraFiles = []*os.File{child}
	cmd.SysProcAttr = &syscall.SysProcAttr{Setsid: true}
	err = cmd.Start()
	child.Close()
	if err != nil {
		parent.Close()
		return nil, fmt.Errorf("start worker: %w", err)
	}
	ch, err := newChannel(parent)
	if err != nil {
		process.TerminateGroup(context.Background(), cmd.Process.Pid, groupTimeout)
		go cmd.Wait()
		return nil, err
	}
	w := &worker{
		cmd:     cmd,
		pid:     cmd.Process.Pid,
		channel: ch,
		lines:   make(chan inbound),
		exited:  make(chan *int, 1),
		closed:  make(chan bool, 1),
	}
	go ch.read(w.lines)
	go func() {
		cmd.Wait()
		var code *int
		if status, ok := cmd.ProcessState.Sys().(syscall.WaitStatus); ok && status.Exited() {
			exit := status.ExitStatus()
			code = &exit
		}
		w.exited <- code
	}()
	return w, nil
}

func (w *worker) processExited(code *int) {
	w.exitCode, w.exitSeen = code, true
	w.maybeClose()
}

func (w *worker) channelEnded() {
	w.channelEnd = true
	w.maybeClose()
}

// maybeClose checks, once the worker exited and its channel ended, that its whole group is gone.
func (w *worker) maybeClose() {
	if w.closeStarted || !w.exitSeen || !w.channelEnd {
		return
	}
	w.closeStarted = true
	go func() { w.closed <- process.TerminateGroup(context.Background(), w.pid, groupTimeout) }()
}

// release disconnects the channel; the worker's process is still reaped once it exits.
func (w *worker) release() { w.channel.disconnect() }

// timerDelay is a Node timer's delay for ms: whole milliseconds, and one for a delay outside [1, 2^31-1].
func timerDelay(ms float64) time.Duration {
	if !(ms >= 1 && ms <= math.MaxInt32) {
		return time.Millisecond
	}
	return time.Duration(math.Trunc(ms)) * time.Millisecond
}

func channelOf(t *time.Timer) <-chan time.Time {
	if t == nil {
		return nil
	}
	return t.C
}

func stopTimer(t *time.Timer) {
	if t != nil {
		t.Stop()
	}
}

// round is one worker's run or probe; its state is owned by the loop in execute.
type round struct {
	ctx    context.Context
	task   *ProcessTask
	input  *contract.RuntimeInput
	hooks  *Hooks
	worker *worker

	outcome   *Outcome
	readiness *contract.RuntimeProbeReadiness
	started   time.Time
	isStarted bool
	booted    bool
	ready     bool
	runSent   bool
	finished  bool
	forced    bool
	aborted   bool
	failure   contract.RuntimeError
	unwatch   func()

	startup, kill, drain, deadline *time.Timer
	readyDone                      chan readyAnswer
	result                         Outcome
}

type readyAnswer struct {
	baseURL string
	err     error
}

func (t *ProcessTask) execute(ctx context.Context, input *contract.RuntimeInput, hooks *Hooks) (Outcome, *contract.RuntimeProbeReadiness) {
	if ctx.Err() != nil {
		cancelled := contract.RuntimeErrorCancelled
		return Outcome{Error: &cancelled, Terminated: true}, nil
	}
	w, err := t.spawn()
	if err != nil {
		unavailable := contract.ToolUnavailable
		return Outcome{Error: &unavailable, Terminated: true}, nil
	}
	r := &round{
		ctx: ctx, task: t, input: input, hooks: hooks, worker: w,
		startup:   time.NewTimer(startupTimeout),
		readyDone: make(chan readyAnswer, 1),
	}
	for !r.finished {
		// A cancelled context stops the round before anything else it handles, as an abort listener would.
		if ctx.Err() != nil && !r.aborted {
			r.aborted = true
			r.stop(contract.RuntimeErrorCancelled)
			continue
		}
		var done <-chan struct{}
		if !r.aborted {
			done = ctx.Done()
		}
		select {
		case <-done:
		case <-channelOf(r.startup):
			r.stop(contract.ToolUnavailable)
		case <-channelOf(r.deadline):
			r.stop(contract.RuntimeErrorBudgetExhausted)
		case <-channelOf(r.kill):
			r.forced = true
			go process.TerminateGroup(context.Background(), w.pid, groupTimeout)
		case <-channelOf(r.drain):
			r.finish(false)
		case code := <-w.channel.failed:
			r.stop(code)
		case answer := <-r.readyDone:
			r.answerReady(answer)
		case item := <-w.lines:
			if item.end {
				w.channelEnded()
			} else {
				r.handle(item.line)
			}
		case code := <-w.exited:
			w.processExited(code)
		case stopped := <-w.closed:
			r.finish(stopped && w.exitCode != nil && *w.exitCode == 0)
		}
	}
	return r.result, r.readiness
}

func (r *round) elapsed() int64 {
	if !r.isStarted {
		return 0
	}
	return int64((time.Since(r.started) + time.Millisecond - 1) / time.Millisecond)
}

func (r *round) finish(terminated bool) {
	if r.finished {
		return
	}
	r.finished = true
	for _, timer := range []*time.Timer{r.startup, r.kill, r.drain, r.deadline} {
		stopTimer(timer)
	}
	if r.unwatch != nil {
		r.unwatch()
	}
	r.worker.release()
	verified := terminated && !r.forced && r.outcome != nil && r.outcome.Terminated
	reported := int64(0)
	if r.outcome != nil {
		reported = r.outcome.ActiveMS
	}
	result := Outcome{ActiveMS: max(r.elapsed(), reported)}
	if verified {
		result.Result, result.Error, result.Terminated = r.outcome.Result, r.outcome.Error, true
		if r.failure != "" {
			failure := r.failure
			result.Error = &failure
		}
	} else {
		unknown := contract.RuntimeErrorOutcomeUnknown
		result.Error = &unknown
	}
	r.result = result
}

// stop asks the worker to stop once, kills its group if it does not end in time, and settles the round as
// unknown when even that is not proven within the termination grace. The first stop's code is the round's.
func (r *round) stop(code contract.RuntimeError) {
	if r.failure == "" {
		r.failure = code
	}
	if r.drain != nil || r.finished {
		return
	}
	if r.worker.channel.connected.Load() {
		r.worker.channel.send(cancelOrder{Type: MessageCancel}, "")
	}
	r.kill = time.NewTimer(forceAfter)
	r.drain = time.NewTimer(termination)
}

func (r *round) answerReady(answer readyAnswer) {
	if answer.err != nil {
		r.stop(codeOf(answer.err, contract.ToolUnavailable))
		return
	}
	if r.ctx.Err() != nil || r.failure != "" || !r.worker.channel.connected.Load() {
		r.stop(contract.RuntimeErrorCancelled)
		return
	}
	r.runSent = true
	r.worker.channel.send(runOrder{Type: MessageRun, BaseURL: answer.baseURL}, contract.ToolUnavailable)
}

func filled(value *string) bool { return value != nil && *value != "" }

// remaining is the input's budget in milliseconds.
func remaining(input *contract.RuntimeInput) float64 {
	if input.Kind == contract.Perform {
		if input.Work == nil {
			return 0
		}
		return input.Work.RemainingMS
	}
	if input.RemainingMS == nil {
		return 0
	}
	return *input.RemainingMS
}

// handle applies one worker message in the protocol's order.
func (r *round) handle(line []byte) {
	m, internal, err := parseMessage(line)
	if internal {
		return
	}
	if err != nil {
		r.stop(contract.InvalidInput)
		return
	}
	w := r.worker
	switch m.kind {
	case MessageBoot:
		if r.booted {
			r.stop(contract.InvalidInput)
			return
		}
		r.booted = true
		w.channel.send(Launch{
			Type:           MessageLaunch,
			Input:          r.input,
			Model:          r.task.opts.Model,
			Sandbox:        NewLaunchSandbox(r.task.opts.Sandbox),
			WorkspaceCache: r.task.opts.WorkspaceCache,
		}, contract.ToolUnavailable)
	case MessageReady:
		readiness := m.readiness
		if r.hooks == nil || r.ready || !r.booted || !readiness.Runtime || !filled(readiness.Codex) ||
			!filled(readiness.AdrWriter) || !filled(readiness.OntologyWriter) {
			r.stop(contract.InvalidInput)
			return
		}
		r.ready = true
		r.readiness = &readiness
		if r.ctx.Err() != nil || r.failure != "" {
			r.stop(contract.RuntimeErrorCancelled)
			return
		}
		ready := r.hooks.Ready
		go func() {
			baseURL, err := ready(r.ctx, readiness)
			r.readyDone <- readyAnswer{baseURL: baseURL, err: err}
		}()
	case MessageStarted:
		if r.hooks == nil || r.input == nil || !r.runSent || !r.ready || r.isStarted || r.failure != "" {
			r.stop(contract.InvalidInput)
			return
		}
		r.isStarted, r.started = true, time.Now()
		r.startup.Stop()
		r.hooks.Started(m.at)
		r.deadline = time.NewTimer(timerDelay(remaining(r.input)))
	case MessagePhase:
		// A step report before the work started or after its result is a protocol violation.
		if r.hooks == nil || !r.isStarted || r.outcome != nil || r.failure != "" {
			if r.failure == "" {
				r.stop(contract.InvalidInput)
			}
			return
		}
		if r.hooks.Phase != nil {
			r.hooks.Phase(m.phase)
		}
	case MessageModel:
		// A worker shutting down after a stop may still report: only the end of a wait counts then.
		if r.failure != "" {
			if m.event == watch.Idle && r.unwatch != nil {
				r.unwatch()
			}
			return
		}
		// Model processes run only while the work does.
		if r.hooks == nil || !r.isStarted || r.outcome != nil {
			r.stop(contract.InvalidInput)
			return
		}
		r.model(m.event)
	case MessageCompleted:
		if r.outcome != nil || (m.outcome.Result != nil && !r.isStarted) {
			r.stop(contract.InvalidInput)
			return
		}
		// A result message is not termination proof until the worker exits and its group disappears.
		outcome := m.outcome
		r.outcome = &outcome
	default:
		if r.input != nil || r.readiness != nil || m.kind != MessageProbed {
			r.stop(contract.InvalidInput)
			return
		}
		readiness := m.readiness
		r.readiness = &readiness
		r.outcome = &Outcome{Terminated: true}
	}
}

// model mirrors the worker's waiting model process on the hooks' watch: a stall order goes back to the
// worker, which stops the process only if it is still that quiet there.
func (r *round) model(event watch.Event) {
	switch event {
	case watch.Waiting:
		r.unwatch = nil
		if r.hooks.Watch != nil {
			ch := r.worker.channel
			r.unwatch = r.hooks.Watch.Begin(func(minimum time.Duration) {
				if ch.connected.Load() {
					ch.send(stallOrder{Type: MessageStall, QuietMS: minimum.Milliseconds()}, "")
				}
			})
		}
	case watch.Output:
		if r.hooks.Watch != nil {
			r.hooks.Watch.Output()
		}
	default:
		if r.unwatch != nil {
			r.unwatch()
		}
	}
}
