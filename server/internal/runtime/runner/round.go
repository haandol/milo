package runner

import (
	"context"
	"math"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"time"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/runtime/factoryverification"
	"github.com/haandol/milo/server/internal/runtime/hooks"
	"github.com/haandol/milo/server/internal/runtime/languagetools"
	"github.com/haandol/milo/server/internal/runtime/prompts"
	"github.com/haandol/milo/server/internal/runtime/sandbox"
	"github.com/haandol/milo/server/internal/runtime/workspace"
)

// round is one round's workspace hooks and what the round observed outside the candidate.
type round struct {
	workspace *workspace.Workspace
	hooks     *contract.FactoryHooks
	// tools are the language tools this task installs before anything of the profile runs; nil declares none.
	tools   contract.Record[string]
	results []contract.HookResult
	// afterRunDue means Codex may have run in this round and `afterRun` has not run yet.
	afterRunDue bool
	rateLimits  *contract.RuntimeWorkResultRateLimits
	// created is whether the workspace was made for this round rather than reused from the request's cache;
	// nil before a modifying round opened it.
	created *bool
	cache   *contract.RuntimeWorkResultWorkspace
	// factory is a baseline run's factory-definition verification, done before its import.
	factory *contract.FactoryVerificationOutput
}

// newRound is the round state of an input. Workspace hooks belong to modifying rounds, a change run's builds;
// every other task, the plan and evaluation phases included, keeps its fixed shape. The declared language
// tools serve a build, the probes of an evaluation and a head's re-check; a plan runs nothing it would need
// them for. A UI test side prepares its own workspaces outside the round's hooks.
func newRound(input contract.RuntimeInput) *round {
	state := &round{results: []contract.HookResult{}}
	if input.Kind == contract.KindCheck {
		state.tools = input.Tools
		return state
	}
	if input.Kind != contract.Perform {
		return state
	}
	phase := changePhase(input.Work)
	factory := input.Work.Run.Profile.Factory
	if factory == nil {
		return state
	}
	if phase == contract.RuntimeWorkInputPhaseBuild {
		state.hooks = factory.Hooks
	}
	if phase == contract.RuntimeWorkInputPhaseBuild || phase == contract.Evaluate {
		state.tools = factory.Tools
	}
	return state
}

func script(value *string) (string, bool) {
	if value == nil || *value == "" {
		return "", false
	}
	return *value, true
}

// verifiedChecks are the checks a verification passed: the only ones the import is told were confirmed.
func (state *round) verifiedChecks() (bool, []domain.DevelopmentCheck) {
	if state.factory == nil {
		return false, nil
	}
	checks := []domain.DevelopmentCheck{}
	for _, check := range state.factory.Checks {
		if check.Status == contract.FactoryVerificationOutputCheckStatusPassed {
			checks = append(checks, domain.DevelopmentCheck{Name: check.Name, Command: check.Command})
		}
	}
	return true, checks
}

// hook runs one hook in the workspace at path and records it. A failure to run it at all is recorded as
// failed; only a cancellation, the deadline or an unconfirmed end stops the round.
func (t *task) hook(ctx context.Context, root string, state *round, path string, hook contract.HookResultHook, script string) (contract.HookResult, error) {
	remaining, err := t.remaining(ctx)
	if err != nil {
		return contract.HookResult{}, err
	}
	limits := contract.FactoryHooks{}
	if state.hooks != nil {
		limits = *state.hooks
	}
	result, err := hooks.RunHook(ctx, t.iso, hooks.Hook{
		Root:            root,
		Workspace:       path,
		Hook:            hook,
		Script:          script,
		Timeout:         hooks.Timeout(limits, remaining),
		Egress:          t.opts.Egress,
		Tools:           t.tools,
		DependencyCache: true,
	})
	if err != nil {
		if stopping(err) {
			return contract.HookResult{}, err
		}
		result = contract.HookResult{Hook: hook, Status: contract.HookResultStatusFailed, DurationMS: 0, Output: ""}
	}
	state.results = append(state.results, result)
	return result, nil
}

