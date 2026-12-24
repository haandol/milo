// Package worker is the runtime worker: the child process the runtime task starts for each round, probe or
// cached workspace removal. It speaks the worker's side of the task's channel (see task.ChannelFD): it says
// it booted, takes one launch, probes its isolation, and then answers the probe, removes the cached workspace
// after its `before_remove` hook, or waits for the loopback model gateway and runs the round through the
// runner, reporting its start, steps, model process events and outcome. A cancel order, the channel's end or
// the end of its context stops the work; once the operation ended the worker closes the channel and returns.
//
// The launch carries only operation data and image tool paths; keys and signed object grants never enter it.
package worker

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"io"
	"math"
	"net/url"
	"os"
	"strconv"
	"strings"
	"sync"
	"time"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/runtime/codexappserver"
	"github.com/haandol/milo/server/internal/runtime/hooks"
	"github.com/haandol/milo/server/internal/runtime/languagetools"
	"github.com/haandol/milo/server/internal/runtime/process"
	"github.com/haandol/milo/server/internal/runtime/runner"
	"github.com/haandol/milo/server/internal/runtime/sandbox"
	"github.com/haandol/milo/server/internal/runtime/task"
	"github.com/haandol/milo/server/internal/runtime/watch"
	"github.com/haandol/milo/server/internal/runtime/workspace"
)

// ImageOntologyValidator is where the runtime image places the runner's ontology candidate validator
// (`packages/runner/assets/ontology-check.mjs` of the source tree). Like the TypeScript runner, which reads it
// beside its own package, the worker takes it from this fixed image path and not from the launch.
const ImageOntologyValidator = "/opt/milo/packages/runner/assets/ontology-check.mjs"

// modelReportInterval is how often at most the work's model output is reported to the task.
const modelReportInterval = time.Second

// Options configure a worker.
type Options struct {
	// OntologyValidator is the host path of the ontology candidate validator; ImageOntologyValidator when
	// empty.
	OntologyValidator string
}

func (o Options) ontologyValidator() string {
	if o.OntologyValidator == "" {
		return ImageOntologyValidator
	}
	return o.OntologyValidator
}

// Serve speaks the worker's side of the channel conn until the worker is done: when the channel ends before a
// launch, or once the launched operation ended, after which it closes conn. The end of ctx (a termination
// signal) stops the work as a cancel order does; the worker still answers a launch that comes after it.
func Serve(ctx context.Context, conn io.ReadWriteCloser, opts Options) {
	s := newSession(conn, opts)
	defer s.channel.close()
	stop := context.AfterFunc(ctx, s.cancel)
	defer stop()
	ended := make(chan struct{})
	go func() {
		defer close(ended)
		s.channel.read(s.handle)
		// The channel's end is a disconnect: the work stops and nothing more reaches the task.
		s.cancel()
	}()
	<-s.channel.send(message{Type: task.MessageBoot})
	select {
	case <-s.operated:
	case <-ended:
		s.mu.Lock()
		launched := s.launched
		s.mu.Unlock()
		if launched {
			<-s.operated
		}
	}
}

// session is one worker's state.
type session struct {
	opts    Options
	channel *channel
	watch   *watch.Watch
	// work is the operation's context; abort ends it.
	work  context.Context
	abort context.CancelFunc

	mu       sync.Mutex
	launched bool
	// armed is set once the work waits for its gateway; a gateway before it is dropped.
	armed    bool
	gateway  chan string
	operated chan struct{}
}

func newSession(conn io.ReadWriteCloser, opts Options) *session {
	work, abort := context.WithCancel(context.Background())
	s := &session{
		opts:     opts,
		channel:  newChannel(conn),
		work:     work,
		abort:    abort,
		gateway:  make(chan string, 1),
		operated: make(chan struct{}),
	}
	// The work's model processes report their quiet time to the task, which a stall order comes back from.
	s.watch = watch.Reported(func(event watch.Event) {
		s.channel.send(modelMessage{Type: task.MessageModel, Event: event})
	}, modelReportInterval)
	return s
}

// cancel stops the work and the wait for its gateway.
func (s *session) cancel() { s.abort() }

type message struct {
	Type string `json:"type"`
}

type modelMessage struct {
	Type  string      `json:"type"`
	Event watch.Event `json:"event"`
}

type readinessMessage struct {
	Type      string                         `json:"type"`
	Readiness contract.RuntimeProbeReadiness `json:"readiness"`
}

type startedMessage struct {
	Type string `json:"type"`
	At   int64  `json:"at"`
}

type phaseMessage struct {
	Type  string                           `json:"type"`
	Phase contract.RuntimeObservationPhase `json:"phase"`
}

type discardedMessage struct {
	Type      string               `json:"type"`
	Discarded bool                 `json:"discarded"`
	Hook      *contract.HookResult `json:"hook"`
}

type completedMessage struct {
	Type    string  `json:"type"`
	Outcome outcome `json:"outcome"`
}

// outcome is how the operation ended, as the worker reports it; it proves nothing until the worker ended
// normally.
type outcome struct {
	Result     *runner.Result         `json:"result"`
	Error      *contract.RuntimeError `json:"error"`
	Terminated bool                   `json:"terminated"`
	ActiveMS   int64                  `json:"activeMs"`
}

