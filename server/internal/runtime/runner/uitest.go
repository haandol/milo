package runner

import (
	"context"
	"encoding/base64"
	"encoding/json"
	"os"
	"slices"
	"time"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/runtime/hooks"
	"github.com/haandol/milo/server/internal/runtime/process"
	"github.com/haandol/milo/server/internal/runtime/prompts"
	"github.com/haandol/milo/server/internal/runtime/uitest"
	"github.com/haandol/milo/server/internal/runtime/workflowartifacts"
	"github.com/haandol/milo/server/internal/runtime/workspace"
)

// uiReserve is what the UI test lane leaves of the round: the time its processes have to end once stopped, so
// the evaluation it follows always returns its verdict.
const uiReserve = 2 * process.TerminationGrace

// uiSideMinimum is the least time a side needs past its application's ready and seed seconds to be started at
// all; uiSideSlack is what a started side has past its steps' limit, for the browser to start and to close.
const (
	uiSideMinimum = 60 * time.Second
	uiSideSlack   = uitest.BrowserStart + 30*time.Second
)

// uiTestFields are the account fields a UI test's fill step may name.
var uiTestFields = []string{string(contract.Username), string(contract.Password)}

// uiLane is an evaluation's UI test lane: the profile declares both a preview, the application the lane
// starts, and a UI test, its seed, accounts and declared login.
type uiLane struct {
	preview contract.FactorySettingsPreview
	test    contract.FactorySettingsUITest
	hooks   *contract.FactoryHooks
}

// uiLaneOf is the lane of work, or nil when the profile declares no preview or no UI test, or the run replays a
// benchmark case: a replay compares arms by their assessments alone, so it runs no UI test.
func uiLaneOf(work *contract.RuntimeWorkInput) *uiLane {
	factory := work.Run.Profile.Factory
	if factory == nil || factory.Preview == nil || factory.UITest == nil || work.Run.Benchmark != nil {
		return nil
	}
	return &uiLane{preview: *factory.Preview, test: *factory.UITest, hooks: factory.Hooks}
}

// accountNames are the declared test accounts by name, in name order.
func (l *uiLane) accountNames() []string {
	names := make([]string, 0, len(l.test.Accounts))
	for _, account := range l.test.Accounts {
		names = append(names, account.Key)
	}
	slices.Sort(names)
	return slices.Compact(names)
}

// login reports whether the administrator declared a sign-in.
func (l *uiLane) login() bool { return l.test.Login != nil }

// prompt is what the probe writer learns of the lane, nil without one: the routes, the accounts by name and
// fields, whether a sign-in is declared, the viewport and the limits. No account value and nothing of the
// declared sign-in's route or targets is in it.
func (l *uiLane) prompt() *prompts.UILane {
	if l == nil {
		return nil
	}
	accounts := []prompts.UIAccount{}
	for _, name := range l.accountNames() {
		accounts = append(accounts, prompts.UIAccount{Name: name, Fields: slices.Clone(uiTestFields)})
	}
	return &prompts.UILane{
		Routes:   slices.Clone(l.preview.Routes),
		Accounts: accounts,
		Login:    l.login(),
		Viewport: prompts.UIViewport{Width: uitest.ViewportWidth, Height: uitest.ViewportHeight},
		Limits:   prompts.UITestLimits,
	}
}

// launch is how each side starts the preview's application and seeds it, with the default ready and seed
// seconds filled in.
func (l *uiLane) launch() uitest.Launch {
	ready := int64(uitest.ReadySeconds)
	if l.preview.ReadySeconds != nil {
		ready = *l.preview.ReadySeconds
	}
	seed := domain.UITestSeedSeconds.Default
	if l.test.SeedSeconds != nil {
		seed = *l.test.SeedSeconds
	}
	accounts := []domain.UIAccountValue{}
	for _, account := range l.test.Accounts {
		accounts = append(accounts, domain.UIAccountValue{Name: account.Key, Username: account.Value.Username, Password: account.Value.Password})
	}
	return uitest.Launch{
		Command:      slices.Clone(l.preview.Command),
		Port:         l.preview.Port,
		ReadySeconds: ready,
		Seed:         slices.Clone(l.test.Seed),
		SeedSeconds:  seed,
		Accounts:     accounts,
		Login:        l.test.Login,
	}
}

// afterCreate is the declared `afterCreate` script, if any.
func (l *uiLane) afterCreate() (string, bool) {
	if l.hooks == nil {
		return "", false
	}
	return script(l.hooks.AfterCreate)
}

// sideBudget is the most one side takes: its `afterCreate`, the application's ready and seed seconds, the
// browser's start, its steps and its close.
func (l *uiLane) sideBudget(launch uitest.Launch) time.Duration {
	budget := time.Duration(launch.ReadySeconds+launch.SeedSeconds)*time.Second + uitest.SideSteps + uiSideSlack
	if _, ok := l.afterCreate(); ok {
		budget += hooks.Timeout(*l.hooks, time.Duration(domain.FactoryHookTimeoutMS.Max)*time.Millisecond)
	}
	return budget
}