// installTools installs the declared language tools, before any hook and model process of the task, within
// the hooks' time limit of limit, and records the step with the hooks. Afterwards every process of the task
// runs with them. A failure or timeout is returned, and the caller then ends without Codex, as after a failed
// `afterCreate`; without declared tools nothing is installed and PATH stays fixed.
func (t *task) installTools(ctx context.Context, root string, state *round, limit contract.FactoryHooks) (*contract.HookResult, error) {
	if len(state.tools) == 0 {
		return nil, nil
	}
	remaining, err := t.remaining(ctx)
	if err != nil {
		return nil, err
	}
	installed, err := languagetools.Install(ctx, t.iso, languagetools.Installation{
		Root:    root,
		Tools:   languagetools.Declared(state.tools),
		Timeout: hooks.Timeout(limit, remaining),
		Egress:  t.opts.Egress,
	})
	if err != nil {
		if stopping(err) {
			return nil, err
		}
		installed = languagetools.Installed{Result: contract.HookResult{Hook: contract.HookResultHookInstallTools, Status: contract.HookResultStatusFailed}}
	}
	state.results = append(state.results, installed.Result)
	if _, err := t.remaining(ctx); err != nil {
		return nil, err
	}
	if installed.Tools == nil {
		result := installed.Result
		return &result, nil
	}
	t.tools = installed.Tools
	return nil, nil
}

// prepareHooks runs `afterCreate` and then `beforeRun`, right after the round's workspace is prepared and
// before Codex. The tree they leave becomes the baseline, so files only they changed never enter the candidate.
// The first failure or timeout is returned; the round then ends without Codex.
func (t *task) prepareHooks(ctx context.Context, root string, state *round) (*contract.HookResult, error) {
	hookScripts := state.hooks
	ws := state.workspace
	_, afterCreate := script(hookScripts.AfterCreate)
	_, beforeRun := script(hookScripts.BeforeRun)
	if !afterCreate && !beforeRun {
		return nil, nil
	}
	prepared, err := ws.Tree()
	if err != nil {
		return nil, err
	}
	var failed *contract.HookResult
	run := func() error {
		for _, step := range []struct {
			hook   contract.HookResultHook
			script *string
		}{{contract.HookResultHookAfterCreate, hookScripts.AfterCreate}, {contract.BeforeRun, hookScripts.BeforeRun}} {
			text, ok := script(step.script)
			// A reused workspace was already prepared when it was made; only `beforeRun` runs every round.
			if !ok || (step.hook == contract.HookResultHookAfterCreate && state.created != nil && !*state.created) {
				continue
			}
			result, err := t.hook(ctx, root, state, ws.Path, step.hook, text)
			if err != nil {
				return err
			}
			if _, err := t.remaining(ctx); err != nil {
				return err
			}
			if result.Status != contract.HookResultStatusPassed {
				failed = &result
				return nil
			}
		}
		return nil
	}
	runErr := run()
	if err := ws.Rebase(prepared); err != nil {
		return nil, err
	}
	if runErr != nil {
		return nil, runErr
	}
	return failed, nil
}

// discard runs `before_remove` on a cached workspace about to be replaced; recorded only, it never stops
// the round.
func (t *task) discard(ctx context.Context, root string, state *round, path string) error {
	if state.hooks == nil {
		return nil
	}
	text, ok := script(state.hooks.BeforeRemove)
	if !ok {
		return nil
	}
	if _, err := t.hook(ctx, root, state, path, contract.BeforeRemove, text); err != nil && codeOf(err) == contract.RuntimeErrorOutcomeUnknown {
		return err
	}
	return nil
}

// notRun records a hook the round owed and could not run: its time ended or it was cancelled.
func (r *round) notRun(hook contract.HookResultHook) {
	owed := true
	r.results = append(r.results, contract.HookResult{Hook: hook, Status: contract.HookResultStatusTimedOut, NotRun: &owed})
}

// afterRun runs `afterRun` once Codex ended, recorded only; what it changes stays out of the candidate.
func (t *task) afterRun(ctx context.Context, root string, state *round) error {
	if !state.afterRunDue {
		return nil
	}
	state.afterRunDue = false
	if state.hooks == nil {
		return nil
	}
	text, ok := script(state.hooks.AfterRun)
	if !ok || state.workspace == nil {
		return nil
	}
	if t.expired(ctx) {
		state.notRun(contract.AfterRun)
		return nil
	}
	view, err := state.workspace.Tree()
	if err != nil {
		return err
	}
	if _, err := t.hook(ctx, root, state, state.workspace.Path, contract.AfterRun, text); err != nil {
		return err
	}
	return state.workspace.Rebase(view)
}