// handle applies one message the task sent. Anything that is not an object with a type is no message, and
// Node's own channel messages never reach a worker's handler.
func (s *session) handle(line []byte) {
	var fields map[string]json.RawMessage
	if json.Unmarshal(line, &fields) != nil || fields == nil {
		return
	}
	if command, ok := stringValue(fields["cmd"]); ok && len(command) > len("NODE_") && strings.HasPrefix(command, "NODE_") {
		return
	}
	kind, _ := stringValue(fields["type"])
	switch kind {
	case task.MessageCancel:
		s.cancel()
	case task.MessageStall:
		if quiet, ok := numberValue(fields["quietMs"]); ok {
			s.watch.Stall(milliseconds(quiet))
		}
	case task.MessageRun:
		baseURL, ok := stringValue(fields["baseUrl"])
		if !ok {
			return
		}
		if !loopbackGateway(baseURL) {
			s.cancel()
			return
		}
		s.mu.Lock()
		if s.armed {
			select {
			case s.gateway <- baseURL:
			default:
			}
		}
		s.mu.Unlock()
	case task.MessageLaunch:
		s.mu.Lock()
		launched := s.launched
		s.launched = true
		s.mu.Unlock()
		if !launched {
			go func() {
				defer close(s.operated)
				s.operate(fields)
			}()
		}
	}
}

// loopbackGateway reports whether baseURL is the loopback model gateway's: plain HTTP to 127.0.0.1 without
// credentials, at the /v1 route. Spellings that only a URL parser's normalization would make one are refused.
func loopbackGateway(baseURL string) bool {
	u, err := url.Parse(baseURL)
	if err != nil || u.Opaque != "" || u.Scheme != "http" || strings.HasPrefix(u.Host, "[") || u.Hostname() != "127.0.0.1" {
		return false
	}
	if u.User != nil {
		password, _ := u.User.Password()
		if u.User.Username() != "" || password != "" {
			return false
		}
	}
	if port := u.Port(); port != "" {
		if number, err := strconv.Atoi(port); err != nil || number > 65535 {
			return false
		}
	}
	return u.EscapedPath() == "/v1"
}

// launch is the operation a launch message names.
type launch struct {
	input   *contract.RuntimeInput
	model   string
	sandbox task.LaunchSandbox
	cache   string
	// discard is the removal hook's document; nil when the launch is no removal.
	discard json.RawMessage
}

var errLaunch = errors.New("invalid launch")

func parseLaunch(fields map[string]json.RawMessage) (launch, error) {
	var l launch
	if raw := fields["input"]; !isNull(raw) {
		var input contract.RuntimeInput
		if err := contract.Decode("runtimeInput", raw, &input); err != nil {
			return l, err
		}
		l.input = &input
	}
	l.model, _ = stringValue(fields["model"])
	raw := fields["sandbox"]
	if len(raw) == 0 || raw[0] != '{' || json.Unmarshal(raw, &l.sandbox) != nil {
		return l, errLaunch
	}
	l.cache, _ = stringValue(fields["workspaceCache"])
	l.discard = fields["discard"]
	return l, nil
}

// operate performs the launch and reports its answer or outcome; the channel closes after it.
func (s *session) operate(fields map[string]json.RawMessage) {
	var mu sync.Mutex
	var started time.Time
	active := func() int64 {
		mu.Lock()
		defer mu.Unlock()
		if started.IsZero() {
			return 0
		}
		return int64((time.Since(started) + time.Millisecond - 1) / time.Millisecond)
	}
	fail := func(err error) {
		code := codeOf(err, contract.InvalidInput)
		<-s.channel.send(completedMessage{Type: task.MessageCompleted, Outcome: outcome{
			Error:      &code,
			Terminated: code != contract.RuntimeErrorOutcomeUnknown,
			ActiveMS:   active(),
		}})
	}
	l, err := parseLaunch(fields)
	if err != nil {
		fail(err)
		return
	}
	isolation := sandbox.New(l.sandbox.Options())
	readiness, err := isolation.Probe(s.work)
	if err != nil {
		fail(err)
		return
	}
	// A request ended: its cached workspace goes, after the profile's `before_remove` hook ran on it with the
	// profile's declared language tools.
	if l.input == nil && l.discard != nil {
		result, err := s.discard(isolation, l)
		if err != nil {
			fail(err)
			return
		}
		<-s.channel.send(discardedMessage{Type: task.MessageDiscarded, Discarded: result.Discarded, Hook: result.Hook})
		return
	}
	if l.input == nil {
		<-s.channel.send(readinessMessage{Type: task.MessageProbed, Readiness: readiness})
		return
	}
	s.mu.Lock()
	s.armed = true
	s.mu.Unlock()
	<-s.channel.send(readinessMessage{Type: task.MessageReady, Readiness: readiness})
	var gatewayURL string
	select {
	case gatewayURL = <-s.gateway:
	case <-s.work.Done():
		fail(&runner.Error{Code: contract.RuntimeErrorCancelled})
		return
	}
	work := runner.New(runner.Options{
		Isolation:         runner.Sandboxed(isolation),
		Readiness:         readiness,
		Model:             l.model,
		GatewayURL:        gatewayURL,
		WorkspaceCache:    l.cache,
		OntologyValidator: s.opts.ontologyValidator(),
	})
	result, err := work.Run(s.work, *l.input, runner.Hooks{
		Started: func(at int64) {
			mu.Lock()
			started = time.Now()
			mu.Unlock()
			s.channel.send(startedMessage{Type: task.MessageStarted, At: at})
		},
		Phase: func(phase contract.RuntimeObservationPhase) {
			s.channel.send(phaseMessage{Type: task.MessagePhase, Phase: phase})
		},
		Watch: s.watch,
	})
	if err != nil {
		fail(err)
		return
	}
	activeMS := active()
	<-s.channel.send(completedMessage{Type: task.MessageCompleted, Outcome: outcome{
		Result:     &result,
		Error:      roundError(s.work.Err() != nil, activeMS, *l.input, result),
		Terminated: true,
		ActiveMS:   activeMS,
	}})
}

