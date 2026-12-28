// Package runner carries one round of the runtime's work inside the task process, after the actual sandbox
// probe: it prepares the round's workspace (or reuses the request's cached one), installs the declared language
// tools, runs the workspace hooks, drives Codex in the sandbox (a one-shot invocation, or an app-server thread
// for a modifying round), works a change run's plan, build and evaluation phases, runs the evaluation probes,
// a profile's workflow steps, a baseline's factory verification and the registered checks, and returns the
// candidate and the evidence it observed itself.
//
// Everything a result carries is the runner's own observation: changes are read from the workspace tree,
// checks are the commands it ran, artifact digests are its own. A candidate's claims about its changes or
// checks are never trusted. Raw process output, prompts and model reasoning never leave the runner except
// as the bounded tails the contract names.
package runner

import (
	"context"
	"encoding/json"
	"errors"
	"math"
	"os"
	"time"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/runtime/codexappserver"
	"github.com/haandol/milo/server/internal/runtime/evaluationfiles"
	"github.com/haandol/milo/server/internal/runtime/hooks"
	"github.com/haandol/milo/server/internal/runtime/process"
	"github.com/haandol/milo/server/internal/runtime/sandbox"
	"github.com/haandol/milo/server/internal/runtime/watch"
	"github.com/haandol/milo/server/internal/runtime/workflowartifacts"
	"github.com/haandol/milo/server/internal/runtime/workspace"
)

// InputRequestedSummary is the summary the runner gives a turn that asked for user input or an approval it
// never receives.
const InputRequestedSummary = "Codex asked for user input or an approval. The turn ended without either and the round continued with the workspace it left."

// Isolation is the task session's sandbox as the runner uses it: hooks and checks, one-shot Codex invocations,
// Codex's configuration and its long-lived app-server session. Sandboxed adapts a *sandbox.Sandbox.
type Isolation interface {
	// Command runs a hook, check, probe or preview in the isolation.
	Command(ctx context.Context, workspace string, command []string, opts sandbox.CommandOptions) (process.Result, error)
	// Bun is the command that runs one of Milo's own scripts with the Bun the isolation mounts.
	Bun(args ...string) []string
	// Options are the sandbox's options as given.
	Options() sandbox.Options
	// Codex runs the Codex CLI once.
	Codex(ctx context.Context, workspace string, args []string, opts sandbox.CodexOptions) (process.Result, error)
	// CodexConfiguration is the `-c` options every Codex invocation runs with.
	CodexConfiguration(readOnly bool, gateway, model string, effort sandbox.Effort, tools *sandbox.Tools) []string
	// CodexSession starts the app-server in the isolation of a modifying invocation.
	CodexSession(ctx context.Context, workspace string, args []string, opts sandbox.SessionOptions) (codexappserver.Session, error)
}

type sandboxed struct{ *sandbox.Sandbox }

func (s sandboxed) CodexSession(ctx context.Context, workspace string, args []string, opts sandbox.SessionOptions) (codexappserver.Session, error) {
	handle, err := s.Sandbox.CodexSession(ctx, workspace, args, opts)
	if err != nil {
		return nil, err
	}
	return handle, nil
}

// Sandboxed is the runner's isolation over the task session's sandbox.
func Sandboxed(s *sandbox.Sandbox) Isolation { return sandboxed{s} }

// Options configure a Runner. The runner is constructed only inside the task process, after the actual
// sandbox probe whose readiness it carries.
type Options struct {
	Isolation Isolation
	Readiness contract.RuntimeProbeReadiness
	Model     string
	// GatewayURL is the loopback model gateway's base URL.
	GatewayURL string
	// Egress replaces the hooks' egress proxy resolution and connection; tests map names to local servers.
	Egress hooks.Egress
	// WorkspaceCache is the session storage that keeps one request's modifying workspace between its rounds;
	// empty means session storage is off.
	WorkspaceCache string
	// VerificationCheckTimeout is each factory-definition check's own time limit;
	// factoryverification.CheckTimeout when zero.
	VerificationCheckTimeout time.Duration
	// OntologyValidator is the host path of the ontology candidate validator script (the runner's
	// `ontology-check.mjs` asset), mounted read-only into the validation's isolation.
	OntologyValidator string
}

