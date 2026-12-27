package runner

import (
	"context"
	"slices"
	"sync"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/runtime/codexappserver"
	"github.com/haandol/milo/server/internal/runtime/codexoutput"
	"github.com/haandol/milo/server/internal/runtime/process"
	"github.com/haandol/milo/server/internal/runtime/prompts"
	"github.com/haandol/milo/server/internal/runtime/workflowartifacts"
	"github.com/haandol/milo/server/internal/runtime/workspace"
)

// legacyReview is the last turn whose registered checks ran while the session was stopped.
type legacyReview struct {
	turn    int
	checks  []domain.CheckResult
	changes []contract.Change
}

// execute carries the round's work by its kind and phase; parent is the caller's context, ctx the round's.
func (t *task) execute(ctx, parent context.Context, input contract.RuntimeInput, root string, state *round) (Result, error) {
	// A change run's plan and evaluation phases each work in their own fresh workspace.
	if input.Kind == contract.Perform {
		switch changePhase(input.Work) {
		case contract.Plan:
			return t.plan(ctx, root, input.Work)
		case contract.Evaluate:
			return t.evaluate(ctx, root, input.Work, state)
		}
	}
	readiness, model := t.opts.Readiness, t.opts.Model
	var (
		ws              *workspace.Workspace
		candidate       *contract.Candidate
		usage           *contract.RuntimeWorkResultUsage
		observedChanges []contract.Change
		haveObserved    bool
		producedResult  *contract.RuntimeWorkResult
		mu              sync.Mutex
	)
	changeRound := input.Kind == contract.Perform && input.Work.Run.Kind == changeKind
	currentUsage := func() *contract.RuntimeWorkResultUsage {
		mu.Lock()
		defer mu.Unlock()
		return cloneUsage(usage)
	}
	work := func() (Result, error) {
		var err error
		if changeRound {
			run := input.Work.Run
			key := run.ID
			if run.RequestID != nil {
				key = *run.RequestID
			}
			opened, err := workspace.OpenRound(ctx, workspace.RoundOptions{
				Root:       root,
				CacheRoot:  t.opts.WorkspaceCache,
				Key:        key,
				Snapshot:   input.Work.Snapshot,
				Changes:    runChanges(run.Changes),
				Continuing: len(run.Attempts) > 0,
				Discard: func(ctx context.Context, path string) error {
					return t.discard(ctx, root, state, path)
				},
			})
			if err != nil {
				return Result{}, err
			}
			ws = opened.Workspace
			state.created = pointer(opened.Created)
			cache := opened.Cache
			state.cache = &cache
		} else {
			snapshot, changes := contract.RuntimeSnapshot{}, []contract.Change(nil)
			if input.Kind == contract.Perform {
				snapshot, changes = input.Work.Snapshot, runChanges(input.Work.Run.Changes)
			} else if input.Snapshot != nil {
				snapshot = *input.Snapshot
			}
			if ws, err = workspace.Prepare(ctx, root, snapshot, changes); err != nil {
				return Result{}, err
			}
		}
		switch input.Kind {
		case contract.Assess:
			return t.assess(ctx, root, ws, &input)
		case contract.KindCheck:
			return t.recheck(ctx, root, ws, &input, state)
		}
		work := input.Work
		kind := work.Run.Kind
		if kind == contract.RuntimeReviewEvidenceSessionProfileStageReview &&
			(work.Review == nil || work.Run.ReviewID == nil || work.Review.ReviewID != *work.Run.ReviewID) {
			return Result{}, failure(contract.RuntimeErrorNotReady)
		}
		// A baseline's factory definition is verified first, so the import knows which checks were confirmed.
		if kind == contract.RuntimeReviewEvidenceSessionProfileStageBaseline && work.FactoryVerification != nil {
			if state.factory, err = t.verifyFactory(ctx, root, work, work.FactoryVerification); err != nil {
				return Result{}, err
			}
		}
		if state.hooks != nil || state.tools != nil {
			state.workspace = ws
			// The declared language tools come first, then the preparation hooks; a failed or timed-out step ends
			// the round before Codex, with its evidence.
			limits := contract.FactoryHooks{}
			if factory := work.Run.Profile.Factory; factory != nil && factory.Hooks != nil {
				limits = *factory.Hooks
			}
			failed, err := t.installTools(ctx, root, state, limits)
			if err != nil {
				return Result{}, err
			}
			if failed == nil && state.hooks != nil {
				if failed, err = t.prepareHooks(ctx, root, state); err != nil {
					return Result{}, err
				}
			}
			if failed != nil {
				ended := "failed"
				if failed.Status == contract.HookResultStatusTimedOut {
					ended = "timed out"
				}
				summary := "The " + string(failed.Hook) + " workspace hook " + ended + "; Codex did not start."
				if failed.Hook == contract.HookResultHookInstallTools {
					summary = "Installing the declared language tools " + ended + "; Codex did not start."
				}
				changes, err := ws.Changes()
				if err != nil {
					return Result{}, err
				}
				return Result{Work: &contract.RuntimeWorkResult{
					Candidate:   changeCandidate(changes, nil, summary, false),
					Model:       model,
					ToolVersion: *readiness.Codex,
					Usage:       &contract.RuntimeWorkResultUsage{InputTokens: 0, OutputTokens: 0, TotalTokens: pointer(int64(0)), Turns: pointer(int64(0))},
				}}, nil
			}
		}
		if kind != contract.RuntimeReviewEvidenceSessionProfileStageReview && work.Run.Profile.Workflow != nil {
			if kind == changeKind {
				state.afterRunDue = true
			}
			produced, err := t.workflow(ctx, root, ws, work, state)
			if err != nil {
				return Result{}, err
			}
			producedResult = &produced
			if produced.Stalled != nil && *produced.Stalled {
				return Result{Work: &produced}, nil
			}
			if err := t.afterRun(ctx, root, state); err != nil {
				return Result{}, err
			}
			interrupted := produced.Interrupted != nil && *produced.Interrupted
			if produced.Candidate.Kind == changeKind && len(produced.Candidate.Changes) > 0 && !interrupted {
				screens, err := t.captureScreens(ctx, root, work, produced.Candidate.Changes)
				if err != nil {
					return Result{}, err
				}
				if screens != nil {
					produced.Screens = screens
					producedResult = &produced
				}
			}
			return Result{Work: &produced}, nil
		}
		schema := candidateSchema(kind)
		var processResult process.Result
		var generated codexoutput.Output
		// review is the turn whose registered checks ran while the session was stopped.
		var review *legacyReview
		if kind == changeKind {
			t.report(contract.RuntimeObservationPhaseModifying)
			prompt, err := prompts.WorkPrompt(work, prompts.WorkOptions{})
			if err != nil {
				return Result{}, err
			}
			afterTurn := func(ctx context.Context, turn codexappserver.Turn) (string, bool, error) {
				review = nil
				answer, err := parseCandidate(turn.Text, kind)
				if err != nil || answer.Kind != changeKind {
					return "", false, nil
				}
				changes, before, err := ws.ChangesAndTree()
				if err != nil {
					return "", false, err
				}
				observedChanges, haveObserved = changes, true
				checks, outputs, err := t.runChecks(ctx, ws, work.Run.Profile.Checks)
				if err != nil {
					return "", false, err
				}
				now, err := ws.Tree()
				if err != nil {
					return "", false, err
				}
				if !workspace.UnchangedSource(before, now) {
					return "", false, failure(contract.InvalidInput)
				}
				// What the checks left behind stays out of the candidate and of the next turn's change.
				if err := ws.Rebase(before); err != nil {
					return "", false, err
				}
				review = &legacyReview{turn: turn.Number, checks: checks, changes: changes}
				if turn.Last || (answer.ScopeChanged != nil && *answer.ScopeChanged) || allPassed(checks) || t.expired(ctx) {
					return "", false, nil
				}
				t.report(contract.RuntimeObservationPhaseModifying)
				next, err := prompts.ContinuationPrompt(turn.Number+1, checks, outputs)
				return next, err == nil, err
			}
			onUsage := func(session *contract.RuntimeWorkResultUsage) {
				mu.Lock()
				defer mu.Unlock()
				usage = cloneUsage(session)
			}
			conversation, err := t.converse(ctx, ws, work, prompt, schema, state, afterTurn, onUsage)
			if err != nil {
				return Result{}, err
			}
			processResult = conversation.Result
			if !conversation.Terminated {
				return Result{}, failure(contract.RuntimeErrorOutcomeUnknown)
			}
			// A modifier that wrote nothing for the stall period stops this round only: its actual changes are
			// returned without checks, so the controller counts the round and repairs from the stall.
			if conversation.Stalled && parent.Err() == nil && ctx.Err() == nil {
				changes, err := ws.Changes()
				if err != nil {
					return Result{}, err
				}
				return Result{Work: &contract.RuntimeWorkResult{
					Candidate:      changeCandidate(changes, nil, "The modifying process wrote nothing for the stall period and was stopped.", false),
					Model:          model,
					ToolVersion:    *readiness.Codex,
					Usage:          currentUsage(),
					Stalled:        pointer(true),
					StalledProcess: pointer(contract.RuntimeWorkResultStalledProcessModifying),
				}}, nil
			}
			if !conversation.Reviewed || review == nil || review.turn != conversation.Turns {
				review = nil
			}
			generated = codexoutput.Output{Text: conversation.Text, Usage: conversation.Usage}
			if conversation.InputRequested {
				generated.Text = inputRequestedAnswer(false)
			}
		} else {
			ready, verified := state.verifiedChecks()
			prompt, err := prompts.WorkPrompt(work, prompts.WorkOptions{ChecksVerified: ready, VerifiedChecks: verified})
			if err != nil {
				return Result{}, err
			}
			if processResult, err = t.model(ctx, root, ws, stageEffort(kind), prompt, schema, true); err != nil {
				return Result{}, err
			}
			if !processResult.Terminated {
				return Result{}, failure(contract.RuntimeErrorOutcomeUnknown)
			}
			generated = codexoutput.Parse(processResult.Stdout)
		}
		mu.Lock()
		usage = cloneUsage(generated.Usage)
		mu.Unlock()
		if _, ok := parseJSON(generated.Text); !ok {
			return Result{}, answerError(processResult, errMalformedAnswer)
		}
		parsed, err := decodeCandidate([]byte(citeFixedFiles(generated.Text, work.Snapshot.Files)))
		if err != nil {
			return Result{}, answerError(processResult, err)
		}
		if parsed.Kind != kind {
			return Result{}, failure(contract.InvalidInput)
		}
		candidate = parsed
		switch candidate.Kind {
		case contract.RuntimeReviewEvidenceSessionProfileStageBaseline:
			candidate.Coverage = coverFixedFiles(candidate.Coverage, work.Snapshot.Files)
			candidate.ToolVersion = pointer(*readiness.AdrWriter)
		case contract.RuntimeReviewEvidenceSessionProfileStageOntology:
			candidate.ToolVersion = pointer(*readiness.OntologyWriter)
		}
		if err := requireCompleted(processResult); err != nil {
			return Result{}, err
		}
		if _, err := t.remaining(ctx); err != nil {
			return Result{}, err
		}
		if candidate.Kind == changeKind {
			current, err := ws.Changes()
			if err != nil {
				return Result{}, err
			}
			reviewed := review
			same := false
			if reviewed != nil {
				a, errA := workflowartifacts.Fingerprint(current)
				b, errB := workflowartifacts.Fingerprint(reviewed.changes)
				same = errA == nil && errB == nil && a == b
			}
			copied := *candidate
			// The last turn's checks ran on exactly this tree while the session was stopped; reuse them.
			if same {
				copied.Changes, copied.Checks = reviewed.changes, candidateChecks(reviewed.checks)
			} else {
				observedChanges, haveObserved = current, true
				before, err := ws.Tree()
				if err != nil {
					return Result{}, err
				}
				checks, err := t.checks(ctx, ws, work.Run.Profile.Checks)
				if err != nil {
					return Result{}, err
				}
				now, err := ws.Tree()
				if err != nil {
					return Result{}, err
				}
				if !workspace.UnchangedSource(before, now) {
					return Result{}, failure(contract.InvalidInput)
				}
				copied.Changes, copied.Checks = current, candidateChecks(checks)
			}
			if copied.Changes == nil {
				copied.Changes = []contract.Change{}
			}
			candidate = &copied
			observedChanges, haveObserved = candidate.Changes, true
			if err := t.afterRun(ctx, root, state); err != nil {
				return Result{}, err
			}
		} else {
			changes, err := ws.Changes()
			if err != nil {
				return Result{}, err
			}
			if len(changes) != 0 {
				return Result{}, failure(contract.InvalidInput)
			}
		}
		if candidate.Kind == contract.RuntimeReviewEvidenceSessionProfileStageOntology {
			if err := t.validateOntology(ctx, root, ws, candidate); err != nil {
				return Result{}, err
			}
		}
		if _, err := t.remaining(ctx); err != nil {
			return Result{}, err
		}
		produced := contract.RuntimeWorkResult{Candidate: *candidate, Model: model, ToolVersion: *readiness.Codex, Usage: currentUsage()}
		producedResult = &produced
		// Declared previews are captured from the base and the candidate as review evidence; a failed capture is
		// recorded as such and never fails the round.
		if candidate.Kind == changeKind && len(candidate.Changes) > 0 {
			screens, err := t.captureScreens(ctx, root, work, candidate.Changes)
			if err != nil {
				return Result{}, err
			}
			if screens != nil {
				produced.Screens = screens
				producedResult = &produced
			}
		}
		return Result{Work: &produced}, nil
	}
	result, err := work()
	if err == nil {
		return result, nil
	}
	if codeOf(err) == contract.RuntimeErrorOutcomeUnknown {
		return Result{}, err
	}
	if producedResult != nil {
		interrupted := *producedResult
		interrupted.Interrupted = pointer(true)
		return Result{Work: &interrupted}, nil
	}
	if candidate != nil && slices.Contains([]domain.Stage{
		contract.RuntimeReviewEvidenceSessionProfileStageBaseline,
		contract.RuntimeReviewEvidenceSessionProfileStageOntology,
		contract.RuntimeReviewEvidenceSessionProfileStageReview,
	}, candidate.Kind) {
		return Result{Work: &contract.RuntimeWorkResult{
			Candidate: *candidate, Model: model, ToolVersion: *readiness.Codex, Usage: currentUsage(), Interrupted: pointer(true),
		}}, nil
	}
	if ws != nil && changeRound {
		changes := observedChanges
		if !haveObserved {
			if changes, err = ws.Changes(); err != nil {
				return Result{}, err
			}
		}
		scopeChanged := candidate != nil && candidate.Kind == changeKind && candidate.ScopeChanged != nil && *candidate.ScopeChanged
		return Result{Work: &contract.RuntimeWorkResult{
			Candidate:   changeCandidate(changes, nil, "Work stopped before the build completed.", scopeChanged),
			Model:       model,
			ToolVersion: *readiness.Codex,
			Usage:       currentUsage(),
			Interrupted: pointer(true),
		}}, nil
	}
	if codeOf(err) != "" {
		return Result{}, err
	}
	return Result{}, failure(contract.InvalidInput)
}

