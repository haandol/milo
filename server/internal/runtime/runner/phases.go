package runner

import (
	"context"
	"os"
	"path/filepath"
	"slices"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/runtime/codexoutput"
	"github.com/haandol/milo/server/internal/runtime/evaluationfiles"
	"github.com/haandol/milo/server/internal/runtime/prompts"
	"github.com/haandol/milo/server/internal/runtime/sandbox"
	"github.com/haandol/milo/server/internal/runtime/workflowartifacts"
	"github.com/haandol/milo/server/internal/runtime/workspace"
)

// holds reports whether the workspace still holds exactly tree; a tree that can no longer be read does not.
func holds(ws *workspace.Workspace, tree workspace.Tree) bool {
	now, err := ws.Tree()
	return err == nil && workspace.SameTree(tree, now)
}

// phaseResult is a plan or evaluation phase's result around the unchanged candidate.
func (t *task) phaseResult(work *contract.RuntimeWorkInput, summary string, usage *contract.RuntimeWorkResultUsage) contract.RuntimeWorkResult {
	return contract.RuntimeWorkResult{
		Candidate:   unchangedCandidate(work, summary),
		Model:       t.opts.Model,
		ToolVersion: *t.opts.Readiness.Codex,
		Usage:       cloneUsage(usage),
	}
}

// plan is the plan phase of a change run: one read-only invocation in a fresh copy of the start point,
// without workspace hooks or the request's cached workspace. The planner writes, for every required scenario,
// the interface the build provides and an offline test method; a workspace it changed crossed its read-only
// mount.
func (t *task) plan(ctx context.Context, root string, work *contract.RuntimeWorkInput) (Result, error) {
	const summary = "Planned the interface and test method of every required scenario."
	var usage *contract.RuntimeWorkResultUsage
	result, err := func() (contract.RuntimeWorkResult, error) {
		t.report(contract.RuntimeObservationPhasePlanning)
		ws, err := workspace.Prepare(ctx, root, work.Snapshot, runChanges(work.Run.Changes))
		if err != nil {
			return contract.RuntimeWorkResult{}, err
		}
		before, err := ws.Tree()
		if err != nil {
			return contract.RuntimeWorkResult{}, err
		}
		prompt, err := prompts.PlanPrompt(work)
		if err != nil {
			return contract.RuntimeWorkResult{}, err
		}
		processResult, err := t.model(ctx, root, ws, planEffort, prompt, planOutputSchema, true)
		if err != nil {
			return contract.RuntimeWorkResult{}, err
		}
		if !processResult.Terminated {
			return contract.RuntimeWorkResult{}, failure(contract.RuntimeErrorOutcomeUnknown)
		}
		generated := codexoutput.Parse(processResult.Stdout)
		usage = generated.Usage
		if !holds(ws, before) {
			result := t.phaseResult(work, summary, usage)
			result.Interrupted, result.IsolationViolated = pointer(true), pointer(true)
			return result, nil
		}
		// A planner that wrote nothing for the stall period stalls the phase; the control service plans again.
		if processResult.Stalled && ctx.Err() == nil {
			result := t.phaseResult(work, summary, nil)
			result.Stalled = pointer(true)
			result.StalledProcess = pointer(contract.RuntimeWorkResultStalledProcessPlanning)
			return result, nil
		}
		if err := requireCompleted(processResult); err != nil {
			return contract.RuntimeWorkResult{}, err
		}
		if _, err := t.remaining(ctx); err != nil {
			return contract.RuntimeWorkResult{}, err
		}
		result := t.phaseResult(work, summary, usage)
		// An answer outside the plan schema is no plan: the control service rejects it and plans again.
		if plan, err := parsePlan(generated.Text); err == nil {
			result.Plan = plan
		}
		return result, nil
	}()
	if err != nil {
		if fatal(err) {
			return Result{}, err
		}
		result = t.phaseResult(work, summary, usage)
		result.Interrupted = pointer(true)
	}
	return Result{Work: &result}, nil
}