// Runner carries rounds of work. It holds no state between rounds and is safe for concurrent use.
type Runner struct {
	opts Options
	// now is the monotonic clock in milliseconds that deadlines and durations are measured with.
	now func() float64
}

var epoch = time.Now()

// New returns the runner the options describe.
func New(opts Options) *Runner {
	return &Runner{opts: opts, now: func() float64 { return float64(time.Since(epoch)) / float64(time.Millisecond) }}
}

// Hooks are what a round tells its caller as it runs; every one is optional.
type Hooks struct {
	// Started is called once the work actually started, with the Unix time in milliseconds.
	Started func(at int64)
	// Phase receives the step the running work reports; display only, it never changes the work.
	Phase func(phase contract.RuntimeObservationPhase)
	// Watch is where the work's model processes report their quiet time, and through which a stall order
	// stops them.
	Watch *watch.Watch
}

// Result is a round's result: exactly one of a work result, a pull request review or a head re-check.
type Result struct {
	Work   *contract.RuntimeWorkResult
	Review *contract.RuntimeReviewResult
	Check  *contract.RuntimeCheckResult
}

// MarshalJSON writes the result that is set, as the runtime contract's runtimeResult.
func (r Result) MarshalJSON() ([]byte, error) {
	switch {
	case r.Work != nil:
		return json.Marshal(r.Work)
	case r.Review != nil:
		return json.Marshal(r.Review)
	case r.Check != nil:
		return json.Marshal(r.Check)
	}
	return []byte("null"), nil
}

// Error is a round that failed with the runtime contract's error code. Its message is the code alone, so it
// never carries process output, model text or paths.
type Error struct {
	Code contract.RuntimeError
}

func (e *Error) Error() string { return string(e.Code) }

func failure(code contract.RuntimeError) error { return &Error{Code: code} }

// codeOf is the runtime error code err carries, outermost first, or empty when it carries none: what the
// TypeScript runtime throws as a RuntimeFailure. Any other failure (a parse, a file system error) has none.
func codeOf(err error) contract.RuntimeError {
	for err != nil {
		switch e := err.(type) {
		case *Error:
			return e.Code
		case *workspace.Error:
			return e.Code
		case *sandbox.Error:
			return e.Code
		case *process.Error:
			return e.Code
		case *hooks.Error:
			return e.Code
		case *codexappserver.Error:
			return e.Code
		case *evaluationfiles.Error:
			return e.Code
		case *workflowartifacts.Error:
			return e.Code
		}
		if joined, ok := err.(interface{ Unwrap() []error }); ok {
			for _, inner := range joined.Unwrap() {
				if code := codeOf(inner); code != "" {
					return code
				}
			}
			return ""
		}
		err = errors.Unwrap(err)
	}
	return ""
}

// fatal is a failure a plan or an evaluation phase never turns into a result.
func fatal(err error) bool { return codeOf(err) == contract.RuntimeErrorOutcomeUnknown }

// stopping is a failure that ends the task rather than only the step or model output that met it.
func stopping(err error) bool {
	switch codeOf(err) {
	case contract.RuntimeErrorOutcomeUnknown, contract.RuntimeErrorCancelled, contract.RuntimeErrorBudgetExhausted:
		return true
	}
	return false
}

// Run carries one round: source preparation, model work, validation and cleanup all consume the input's
// active allowance, which starts once the input is admitted. The task root is removed afterwards unless the
// round ended with an unconfirmed outcome. A failure is an *Error.
func (r *Runner) Run(ctx context.Context, input contract.RuntimeInput, h Hooks) (Result, error) {
	t := &task{r: r, opts: r.opts, iso: r.opts.Isolation, watch: h.Watch, phase: h.Phase, limits: checkLimits(input)}
	return t.run(ctx, input, h.Started)
}

// task is one round in progress.
type task struct {
	r     *Runner
	opts  Options
	iso   Isolation
	watch *watch.Watch
	phase func(contract.RuntimeObservationPhase)
	// tools are the language tools this task installed; every later process of the task runs with them.
	tools *sandbox.Tools
	// deadline is the round's end on the runner's clock, in milliseconds.
	deadline float64
	// limits are the time limits the input's registered checks declare, by check; a workflow step's copy of
	// a registered check runs within the registered check's own limit.
	limits map[string]int64
}