// skippedUIReport is the report of a lane that ran no side, for reason, with the tests it was given (the ones
// the control service keeps for the plan revision) and the files it refused.
func skippedUIReport(revision int64, reason contract.RuntimeWorkResultUIReportSkipReason, tests []contract.UITest, refused []contract.RuntimeWorkResultUIReportRefused) *contract.RuntimeWorkResultUIReport {
	return &contract.RuntimeWorkResultUIReport{
		PlanRevision: revision,
		Status:       contract.RuntimeWorkResultUIReportStatusSkipped,
		SkipReason:   pointer(reason),
		Tests:        orEmpty(tests),
		Refused:      orEmpty(refused),
		Results:      []contract.RuntimeWorkResultUIReportResult{},
		Screens:      []contract.RuntimeWorkResultUIReportScreen{},
	}
}

func orEmpty[T any](values []T) []T {
	if values == nil {
		return []T{}
	}
	return values
}

// uiSide is one side of a UI test report as the contract carries it; Preparation is the side's `afterCreate`
// without its output.
type uiSide struct {
	Ran         bool           `json:"ran"`
	Reason      *string        `json:"reason"`
	Preparation *uiPreparation `json:"preparation"`
	Log         string         `json:"log"`
	Browser     *string        `json:"browser"`
}

type uiPreparation struct {
	Status     contract.HookResultStatus `json:"status"`
	DurationMS int64                     `json:"durationMs"`
}

// sideRun is what one side ran, with its preparation; started is false for a side the lane never prepared.
type sideRun struct {
	started bool
	side    uiSide
	tests   []uitest.TestRun
	shots   map[string][]byte
}

// uiReport runs the lane's tests on the fixed base and on the candidate, each side in a fresh workspace of its
// own with only the declared `afterCreate` (its result goes to the report alone, never to the round's hooks),
// within what remains of the round less uiReserve. A side that cannot start, a step that fails and a browser
// that misbehaves are the report's results; the only error is an unconfirmed process end, or a cancelled
// round. The captures are deduplicated by digest and at most contract.UIScreensMax of them are carried; any
// further one is omitted.
func (t *task) uiReport(ctx context.Context, root string, work *contract.RuntimeWorkInput, lane *uiLane, revision int64, tests []contract.UITest, refused []contract.RuntimeWorkResultUIReportRefused) (*contract.RuntimeWorkResultUIReport, error) {
	uiCtx, cancel := context.WithDeadline(ctx, t.deadlineTime().Add(-uiReserve))
	defer cancel()
	launch := lane.launch()
	sides := make([]sideRun, 2)
	for i, changes := range [][]contract.Change{nil, runChanges(work.Run.Changes)} {
		run, err := t.uiSide(uiCtx, root, work, lane, launch, i == 1, changes, tests)
		if err != nil {
			return nil, err
		}
		sides[i] = run
	}
	// A cancelled round ends the evaluation as a cancellation always does; the lane's own time never does.
	if ctx.Err() != nil {
		return nil, failure(contract.RuntimeErrorCancelled)
	}
	if !sides[0].started && !sides[1].started {
		return skippedUIReport(revision, contract.RuntimeWorkResultUIReportSkipReasonTimeExhausted, tests, refused), nil
	}
	screens := []contract.RuntimeWorkResultUIReportScreen{}
	carried := map[string]bool{}
	for i := range tests {
		for _, side := range sides {
			for j := range side.tests[i].Steps {
				shot := side.tests[i].Steps[j].Screen
				if shot == nil || shot.Status != uitest.ShotCaptured || shot.Digest == nil {
					continue
				}
				digest := *shot.Digest
				data, kept := side.shots[digest]
				switch {
				case carried[digest]:
				case kept && len(screens) < contract.UIScreensMax:
					carried[digest] = true
					screens = append(screens, contract.RuntimeWorkResultUIReportScreen{Digest: digest, PNG: base64.StdEncoding.EncodeToString(data)})
				default:
					shot.Status, shot.Digest = uitest.ShotOmitted, nil
				}
			}
		}
	}
	type result struct {
		ScenarioID string         `json:"scenarioId"`
		Digest     string         `json:"digest"`
		Base       uitest.TestRun `json:"base"`
		Candidate  uitest.TestRun `json:"candidate"`
	}
	results := make([]result, len(tests))
	for i, test := range tests {
		digest, err := workflowartifacts.Fingerprint(test)
		if err != nil {
			return nil, err
		}
		results[i] = result{ScenarioID: test.ScenarioID, Digest: digest, Base: sides[0].tests[i], Candidate: sides[1].tests[i]}
	}
	report := &contract.RuntimeWorkResultUIReport{
		PlanRevision: revision,
		Status:       contract.Ran,
		Tests:        orEmpty(tests),
		Refused:      orEmpty(refused),
		Screens:      screens,
	}
	var err error
	if report.Sides, err = recast[*contract.RuntimeWorkResultUIReportSides](map[string]uiSide{"base": sides[0].side, "candidate": sides[1].side}); err != nil {
		return nil, err
	}
	if report.Results, err = recast[[]contract.RuntimeWorkResultUIReportResult](results); err != nil {
		return nil, err
	}
	return report, nil
}