// evaluate is the evaluation phase of a change run. The evaluator never sees the repository, the candidate or
// its paths: its workspace holds only the adopted plan with the approved wording. The first evaluation of a
// plan revision writes the probes there; later ones receive them fixed and write nothing. Only after the
// writer ended does the runner run each probe in fresh copies of the fixed base and of the candidate. When the
// receipts prove every scenario no model judges them; otherwise a read-only judge sees the plan and the
// receipts alone and chooses what follows, a claim the control service weighs against the receipts. No
// workspace hook runs and the request's cached workspace is neither used nor changed. The declared language
// tools are installed first: without them no evaluator starts and the phase gives no evaluation.
func (t *task) evaluate(ctx context.Context, root string, work *contract.RuntimeWorkInput, state *round) (Result, error) {
	var scope *contract.WorkScope
	if analysis, ok := work.Analysis.Get(); ok {
		scope = analysis.WorkScope
	}
	plan, ok := work.Plan.Get()
	if !ok || scope == nil {
		return Result{}, failure(contract.InvalidInput)
	}
	document, err := evaluationfiles.EvaluationDocument(plan, scope.Scenarios)
	if err != nil {
		return Result{}, err
	}
	fixed := work.EvaluationProbes
	for _, probe := range fixed {
		if err := evaluationfiles.ValidateProbe(probe); err != nil {
			return Result{}, err
		}
	}
	// The digests the control service checks the receipts against: the build being evaluated, as it sent it.
	bound := contract.BusinessAssessment{SourceSHA: work.Snapshot.SHA, PlanRevision: plan.Revision}
	for _, digest := range []struct {
		into  *string
		value any
	}{{&bound.ScopeDigest, scope}, {&bound.ChangeDigest, runChanges(work.Run.Changes)}, {&bound.CheckDigest, runChecks(work.Run.Checks)}} {
		if *digest.into, err = workflowartifacts.Fingerprint(digest.value); err != nil {
			return Result{}, err
		}
	}
	const summary = "Evaluated the candidate with probes written from the adopted plan."
	usage := &contract.RuntimeWorkResultUsage{}
	count := func(more *contract.RuntimeWorkResultUsage) {
		if usage != nil && more != nil {
			sum := addUsage(*usage, *more)
			usage = &sum
		} else {
			usage = nil
		}
	}
	var factory contract.FactorySettings
	if work.Run.Profile.Factory != nil {
		factory = *work.Run.Profile.Factory
	}
	// With the UI test lane, the writer also writes UI tests, which the runner takes from the workspace before
	// the judge sees it; a plan revision's later evaluations receive them fixed, as its probes.
	lane := uiLaneOf(work)
	var uiTests []contract.UITest
	var refused []contract.RuntimeWorkResultUIReportRefused
	if lane != nil {
		uiTests = work.EvaluationUITests
	}
	result, err := func() (contract.RuntimeWorkResult, error) {
		t.report(contract.RuntimeObservationPhaseEvaluating)
		limits := contract.FactoryHooks{}
		if factory.Hooks != nil {
			limits = *factory.Hooks
		}
		// As after a failed `afterCreate`, nothing of the evaluation runs; the step's record says why.
		if failed, err := t.installTools(ctx, root, state, limits); err != nil || failed != nil {
			return t.phaseResult(work, summary, usage), err
		}
		evaluationRoot := filepath.Join(root, "evaluation")
		if err := os.Mkdir(evaluationRoot, 0o700); err != nil {
			return contract.RuntimeWorkResult{}, err
		}
		snapshot, err := evaluationfiles.PlanSnapshot(document)
		if err != nil {
			return contract.RuntimeWorkResult{}, err
		}
		evaluator, err := workspace.Prepare(ctx, evaluationRoot, snapshot, nil)
		if err != nil {
			return contract.RuntimeWorkResult{}, err
		}
		probes := fixed
		if len(fixed) > 0 {
			for _, probe := range fixed {
				if err := evaluationfiles.PlaceProbe(evaluator.Path, probe); err != nil {
					return contract.RuntimeWorkResult{}, err
				}
			}
		} else {
			before, err := evaluator.Tree()
			if err != nil {
				return contract.RuntimeWorkResult{}, err
			}
			prompt, err := prompts.ProbeWriterPrompt(document, factory.Tools, lane.prompt())
			if err != nil {
				return contract.RuntimeWorkResult{}, err
			}
			processResult, err := t.model(ctx, root, evaluator, probeWriterEffort, prompt, probesOutputSchema, false)
			if err != nil {
				return contract.RuntimeWorkResult{}, err
			}
			if !processResult.Terminated {
				return contract.RuntimeWorkResult{}, failure(contract.RuntimeErrorOutcomeUnknown)
			}
			generated := codexoutput.Parse(processResult.Stdout)
			// Only the evaluation directory is the writer's: any other write crossed its isolation.
			if !evaluationfiles.Confined(evaluator, before) {
				result := t.phaseResult(work, summary, nil)
				result.Interrupted, result.IsolationViolated = pointer(true), pointer(true)
				return result, nil
			}
			if processResult.Stalled && ctx.Err() == nil {
				result := t.phaseResult(work, summary, nil)
				result.Stalled = pointer(true)
				result.StalledProcess = pointer(contract.RuntimeWorkResultStalledProcessEvaluating)
				return result, nil
			}
			count(generated.Usage)
			written, err := func() ([]contract.EvaluationProbe, error) {
				if err := requireCompleted(processResult); err != nil {
					return nil, err
				}
				declared, err := parseProbesOutput(generated.Text)
				if err != nil {
					return nil, err
				}
				var behaving []string
				for _, scenario := range document.Scenarios {
					if scenario.Behavior != nil && *scenario.Behavior != "" {
						behaving = append(behaving, scenario.ScenarioID)
					}
				}
				return evaluationfiles.ReadProbes(evaluator.Path, declared.Probes, behaving)
			}()
			if err != nil {
				if stopping(err) {
					return contract.RuntimeWorkResult{}, err
				}
				// A writer without a valid output gives no evaluation at all: the control service, finding none,
				// builds again, rather than reading the missing probes as scenarios no plan could execute.
				return t.phaseResult(work, summary, usage), nil
			}
			probes = written
			if lane != nil {
				scenarios := make([]string, len(document.Scenarios))
				for i, scenario := range document.Scenarios {
					scenarios[i] = scenario.ScenarioID
				}
				owned := probePaths(written)
				uiTests, refused = evaluationfiles.ReadUITests(evaluator.Path, scenarios, lane.accountNames(), lane.login(), owned)
				// The judge's workspace holds the plan and the probes alone: no UI test reaches its feedback.
				if err := evaluationfiles.RemoveUITests(evaluator.Path, owned); err != nil {
					return contract.RuntimeWorkResult{}, err
				}
			}
		}
		if probes == nil {
			probes = []contract.EvaluationProbe{}
		}
		if _, err := t.remaining(ctx); err != nil {
			return contract.RuntimeWorkResult{}, err
		}
		receipts := []contract.ProbeReceipt{}
		digests := make([]string, len(probes))
		for i, probe := range probes {
			if _, err := t.remaining(ctx); err != nil {
				return contract.RuntimeWorkResult{}, err
			}
			if digests[i], err = workflowartifacts.Fingerprint(probe); err != nil {
				return contract.RuntimeWorkResult{}, err
			}
			base, err := t.probe(ctx, root, work.Snapshot, nil, probe)
			if err != nil {
				return contract.RuntimeWorkResult{}, err
			}
			candidate, err := t.probe(ctx, root, work.Snapshot, runChanges(work.Run.Changes), probe)
			if err != nil {
				return contract.RuntimeWorkResult{}, err
			}
			receipts = append(receipts, contract.ProbeReceipt{
				ScenarioID: probe.ScenarioID,
				Digest:     digests[i],
				Base:       base,
				Candidate:  contract.ProbeReceiptCandidate(candidate),
			})
		}
		assessment := func() *contract.BusinessAssessment {
			assessed := bound
			assessed.Probes, assessed.Receipts = probes, receipts
			return &assessed
		}
		observations := make([]prompts.EvaluationObservation, 0, len(document.Scenarios))
		proven := true
		for _, scenario := range document.Scenarios {
			observation := prompts.EvaluationObservation{ScenarioID: scenario.ScenarioID}
			var receipt *contract.ProbeReceipt
			for i, probe := range probes {
				if probe.ScenarioID != scenario.ScenarioID {
					continue
				}
				files := make([]string, len(probe.Files))
				for j, file := range probe.Files {
					files[j] = file.Path
				}
				observation.Probe = &prompts.ObservedProbe{Files: files, Command: probe.Command}
				for k := range receipts {
					if receipts[k].ScenarioID == scenario.ScenarioID && receipts[k].Digest == digests[i] {
						receipt = &receipts[k]
						break
					}
				}
				break
			}
			// What a probe printed comes from the base and the candidate code, so it can carry their code and
			// changed paths: the evaluator never sees it, only each side's status and exit code.
			if receipt != nil {
				observation.Receipts = &prompts.Receipts{
					Base:      prompts.JudgedOutcome{Status: receipt.Base.Status, ExitCode: receipt.Base.ExitCode},
					Candidate: prompts.JudgedOutcome{Status: receipt.Candidate.Status, ExitCode: receipt.Candidate.ExitCode},
				}
			}
			var behavior contract.TicketReviewScenarioBehavior
			if scenario.Behavior != nil {
				behavior = *scenario.Behavior
			}
			observation.Evidence = domain.ProbeEvidence(behavior, receipt)
			proven = proven && observation.Evidence == domain.ProbeExecuted
			observations = append(observations, observation)
		}
		var verdict *contract.EvaluationVerdict
		if !proven {
			before, err := evaluator.Tree()
			if err != nil {
				return contract.RuntimeWorkResult{}, err
			}
			prompt, err := prompts.JudgePrompt(document, observations)
			if err != nil {
				return contract.RuntimeWorkResult{}, err
			}
			processResult, err := t.model(ctx, root, evaluator, judgeEffort, prompt, verdictSchema, true)
			if err != nil {
				return contract.RuntimeWorkResult{}, err
			}
			if !processResult.Terminated {
				return contract.RuntimeWorkResult{}, failure(contract.RuntimeErrorOutcomeUnknown)
			}
			generated := codexoutput.Parse(processResult.Stdout)
			if !holds(evaluator, before) {
				result := t.phaseResult(work, summary, nil)
				result.Interrupted, result.IsolationViolated = pointer(true), pointer(true)
				return result, nil
			}
			// A judge that stalled leaves the probes it was given and their receipts, so the plan revision keeps
			// the probes its first evaluation wrote; the stall itself is reported.
			if processResult.Stalled && ctx.Err() == nil {
				result := t.phaseResult(work, summary, nil)
				result.Stalled = pointer(true)
				result.StalledProcess = pointer(contract.RuntimeWorkResultStalledProcessEvaluating)
				result.BusinessAssessment = assessment()
				// The UI tests the writer wrote are kept for the plan revision as its probes are; none ran.
				if lane != nil {
					result.UIReport = skippedUIReport(plan.Revision, contract.RuntimeWorkResultUIReportSkipReasonNotRun, uiTests, refused)
				}
				return result, nil
			}
			count(generated.Usage)
			if err := requireCompleted(processResult); err != nil {
				if stopping(err) {
					return contract.RuntimeWorkResult{}, err
				}
			} else if parsed, err := parseVerdict(generated.Text); err == nil {
				verdict = parsed
			}
			// A judge without a valid choice leaves none, and the control service rebuilds.
		}
		if _, err := t.remaining(ctx); err != nil {
			return contract.RuntimeWorkResult{}, err
		}
		result := t.phaseResult(work, summary, usage)
		result.BusinessAssessment = assessment()
		result.BusinessAssessment.Verdict = verdict
		// The UI test lane runs only once the verdict is complete and only after an evaluation whose candidate
		// may go on: its report is review evidence and never changes the assessment.
		if lane != nil {
			failed := slices.ContainsFunc(observations, func(o prompts.EvaluationObservation) bool { return o.Evidence == domain.ProbeFailed })
			accepted := verdict != nil && verdict.Next == contract.EvaluationVerdictNextAccept
			switch {
			case len(uiTests) == 0:
				result.UIReport = skippedUIReport(plan.Revision, contract.NoTests, uiTests, refused)
			case failed:
				result.UIReport = skippedUIReport(plan.Revision, contract.ScenarioFailed, uiTests, refused)
			case !proven && !accepted:
				result.UIReport = skippedUIReport(plan.Revision, contract.Unproven, uiTests, refused)
			default:
				report, err := t.uiReport(ctx, root, work, lane, plan.Revision, uiTests, refused)
				if err != nil {
					return contract.RuntimeWorkResult{}, err
				}
				result.UIReport = report
			}
		}
		return result, nil
	}()
	if err != nil {
		if fatal(err) {
			return Result{}, err
		}
		result = t.phaseResult(work, summary, usage)
		result.Interrupted = pointer(true)
	}
	return Result{Work: &result}, nil
}