// report passes the current step on; a report never changes the work.
func (t *task) report(phase contract.RuntimeObservationPhase) {
	if t.phase == nil {
		return
	}
	defer func() { _ = recover() }()
	t.phase(phase)
}

func (t *task) now() float64 { return t.r.now() }

// expired reports whether the round was cancelled or reached its deadline.
func (t *task) expired(ctx context.Context) bool { return ctx.Err() != nil || t.now() >= t.deadline }

// remaining is what is left of the round: cancelled once its context ended, budget_exhausted once nothing is.
func (t *task) remaining(ctx context.Context) (time.Duration, error) {
	if ctx.Err() != nil {
		return 0, failure(contract.RuntimeErrorCancelled)
	}
	remaining := math.Floor(t.deadline - t.now())
	if remaining <= 0 {
		return 0, failure(contract.RuntimeErrorBudgetExhausted)
	}
	return time.Duration(remaining) * time.Millisecond, nil
}

// deadlineTime is the round's deadline on the wall clock.
func (t *task) deadlineTime() time.Time {
	return time.Now().Add(time.Duration((t.deadline - t.now()) * float64(time.Millisecond)))
}

func (t *task) run(parent context.Context, input contract.RuntimeInput, started func(int64)) (Result, error) {
	readiness := t.opts.Readiness
	if !readiness.Runtime || empty(readiness.Codex) || empty(readiness.AdrWriter) || empty(readiness.OntologyWriter) {
		return Result{}, failure(contract.ToolUnavailable)
	}
	if input.Kind == contract.Perform {
		if input.Work == nil {
			return Result{}, failure(contract.InvalidInput)
		}
		run := input.Work.Run
		if (run.Model != nil && *run.Model != t.opts.Model) ||
			(run.ToolVersion != nil && *run.ToolVersion != *readiness.Codex) ||
			input.Work.Snapshot.SHA != run.SourceSHA || run.CancelRequested {
			return Result{}, failure(contract.RuntimeErrorNotReady)
		}
	}
	if parent.Err() != nil {
		return Result{}, failure(contract.RuntimeErrorCancelled)
	}
	budget := 0.0
	if input.Kind == contract.Perform {
		budget = input.Work.RemainingMS
	} else if input.RemainingMS != nil {
		budget = *input.RemainingMS
	}
	t.deadline = t.now() + budget
	if started != nil {
		started(time.Now().UnixMilli())
	}
	ctx, cancel := context.WithCancel(parent)
	defer cancel()
	timer := time.AfterFunc(time.Duration(budget*float64(time.Millisecond)), cancel)
	defer timer.Stop()
	parentRoot := t.iso.Options().WorkRoot
	if parentRoot == "" {
		parentRoot = os.TempDir()
	}
	if err := os.MkdirAll(parentRoot, 0o700); err != nil {
		return Result{}, failure(contract.InternalError)
	}
	root, err := os.MkdirTemp(parentRoot, "milo-work-")
	if err != nil {
		return Result{}, failure(contract.InternalError)
	}
	state := newRound(input)
	preserve := false
	defer func() {
		if !preserve {
			_ = os.RemoveAll(root)
		}
	}()
	result, err := t.execute(ctx, parent, input, root, state)
	if err == nil {
		result, err = t.closeRound(ctx, result, root, state)
	}
	if err != nil {
		code := codeOf(err)
		preserve = code == contract.RuntimeErrorOutcomeUnknown
		if code == "" {
			code = contract.InvalidInput
		}
		return Result{}, failure(code)
	}
	return result, nil
}

// changePhase is the phase of a change run an execution works; pull request rounds and improvement points
// send none and build. Other kinds have no phase.
func changePhase(work *contract.RuntimeWorkInput) contract.RuntimeWorkInputPhase {
	if work.Run.Kind != contract.RuntimeReviewEvidenceSessionProfileStageChange {
		return ""
	}
	if work.Phase != nil {
		return *work.Phase
	}
	return contract.RuntimeWorkInputPhaseBuild
}

func empty(value *string) bool { return value == nil || *value == "" }