// closeRound runs the round's remaining hooks before cleanup and adds what the result carries about them. The
// end of a round in the request's cached workspace is recorded for reuse, except for a round that crossed an
// isolation boundary.
func (t *task) closeRound(ctx context.Context, result Result, root string, state *round) (Result, error) {
	if result.Work == nil {
		return result, nil
	}
	closed := *result.Work
	if _, ok := closed.RateLimits.Get(); !ok && state.rateLimits != nil {
		closed.RateLimits = contract.Of(*state.rateLimits)
	}
	if state.factory != nil {
		closed.FactoryVerification = state.factory
	}
	if state.hooks != nil && state.workspace != nil {
		err := func() error {
			if err := t.afterRun(ctx, root, state); err != nil {
				return err
			}
			// A cached workspace stays for the request's next round; it is removed, after its hook, when replaced.
			text, ok := script(state.hooks.BeforeRemove)
			removed := state.cache == nil || state.cache.State == contract.Off
			if !ok || !removed {
				return nil
			}
			if t.expired(ctx) {
				state.notRun(contract.BeforeRemove)
				return nil
			}
			_, err := t.hook(ctx, root, state, state.workspace.Path, contract.BeforeRemove, text)
			return err
		}()
		// These hooks never change the round's result; only an unconfirmed end of one is not recoverable.
		if err != nil && codeOf(err) == contract.RuntimeErrorOutcomeUnknown {
			return Result{}, err
		}
	}
	// Every round that used the cache says so, whether or not the profile has workspace hooks.
	if state.cache != nil {
		closed.Workspace = state.cache
		// A round that crossed an isolation boundary may have left anything anywhere in the workspace, ignored
		// paths included: its end is never recorded, so the next round makes the workspace again.
		violated := closed.IsolationViolated != nil && *closed.IsolationViolated
		if state.cache.State != contract.Off && t.opts.WorkspaceCache != "" && closed.Candidate.Kind == changeKind && !violated {
			// A made workspace is prepared once `after_create` passed in it, or when the profile has none.
			declared := false
			if state.hooks != nil {
				_, declared = script(state.hooks.AfterCreate)
			}
			prepared := !declared || slices.ContainsFunc(state.results, func(hook contract.HookResult) bool {
				return hook.Hook == contract.HookResultHookAfterCreate && hook.Status == contract.HookResultStatusPassed
			})
			// Without the record the next round makes the workspace again.
			_ = workspace.CloseRound(t.opts.WorkspaceCache, closed.Candidate.Changes, prepared)
		}
	}
	if len(state.results) > 0 {
		closed.Hooks = slices.Clone(state.results)
	}
	return Result{Work: &closed}, nil
}