// assess is the isolated pull request review: one read-only invocation in the fixed head that must change
// nothing.
func (t *task) assess(ctx context.Context, root string, ws *workspace.Workspace, input *contract.RuntimeInput) (Result, error) {
	prompt, err := prompts.ReviewPrompt(input)
	if err != nil {
		return Result{}, err
	}
	processResult, err := t.model(ctx, root, ws, assessEffort, prompt, pullReviewSchema, true)
	if err != nil {
		return Result{}, err
	}
	if err := requireCompleted(processResult); err != nil {
		return Result{}, err
	}
	if _, err := t.remaining(ctx); err != nil {
		return Result{}, err
	}
	changes, err := ws.Changes()
	if err != nil {
		return Result{}, err
	}
	if len(changes) > 0 {
		return Result{}, failure(contract.InvalidInput)
	}
	generated := codexoutput.Parse(processResult.Stdout)
	review, err := parsePullReview(generated.Text)
	if err != nil {
		return Result{}, err
	}
	result := &contract.RuntimeReviewResult{Model: t.opts.Model, Review: *review, ToolVersion: *t.opts.Readiness.Codex}
	if usage := generated.Usage; usage != nil {
		result.Usage = &contract.RuntimeReviewResultUsage{InputTokens: usage.InputTokens, OutputTokens: usage.OutputTokens, TotalTokens: usage.TotalTokens, Turns: usage.Turns,
			CachedInputTokens: usage.CachedInputTokens}
	}
	return Result{Review: result}, nil
}