// discard removes the cached workspace after its hook, which runs in a task directory of its own under the
// work root.
func (s *session) discard(isolation *sandbox.Sandbox, l launch) (workspace.Discarded, error) {
	var hook *contract.DiscardHook
	if err := contract.Decode("discardHook", l.discard, &hook); err != nil {
		return workspace.Discarded{}, err
	}
	var beforeRemove func(ctx context.Context, path string) (contract.HookResult, error)
	if hook != nil {
		beforeRemove = func(ctx context.Context, path string) (contract.HookResult, error) {
			parent := l.sandbox.WorkRoot
			if parent == "" {
				parent = os.TempDir()
			}
			root, err := os.MkdirTemp(parent, "discard-")
			if err != nil {
				return contract.HookResult{}, err
			}
			return languagetools.RunRemovalHook(ctx, isolation, languagetools.Removal{
				Root:      root,
				Workspace: path,
				Script:    hook.Script,
				Timeout:   time.Duration(hook.TimeoutMS) * time.Millisecond,
				Tools:     languagetools.Declared(hook.Tools),
			})
		}
	}
	return workspace.DiscardCache(s.work, l.cache, beforeRemove)
}

// roundError is the error a round that returned a result reports: cancelled once it was stopped, an
// exhausted budget once it ran its whole allowance, and invalid input for interrupted work.
func roundError(aborted bool, activeMS int64, input contract.RuntimeInput, result runner.Result) *contract.RuntimeError {
	code := contract.RuntimeError("")
	switch {
	case aborted:
		code = contract.RuntimeErrorCancelled
	case exhausted(activeMS, input):
		code = contract.RuntimeErrorBudgetExhausted
	case result.Work != nil && result.Work.Interrupted != nil && *result.Work.Interrupted:
		code = contract.InvalidInput
	default:
		return nil
	}
	return &code
}

// exhausted reports whether the work ran its input's whole allowance; an input without one never does.
func exhausted(activeMS int64, input contract.RuntimeInput) bool {
	if input.Kind == contract.Perform {
		return input.Work != nil && float64(activeMS) >= input.Work.RemainingMS
	}
	return input.RemainingMS != nil && float64(activeMS) >= *input.RemainingMS
}

// codeOf is the runtime error code err carries when a runtime part reported its failure with one, and
// fallback otherwise: no parse or file system detail becomes a code.
func codeOf(err error, fallback contract.RuntimeError) contract.RuntimeError {
	var (
		round     *runner.Error
		isolation *sandbox.Error
		files     *workspace.Error
		proc      *process.Error
		hook      *hooks.Error
		appServer *codexappserver.Error
	)
	switch {
	case errors.As(err, &round):
		return round.Code
	case errors.As(err, &isolation):
		return isolation.Code
	case errors.As(err, &files):
		return files.Code
	case errors.As(err, &proc):
		return proc.Code
	case errors.As(err, &hook):
		return hook.Code
	case errors.As(err, &appServer):
		return appServer.Code
	}
	return fallback
}

func isNull(raw json.RawMessage) bool { return bytes.Equal(raw, []byte("null")) }

func stringValue(raw json.RawMessage) (string, bool) {
	var value string
	if len(raw) == 0 || raw[0] != '"' || json.Unmarshal(raw, &value) != nil {
		return "", false
	}
	return value, true
}

// numberValue accepts any JSON number.
func numberValue(raw json.RawMessage) (float64, bool) {
	var value float64
	if len(raw) == 0 || (raw[0] != '-' && (raw[0] < '0' || raw[0] > '9')) || json.Unmarshal(raw, &value) != nil {
		return 0, false
	}
	return value, true
}

// milliseconds is ms as a duration, bounded to what a duration holds.
func milliseconds(ms float64) time.Duration {
	nanoseconds := ms * float64(time.Millisecond)
	switch {
	case nanoseconds >= math.MaxInt64:
		return math.MaxInt64
	case nanoseconds <= math.MinInt64:
		return math.MinInt64
	}
	return time.Duration(nanoseconds)
}