// verifyFactory verifies a factory definition for a baseline run, before its import, in a workspace of its
// own made from the baseline commit. The declared language tools are installed and then `after_create` runs,
// each like a modifying round's preparation: no secrets, egress only through the filtering proxy to public
// addresses, the hooks' time limit. Each check then runs as a registered check does, with only a loopback of its
// own and no secrets, within its own time limit (the one it declares, else the default) and what remains of the
// run; one that reaches its limit is stopped and excluded as timed out, and the next one runs. A preparation step
// that fails or times out excludes every check with its reason, and none runs. Raw output never leaves the runner; only the reason it shows. The installed
// tools serve these checks only: the import afterwards runs with the fixed PATH. A cancellation, the run's
// deadline and an unconfirmed end stop the run.
func (t *task) verifyFactory(ctx context.Context, root string, work *contract.RuntimeWorkInput, verification *contract.FactoryVerificationInput) (*contract.FactoryVerificationOutput, error) {
	directory := filepath.Join(root, "factory-verification")
	if err := os.Mkdir(directory, 0o700); err != nil {
		return nil, err
	}
	limits := contract.FactoryHooks{}
	if _, ok := script(verification.AfterCreate); ok {
		limits.AfterCreate = verification.AfterCreate
	}
	if verification.HookTimeoutMS != nil && *verification.HookTimeoutMS != 0 {
		limits.TimeoutMS = verification.HookTimeoutMS
	}
	state := &round{hooks: &limits, tools: verification.Tools, results: []contract.HookResult{}}
	t.report(contract.Checking)
	defer func() {
		t.tools = nil
		_ = os.RemoveAll(directory)
	}()
	ws, err := workspace.Prepare(ctx, directory, work.Snapshot, nil)
	if err != nil {
		return nil, err
	}
	state.workspace = ws
	failed, err := t.installTools(ctx, root, state, limits)
	if err != nil {
		return nil, err
	}
	if text, ok := script(limits.AfterCreate); failed == nil && ok {
		result, err := t.hook(ctx, root, state, ws.Path, contract.HookResultHookAfterCreate, text)
		if err != nil {
			return nil, err
		}
		if _, err := t.remaining(ctx); err != nil {
			return nil, err
		}
		if result.Status != contract.HookResultStatusPassed {
			failed = &result
		}
	}
	limit := t.opts.VerificationCheckTimeout
	if limit == 0 {
		limit = DefaultCheckTimeout
	}
	checks := []contract.FactoryVerificationOutputCheck{}
	for _, check := range verification.Checks {
		if failed != nil {
			step := contract.FactoryVerificationOutputCheckStepAfterCreate
			if failed.Hook == contract.HookResultHookInstallTools {
				step = contract.FactoryVerificationOutputCheckStepInstallTools
			}
			checks = append(checks, contract.FactoryVerificationOutputCheck{
				Command: check.Command, Name: check.Name,
				Status: contract.FactoryVerificationOutputCheckStatusExcluded,
				Reason: pointer(factoryverification.PreparationExclusion(*failed)),
				Step:   step, ExitCode: nil, DurationMS: 0,
			})
			continue
		}
		started := t.now()
		remaining, err := t.remaining(ctx)
		if err != nil {
			return nil, err
		}
		// A check that hangs ends at its own limit, so the next check still runs and the import still follows.
		result, err := t.iso.Command(ctx, ws.Path, check.Command, sandbox.CommandOptions{
			Timeout:         min(t.checkLimit(check, limit), remaining),
			Loopback:        true,
			DependencyCache: true,
			Tools:           t.tools,
		})
		if err != nil {
			return nil, err
		}
		if !result.Terminated {
			return nil, failure(contract.RuntimeErrorOutcomeUnknown)
		}
		if result.Aborted {
			return nil, failure(contract.RuntimeErrorCancelled)
		}
		passed := !result.TimedOut && !result.Overflow && codeIs(result.Code, 0)
		verified := contract.FactoryVerificationOutputCheck{
			Command: check.Command, Name: check.Name,
			Status:     contract.FactoryVerificationOutputCheckStatusPassed,
			Step:       contract.FactoryVerificationOutputCheckStepCheck,
			DurationMS: int64(math.Ceil(t.now() - started)),
		}
		if !passed {
			verified.Status = contract.FactoryVerificationOutputCheckStatusExcluded
			verified.Reason = pointer(factoryverification.CheckExclusion(result))
		}
		if !result.TimedOut {
			verified.ExitCode = exitCode(result.Code)
		}
		checks = append(checks, verified)
	}
	return &contract.FactoryVerificationOutput{Digest: verification.Digest, Preparation: state.results, Checks: checks}, nil
}

// checks runs registered checks in the workspace, each within its own time limit and what remains of the
// round; see runChecks.
func (t *task) checks(ctx context.Context, ws *workspace.Workspace, registered []contract.Check) ([]domain.CheckResult, error) {
	results, _, err := t.runChecks(ctx, ws, registered)
	return results, err
}

// runChecks runs registered checks in the workspace, each in a network namespace of its own with only a
// working loopback, within its own time limit (checkLimit) and what remains of the round. A check that reaches
// its own limit is stopped with every process it started and failed with a summary that names the limit; the
// next check still runs. A check that could not start, or ended without a confirmed result (the round's deadline
// or cancellation included), is unknown. Raw check output never leaves the runner in a result: outputs holds,
// for each result, the bounded tail of what the check printed (empty for a passed check), for the next turn of
// the same thread only.
func (t *task) runChecks(ctx context.Context, ws *workspace.Workspace, registered []contract.Check) ([]domain.CheckResult, []string, error) {
	if len(registered) > 0 {
		t.report(contract.Checking)
	}
	results := []domain.CheckResult{}
	outputs := []string{}
	for _, check := range registered {
		started := t.now()
		if t.expired(ctx) {
			results = append(results, domain.CheckResult{
				Command: check.Command, Name: check.Name, ExitCode: nil,
				Status: contract.ProbeReceiptBaseStatusUnknown, DurationMS: 0,
				Summary: "Check did not start before cancellation or deadline.",
			})
			outputs = append(outputs, "")
			continue
		}
		remaining, err := t.remaining(ctx)
		if err != nil {
			return nil, nil, err
		}
		limit := t.checkLimit(check, DefaultCheckTimeout)
		result, err := t.iso.Command(ctx, ws.Path, check.Command, sandbox.CommandOptions{
			Timeout:         min(limit, remaining),
			Loopback:        true,
			DependencyCache: true,
			Tools:           t.tools,
		})
		if err != nil {
			return nil, nil, err
		}
		if !result.Terminated {
			return nil, nil, failure(contract.RuntimeErrorOutcomeUnknown)
		}
		known := !result.Aborted && !result.TimedOut && !result.Overflow && result.Code != nil
		observed := domain.CheckResult{
			Command: check.Command, Name: check.Name,
			Status:     contract.ProbeReceiptBaseStatusUnknown,
			DurationMS: math.Ceil(t.now() - started),
			Summary:    "Check ended without a confirmed result.",
		}
		switch {
		case known:
			observed.ExitCode = exitCode(result.Code)
			observed.Status = contract.ProbeReceiptBaseStatusFailed
			if *result.Code == 0 {
				observed.Status = contract.ProbeReceiptBaseStatusPassed
			}
			observed.Summary = "Registered check exited with code " + itoa(*result.Code) + "."
		case result.TimedOut && !result.Aborted && limit <= remaining:
			// The check's own limit stopped it, not the round's end: a result the runner established.
			observed.Status = contract.ProbeReceiptBaseStatusFailed
			observed.Summary = "Registered check reached its time limit of " + durationText(limit) + " and was stopped."
		}
		output := ""
		if observed.Status != contract.ProbeReceiptBaseStatusPassed {
			output = outputTail(result.Stdout, result.Stderr, prompts.ContinuationOutputChars)
		}
		results = append(results, observed)
		outputs = append(outputs, output)
	}
	return results, outputs, nil
}