// probePaths are the paths of every file of probes: what a UI test file can never be.
func probePaths(probes []contract.EvaluationProbe) []string {
	paths := []string{}
	for _, probe := range probes {
		for _, file := range probe.Files {
			paths = append(paths, file.Path)
		}
	}
	return paths
}

// probe runs one probe in a fresh copy of the base with changes applied, with the same isolation, no network
// and no credentials as the registered checks. The outcome is the runner's own observation.
func (t *task) probe(ctx context.Context, root string, snapshot contract.RuntimeSnapshot, changes []contract.Change, probe contract.EvaluationProbe) (contract.ProbeReceiptBase, error) {
	dir, err := os.MkdirTemp(root, "probe-")
	if err != nil {
		return contract.ProbeReceiptBase{}, err
	}
	// The copy is gone before anything else runs, so no later process can see it.
	defer os.RemoveAll(dir)
	// A probe drives behavior; without the repository metadata it cannot tell the candidate from the base by
	// its uncommitted diff instead.
	path, err := workspace.Materialize(ctx, dir, snapshot, changes)
	if err != nil {
		return contract.ProbeReceiptBase{}, err
	}
	if err := evaluationfiles.PlaceProbe(path, probe); err != nil {
		return contract.ProbeReceiptBase{}, err
	}
	remaining, err := t.remaining(ctx)
	if err != nil {
		return contract.ProbeReceiptBase{}, err
	}
	// A probe runs with the registered checks' network: only a loopback of its own.
	outcome, err := t.iso.Command(ctx, path, probe.Command, sandbox.CommandOptions{
		Timeout:  min(evaluationfiles.ProbeTimeout, remaining),
		Loopback: true,
		Tools:    t.tools,
	})
	if err != nil {
		return contract.ProbeReceiptBase{}, err
	}
	if !outcome.Terminated {
		return contract.ProbeReceiptBase{}, failure(contract.RuntimeErrorOutcomeUnknown)
	}
	known := !outcome.Aborted && !outcome.TimedOut && !outcome.Overflow && outcome.Code != nil
	receipt := contract.ProbeReceiptBase{
		Status: contract.ProbeReceiptBaseStatusUnknown,
		Output: tailUTF16(outcome.Stdout+outcome.Stderr, evaluationfiles.ProbeOutputChars),
	}
	if known {
		receipt.ExitCode = exitCode(outcome.Code)
		receipt.Status = contract.ProbeReceiptBaseStatusFailed
		if *outcome.Code == 0 {
			receipt.Status = contract.ProbeReceiptBaseStatusPassed
		}
	}
	return receipt, nil
}