// uiSide runs the lane on one side: the base without changes, or the candidate with them. A side whose time
// is too short for its application to start is not prepared at all.
func (t *task) uiSide(ctx context.Context, root string, work *contract.RuntimeWorkInput, lane *uiLane, launch uitest.Launch, candidate bool, changes []contract.Change, tests []contract.UITest) (sideRun, error) {
	notRun := func(reason string) []uitest.TestRun {
		runs := make([]uitest.TestRun, len(tests))
		for i := range runs {
			runs[i] = uitest.TestRun{Status: uitest.StatusNotRun, Reason: reason, Steps: []uitest.StepRun{}}
		}
		return runs
	}
	stopped := func(run sideRun, reason string) (sideRun, error) {
		run.side.Ran, run.side.Reason = false, pointer(reason)
		run.tests = notRun(uitest.TestSideNotRun)
		return run, nil
	}
	remaining, err := t.remaining(ctx)
	remaining -= uiReserve
	if err != nil || ctx.Err() != nil || remaining < time.Duration(launch.ReadySeconds+launch.SeedSeconds)*time.Second+uiSideMinimum {
		return stopped(sideRun{}, uitest.ReasonTimeExhausted)
	}
	run := sideRun{started: true}
	sideCtx, cancel := context.WithTimeout(ctx, min(remaining, lane.sideBudget(launch)))
	defer cancel()
	name := "ui-base-"
	if candidate {
		name = "ui-candidate-"
	}
	dir, err := os.MkdirTemp(root, name)
	if err != nil {
		return stopped(run, string(contract.PreparationFailed))
	}
	// The side's copy and its dependency cache go with it; no later process sees them, and `beforeRemove`
	// belongs to the round's own workspace.
	defer os.RemoveAll(dir)
	prepared, err := workspace.Prepare(sideCtx, dir, work.Snapshot, changes)
	if err != nil {
		if fatal(err) {
			return sideRun{}, err
		}
		if sideCtx.Err() != nil {
			return stopped(run, uitest.ReasonTimeExhausted)
		}
		return stopped(run, string(contract.PreparationFailed))
	}
	if text, ok := lane.afterCreate(); ok {
		left := time.Until(deadlineOf(sideCtx))
		if left <= 0 {
			return stopped(run, uitest.ReasonTimeExhausted)
		}
		// The hook's proxy socket goes in the task's root, as a round hook's does: a Unix socket path holds at
		// most 107 bytes, and the side's own directory would make it longer than the round's.
		result, err := hooks.RunHook(sideCtx, t.iso, hooks.Hook{
			Root:            root,
			Workspace:       prepared.Path,
			Hook:            contract.HookResultHookAfterCreate,
			Script:          text,
			Timeout:         hooks.Timeout(*lane.hooks, left),
			Egress:          t.opts.Egress,
			Tools:           t.tools,
			DependencyCache: true,
		})
		switch {
		case fatal(err):
			return sideRun{}, err
		case err != nil && sideCtx.Err() != nil:
			return stopped(run, uitest.ReasonTimeExhausted)
		case err != nil:
			result = contract.HookResult{Status: contract.HookResultStatusFailed}
		}
		run.side.Preparation = &uiPreparation{Status: result.Status, DurationMS: result.DurationMS}
		if result.Status != contract.HookResultStatusPassed {
			return stopped(run, string(contract.PreparationFailed))
		}
	}
	if time.Until(deadlineOf(sideCtx)) < time.Duration(launch.ReadySeconds+launch.SeedSeconds)*time.Second+uiSideMinimum {
		return stopped(run, uitest.ReasonTimeExhausted)
	}
	side, err := uitest.RunSide(sideCtx, t.iso, prepared.Path, launch, t.tools, tests, uitest.SideSteps)
	if err != nil {
		return sideRun{}, err
	}
	run.side.Ran, run.side.Log = side.Ran, side.Log
	if side.Reason != "" {
		run.side.Reason = pointer(side.Reason)
	}
	if side.Browser != "" {
		run.side.Browser = pointer(side.Browser)
	}
	run.tests, run.shots = side.Tests, side.Shots
	return run, nil
}

// deadlineOf is ctx's deadline; every context of a side has one.
func deadlineOf(ctx context.Context) time.Time {
	deadline, _ := ctx.Deadline()
	return deadline
}

// recast is value read back as T through its JSON form: the runner's own records as the contract's types.
func recast[T any](value any) (T, error) {
	var out T
	raw, err := json.Marshal(value)
	if err != nil {
		return out, err
	}
	return out, json.Unmarshal(raw, &out)
}