// DefaultCheckTimeout is the time limit of a registered check that declares none: the baseline verification's
// time for each check, so a check registered there finishes within the same time in a round.
var DefaultCheckTimeout = factoryverification.CheckTimeout

// checkLimits are the time limits the input's registered checks declare, by checkKey: the profile's checks of
// a work round, or the checks of a head's re-check.
func checkLimits(input contract.RuntimeInput) map[string]int64 {
	var registered []contract.Check
	switch {
	case input.Kind == contract.KindCheck:
		registered = input.Checks
	case input.Work != nil:
		registered = input.Work.Run.Profile.Checks
	}
	limits := map[string]int64{}
	for _, check := range registered {
		if check.TimeoutMS != nil {
			limits[checkKey(check)] = *check.TimeoutMS
		}
	}
	return limits
}

// checkKey names a check by its name and command, as a workflow step's copy of a registered check keeps them.
func checkKey(check contract.Check) string {
	return check.Name + "\x00" + strings.Join(check.Command, "\x00")
}

// checkLimit is a check's own time limit: what it declares, else what the registered check of the same name and
// command declares, else fallback. A declared value outside domain.CheckTimeoutMS, which the contract never
// carries, is taken at the nearest bound.
func (t *task) checkLimit(check contract.Check, fallback time.Duration) time.Duration {
	declared := check.TimeoutMS
	if declared == nil {
		if limit, ok := t.limits[checkKey(check)]; ok {
			declared = &limit
		}
	}
	if declared == nil {
		return fallback
	}
	ms := min(max(*declared, domain.CheckTimeoutMS.Min), domain.CheckTimeoutMS.Max)
	return time.Duration(ms) * time.Millisecond
}

// durationText is a time limit as a summary names it: whole minutes, else whole seconds, else milliseconds.
func durationText(d time.Duration) string {
	plural := func(n int64, unit string) string {
		if n == 1 {
			return "1 " + unit
		}
		return strconv.FormatInt(n, 10) + " " + unit + "s"
	}
	switch {
	case d%time.Minute == 0:
		return plural(int64(d/time.Minute), "minute")
	case d%time.Second == 0:
		return plural(int64(d/time.Second), "second")
	}
	return plural(d.Milliseconds(), "millisecond")
}

// outputTail is the end of what a check printed, its standard output followed by its standard error, at most n
// UTF-16 code units: never a split character, each run of bytes that is not UTF-8 one U+FFFD.
func outputTail(stdout, stderr string, n int) string {
	return tailUTF16(validTail(stdout, n)+validTail(stderr, n), n)
}

// validTail is the end of s that can hold n UTF-16 code units, as valid UTF-8. Every code unit takes at least
// one and at most three bytes, so a cut 3n+4 bytes from the end loses nothing the tail keeps.
func validTail(s string, n int) string {
	if cut := len(s) - (3*n + 4); cut > 0 {
		s = s[cut:]
	}
	return strings.ToValidUTF8(s, "\uFFFD")
}