// recheck runs a head's registered checks on the fixed head itself. The declared language tools come first,
// as before a modifying round's checks; without them no check runs, and every one fails: a check that could
// not run never counts as passed. A check that changes the tree invalidates every result.
func (t *task) recheck(ctx context.Context, root string, ws *workspace.Workspace, input *contract.RuntimeInput, state *round) (Result, error) {
	limits := contract.FactoryHooks{}
	if input.ToolsTimeoutMS != nil {
		limits.TimeoutMS = input.ToolsTimeoutMS
	}
	failed, err := t.installTools(ctx, root, state, limits)
	if err != nil {
		return Result{}, err
	}
	var steps []contract.HookResult
	if len(state.results) > 0 {
		steps = slices.Clone(state.results)
	}
	if failed != nil {
		checks := make([]contract.RuntimeCheckResultCheck, len(input.Checks))
		for i, check := range input.Checks {
			checks[i] = contract.RuntimeCheckResultCheck{
				Command: check.Command, Name: check.Name, ExitCode: nil,
				Status:     contract.ProbeReceiptBaseStatusFailed,
				DurationMS: 0,
				Summary:    "The declared language tools could not be installed; the check did not run.",
			}
		}
		return Result{Check: &contract.RuntimeCheckResult{Checks: checks, Hooks: steps}}, nil
	}
	before, err := ws.Tree()
	if err != nil {
		return Result{}, err
	}
	results, err := t.checks(ctx, ws, input.Checks)
	if err != nil {
		return Result{}, err
	}
	now, err := ws.Tree()
	if err != nil {
		return Result{}, err
	}
	if !workspace.UnchangedSource(before, now) {
		return Result{}, failure(contract.InvalidInput)
	}
	checks := make([]contract.RuntimeCheckResultCheck, len(results))
	for i, check := range results {
		checks[i] = contract.RuntimeCheckResultCheck(check)
	}
	return Result{Check: &contract.RuntimeCheckResult{Checks: checks, Hooks: steps}}, nil
}
