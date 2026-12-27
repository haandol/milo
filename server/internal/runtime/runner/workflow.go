package runner

import (
	"context"
	"encoding/json"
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

// checkEvidence is the check results that still describe the current source, by check identity in the order
// the identities were first recorded.
type checkEvidence struct {
	keys   []string
	values map[string][]domain.CheckResult
}

func (c *checkEvidence) clear() { c.keys, c.values = nil, map[string][]domain.CheckResult{} }

// record adds a check's latest results, keeping as many as the profile registers that identity.
func (c *checkEvidence) record(profile contract.RuntimeWorkInputRunProfile, check contract.Check, actual []domain.CheckResult) {
	if c.values == nil {
		c.values = map[string][]domain.CheckResult{}
	}
	key := domain.CheckIdentity(check.Name, check.Command)
	count := 0
	for _, registered := range profile.Checks {
		if domain.CheckIdentity(registered.Name, registered.Command) == key {
			count++
		}
	}
	previous, seen := c.values[key]
	if !seen {
		c.keys = append(c.keys, key)
	}
	kept := append(slices.Clone(previous), actual...)
	// A JavaScript slice(-0) keeps everything.
	if count > 0 && len(kept) > count {
		kept = kept[len(kept)-count:]
	}
	c.values[key] = kept
}

// results are every kept result, in recording order.
func (c *checkEvidence) results() []domain.CheckResult {
	all := []domain.CheckResult{}
	for _, key := range c.keys {
		all = append(all, c.values[key]...)
	}
	return all
}

// observation is one executed step as the runner observed it.
type observation struct {
	stepID          string
	inputs          []string
	outputs         []string
	checks          []domain.CheckResult
	inputArtifacts  []contract.RuntimeWorkflowObservationInputArtifact
	outputArtifacts []contract.RuntimeWorkflowObservationOutputArtifact
	sourceDigest    string
}

func (o *observation) contract() domain.WorkflowObservation {
	return domain.WorkflowObservation{
		StepID:          o.stepID,
		Inputs:          slices.Clone(o.inputs),
		Outputs:         slices.Clone(o.outputs),
		Checks:          slices.Clone(o.checks),
		InputArtifacts:  slices.Clone(o.inputArtifacts),
		OutputArtifacts: slices.Clone(o.outputArtifacts),
		SourceDigest:    pointer(o.sourceDigest),
	}
}

func observed(observations []*observation) []domain.WorkflowObservation {
	out := make([]domain.WorkflowObservation, len(observations))
	for i, o := range observations {
		out[i] = o.contract()
	}
	return out
}

// workflowProfile is what the domain judges a run profile's workflow against.
func workflowProfile(profile contract.RuntimeWorkInputRunProfile) (domain.WorkflowProfile, error) {
	judged := domain.WorkflowProfile{Stages: profile.Stages, Checks: profile.Checks, Limits: profile.Limits}
	if profile.Workflow != nil {
		raw, err := json.Marshal(profile.Workflow)
		if err != nil {
			return domain.WorkflowProfile{}, err
		}
		judged.Workflow = raw
	}
	return judged, nil
}

func artifactIDs(artifacts []workflowartifacts.Artifact) []string {
	ids := make([]string, len(artifacts))
	for i, artifact := range artifacts {
		ids[i] = artifact.ID
	}
	return ids
}

func byID(artifacts ...[]workflowartifacts.Artifact) map[string]workflowartifacts.Artifact {
	available := map[string]workflowartifacts.Artifact{}
	for _, list := range artifacts {
		for _, artifact := range list {
			available[artifact.ID] = artifact
		}
	}
	return available
}

// workReview is the last turn whose step checks ran while the session was stopped: on this tree, completely
// or not.
type workReview struct {
	turn     int
	tree     workspace.Tree
	complete bool
}

// workflow executes one permitted path of the frozen within-stage graph in the existing workspace and
// deadline. Artifact values are delivered explicitly; observations attest delivery, public output and actual
// checks, not private reasoning. With no branch selector in the contract, the first declared successor runs.
func (t *task) workflow(ctx context.Context, root string, ws *workspace.Workspace, input *contract.RuntimeWorkInput, state *round) (contract.RuntimeWorkResult, error) {
	work, err := clone(input)
	if err != nil {
		return contract.RuntimeWorkResult{}, err
	}
	profile, kind := work.Run.Profile, work.Run.Kind
	judged, err := workflowProfile(profile)
	if err != nil {
		return contract.RuntimeWorkResult{}, err
	}
	candidateID, _ := workflowartifacts.CandidateArtifact(kind)
	var observations []*observation
	available, err := workflowartifacts.FixedArtifacts(work)
	if err != nil {
		return contract.RuntimeWorkResult{}, err
	}
	var candidate *contract.Candidate
	changes, err := ws.Changes()
	if err != nil {
		return contract.RuntimeWorkResult{}, err
	}
	// source is the tree the current change candidate was observed on; nil when there is none.
	var source workspace.Tree
	checked := &checkEvidence{}
	checked.clear()
	var mu sync.Mutex
	var usage *contract.RuntimeWorkResultUsage
	totalUsage := contract.RuntimeWorkResultUsage{}
	usageKnown := true
	// breached means a read-only step changed its workspace, which its read-only mount should have made
	// impossible.
	breached := false
	result := func(value contract.Candidate, interrupted bool) contract.RuntimeWorkResult {
		mu.Lock()
		defer mu.Unlock()
		r := contract.RuntimeWorkResult{
			Candidate:            value,
			Model:                t.opts.Model,
			ToolVersion:          *t.opts.Readiness.Codex,
			Usage:                cloneUsage(usage),
			WorkflowObservations: observed(observations),
		}
		if interrupted {
			r.Interrupted = pointer(true)
		}
		return r
	}
	schema := stepSchema(kind)
	ready, factoryVerified := state.verifiedChecks()

	body := func() (contract.RuntimeWorkResult, error) {
		next, err := domain.WorkflowDispatch(judged, kind, nil)
		if err != nil {
			return contract.RuntimeWorkResult{}, err
		}
		for len(next) > 0 {
			if _, err := t.remaining(ctx); err != nil {
				return contract.RuntimeWorkResult{}, err
			}
			step := next[0]
			inputs, err := workflowartifacts.Delivered(step.Inputs, available)
			if err != nil {
				return contract.RuntimeWorkResult{}, err
			}
			before, err := ws.Tree()
			if err != nil {
				return contract.RuntimeWorkResult{}, err
			}
			if source != nil && !workspace.UnchangedSource(source, before) {
				checked.clear()
				return contract.RuntimeWorkResult{}, failure(contract.InvalidInput)
			}
			readOnly := kind != changeKind || !slices.Contains(step.Outputs, workflowartifacts.ChangeCandidate)
			if !readOnly {
				// Even a new candidate with identical bytes starts fresh check evidence, as the graph requires.
				checked.clear()
				source = nil
			}
			digestOf := before
			if source != nil {
				digestOf = source
			}
			current := &observation{
				stepID:          step.ID,
				inputs:          artifactIDs(inputs),
				outputs:         []string{},
				checks:          []domain.CheckResult{},
				inputArtifacts:  workflowartifacts.InputBindings(inputs),
				outputArtifacts: []contract.RuntimeWorkflowObservationOutputArtifact{},
				sourceDigest:    workflowartifacts.SourceDigest(digestOf),
			}
			if kind == changeKind {
				if readOnly {
					t.report(contract.RuntimeObservationPhaseEvaluating)
				} else {
					t.report(contract.RuntimeObservationPhaseModifying)
				}
			}
			handoffs := []contract.WorkflowHandoff{}
			for _, edge := range profile.Workflow.Handoffs {
				if edge.From == step.ID || edge.To == step.ID {
					handoffs = append(handoffs, edge)
				}
			}
			prompt, err := prompts.WorkPrompt(work, prompts.WorkOptions{
				Workflow:       &prompts.WorkflowContext{Step: step, Artifacts: inputs, Handoffs: handoffs, ReadOnly: readOnly},
				ChecksVerified: ready,
				VerifiedChecks: factoryVerified,
			})
			if err != nil {
				return contract.RuntimeWorkResult{}, err
			}
			var processResult process.Result
			var generated codexoutput.Output
			// review is the turn whose step checks ran on its tree while the session was stopped.
			var review *workReview
			if readOnly {
				processResult, err = t.model(ctx, root, ws, stageEffort(kind), prompt, schema, readOnly)
				if err != nil {
					return contract.RuntimeWorkResult{}, err
				}
				generated = codexoutput.Parse(processResult.Stdout)
			} else {
				afterTurn := func(ctx context.Context, turn codexappserver.Turn) (string, bool, error) {
					review = nil
					checked.clear()
					current.checks = []domain.CheckResult{}
					response, err := parseStepResponse(turn.Text, kind)
					if err != nil || len(step.RequiredChecks) == 0 || !workflowartifacts.CheckableAnswer(step, response.Candidate, response.artifactIDs()) {
						return "", false, nil
					}
					// The actual change is taken before any check runs, as after a one-shot invocation.
					var tree workspace.Tree
					if changes, tree, err = ws.ChangesAndTree(); err != nil {
						return "", false, err
					}
					complete := true
					// What each check printed, for the next turn only; it never enters the step's observation.
					outputs := []string{}
					for i, check := range step.RequiredChecks {
						actual, printed, err := t.runChecks(ctx, ws, []contract.Check{check})
						if err != nil {
							return "", false, err
						}
						now, err := ws.Tree()
						if err != nil {
							return "", false, err
						}
						if !workspace.UnchangedSource(tree, now) {
							checked.clear()
							current.checks = []domain.CheckResult{}
							// The step was invoked and observed, as when its checks follow a one-shot invocation.
							mu.Lock()
							observations = append(observations, current)
							mu.Unlock()
							return "", false, failure(contract.InvalidInput)
						}
						current.checks = append(current.checks, actual...)
						outputs = append(outputs, printed...)
						checked.record(profile, check, actual)
						if t.expired(ctx) {
							complete = i == len(step.RequiredChecks)-1
							break
						}
					}
					// What the checks left behind stays out of the candidate and of the next turn's change.
					if err := ws.Rebase(tree); err != nil {
						return "", false, err
					}
					review = &workReview{turn: turn.Number, tree: tree, complete: complete}
					if turn.Last || !complete || allPassed(current.checks) || t.expired(ctx) {
						return "", false, nil
					}
					t.report(contract.RuntimeObservationPhaseModifying)
					next, err := prompts.ContinuationPrompt(turn.Number+1, current.checks, outputs)
					return next, err == nil, err
				}
				// A step that ends with an error still reports what its session was known to use.
				onUsage := func(session *contract.RuntimeWorkResultUsage) {
					mu.Lock()
					defer mu.Unlock()
					if usageKnown && session != nil {
						sum := addUsage(totalUsage, *session)
						usage = &sum
					} else {
						usage = nil
					}
				}
				conversation, err := t.converse(ctx, ws, work, prompt, schema, state, afterTurn, onUsage)
				if err != nil {
					// A session that ended in an error leaves no check that still describes the tree.
					checked.clear()
					current.checks = []domain.CheckResult{}
					return contract.RuntimeWorkResult{}, err
				}
				processResult = conversation.Result
				// Checks of an earlier turn say nothing about the tree a later turn left.
				if !conversation.Reviewed || review == nil || review.turn != conversation.Turns {
					review = nil
					checked.clear()
					current.checks = []domain.CheckResult{}
				}
				generated = codexoutput.Output{Text: conversation.Text, Usage: conversation.Usage}
				if conversation.InputRequested {
					generated.Text = inputRequestedAnswer(true)
				}
			}
			if !processResult.Terminated {
				return contract.RuntimeWorkResult{}, failure(contract.RuntimeErrorOutcomeUnknown)
			}
			// A modifying step that wrote nothing for the stall period stops this round only, as without a
			// workflow: its actual changes return without checks and the controller repairs from the stall.
			if processResult.Stalled && kind == changeKind && !readOnly && ctx.Err() == nil {
				actual, err := ws.Changes()
				if err != nil {
					return contract.RuntimeWorkResult{}, err
				}
				stalled := result(changeCandidate(actual, nil, "The modifying process wrote nothing for the stall period and was stopped.", false), false)
				stalled.Stalled = pointer(true)
				stalled.StalledProcess = pointer(contract.RuntimeWorkResultStalledProcessModifying)
				return stalled, nil
			}
			// A read-only step that wrote nothing for the stall period stalls the round as an evaluating process:
			// the earlier steps' changes return with the checks that still describe them and the usage the finished
			// steps reported; the stalled step's own usage is not added. One that changed its workspace as well
			// crossed its read-only mount instead.
			if processResult.Stalled && kind == changeKind && readOnly && ctx.Err() == nil {
				if !holds(ws, before) {
					breached = true
					checked.clear()
					return contract.RuntimeWorkResult{}, failure(contract.InvalidInput)
				}
				var kept []domain.CheckResult
				if source != nil {
					kept = checked.results()
				}
				stalled := result(changeCandidate(changes, candidateChecks(kept), "A read-only workflow step wrote nothing for the stall period and was stopped.", false), false)
				stalled.Stalled = pointer(true)
				stalled.StalledProcess = pointer(contract.RuntimeWorkResultStalledProcessEvaluating)
				return stalled, nil
			}
			mu.Lock()
			observations = append(observations, current)
			usageKnown = usageKnown && generated.Usage != nil
			if generated.Usage != nil {
				totalUsage = addUsage(totalUsage, *generated.Usage)
				usageKnown = usageKnown && knownUsage(totalUsage)
			}
			usage = nil
			if usageKnown {
				usage = cloneUsage(&totalUsage)
			}
			mu.Unlock()
			// A read-only step's workspace is mounted without write access: any path it changed, an ignored one
			// included, or a tree it left unreadable, means that isolation did not hold.
			after, err := ws.Tree()
			if err != nil {
				if readOnly {
					breached = true
					checked.clear()
				}
				return contract.RuntimeWorkResult{}, err
			}
			if readOnly && !workspace.SameTree(before, after) {
				breached = true
				checked.clear()
				return contract.RuntimeWorkResult{}, failure(contract.InvalidInput)
			}
			if !readOnly {
				if changes, err = ws.Changes(); err != nil {
					return contract.RuntimeWorkResult{}, err
				}
			}
			response, err := parseStepResponse(citeFixedFiles(generated.Text, work.Snapshot.Files), kind)
			if err != nil {
				return contract.RuntimeWorkResult{}, answerError(processResult, err)
			}
			produced := response.Candidate
			if produced != nil {
				switch produced.Kind {
				case contract.RuntimeReviewEvidenceSessionProfileStageBaseline:
					produced.Coverage = coverFixedFiles(produced.Coverage, work.Snapshot.Files)
					produced.ToolVersion = pointer(*t.opts.Readiness.AdrWriter)
				case contract.RuntimeReviewEvidenceSessionProfileStageOntology:
					produced.ToolVersion = pointer(*t.opts.Readiness.OntologyWriter)
				case changeKind:
					copied := *produced
					copied.Changes, copied.Checks = slices.Clone(changes), []contract.CandidateCheck{}
					produced = &copied
				}
			}
			if produced != nil && slices.Contains(step.Outputs, candidateID) {
				candidate = produced
			}
			scopeChanged := produced != nil && produced.Kind == changeKind && produced.ScopeChanged != nil && *produced.ScopeChanged
			if scopeChanged {
				copied := *produced
				copied.Changes, copied.Checks = slices.Clone(changes), []contract.CandidateCheck{}
				candidate = &copied
			}
			if err := requireCompleted(processResult); err != nil {
				return contract.RuntimeWorkResult{}, err
			}
			if _, err := t.remaining(ctx); err != nil {
				return contract.RuntimeWorkResult{}, err
			}
			if produced != nil && produced.Kind == contract.RuntimeReviewEvidenceSessionProfileStageOntology {
				if err := t.validateOntology(ctx, root, ws, produced); err != nil {
					return contract.RuntimeWorkResult{}, err
				}
			}
			values := map[string]any{}
			if produced != nil {
				values = workflowartifacts.CandidateArtifacts(produced)
			}
			for _, item := range response.Artifacts {
				_, taken := values[item.ID]
				if !slices.Contains(step.Outputs, item.ID) || workflowartifacts.IsFixed(item.ID) || workflowartifacts.IsBuiltIn(item.ID) || taken {
					return contract.RuntimeWorkResult{}, failure(contract.InvalidInput)
				}
				values[item.ID] = map[string]any{"summary": item.Summary}
			}
			outputs := []workflowartifacts.Artifact{}
			for _, id := range step.Outputs {
				value, ok := values[id]
				if !ok {
					continue
				}
				output, err := workflowartifacts.NewArtifact(id, value)
				if err != nil {
					return contract.RuntimeWorkResult{}, err
				}
				outputs = append(outputs, output)
			}
			current.outputs = artifactIDs(outputs)
			current.outputArtifacts = workflowartifacts.OutputBindings(outputs)
			available = byID(inputs, outputs)
			if _, ok := available[workflowartifacts.ChangeCandidate]; !readOnly && ok {
				source = after
			}
			digestOf = after
			if source != nil {
				digestOf = source
			}
			current.sourceDigest = workflowartifacts.SourceDigest(digestOf)
			// A step that reports the work needs a contract outside the reviewed scope ends the workflow with a
			// completed candidate of the actual changes, so the controller returns it to decision confirmation.
			if scopeChanged {
				var kept []domain.CheckResult
				if source != nil {
					kept = checked.results()
				}
				copied := *produced
				copied.Changes, copied.Checks = slices.Clone(changes), candidateChecks(kept)
				return result(copied, false), nil
			}
			for _, id := range step.Outputs {
				if id != workflowartifacts.DevelopmentCheckResults && !slices.Contains(current.outputs, id) {
					return contract.RuntimeWorkResult{}, failure(contract.RuntimeErrorNotReady)
				}
			}
			_, delivered := available[workflowartifacts.ChangeCandidate]
			if len(step.RequiredChecks) > 0 && (source == nil || !delivered) {
				return contract.RuntimeWorkResult{}, failure(contract.RuntimeErrorNotReady)
			}
			// The last turn's checks already ran on exactly this source while the session was stopped.
			reused := review != nil && review.complete && workspace.SameTree(review.tree, after)
			if !readOnly && !reused {
				checked.clear()
				current.checks = []domain.CheckResult{}
			}
			if !reused {
				for _, check := range step.RequiredChecks {
					actual, err := t.checks(ctx, ws, []contract.Check{check})
					if err != nil {
						return contract.RuntimeWorkResult{}, err
					}
					// Compare after each command: another check must not be able to restore a mutated source.
					now, err := ws.Tree()
					if err != nil {
						return contract.RuntimeWorkResult{}, err
					}
					if !workspace.UnchangedSource(source, now) {
						checked.clear()
						current.checks = []domain.CheckResult{}
						return contract.RuntimeWorkResult{}, failure(contract.InvalidInput)
					}
					current.checks = append(current.checks, actual...)
					checked.record(profile, check, actual)
					if _, err := t.remaining(ctx); err != nil {
						return contract.RuntimeWorkResult{}, err
					}
				}
			}
			if slices.Contains(step.Outputs, workflowartifacts.DevelopmentCheckResults) && source != nil && delivered {
				checks, err := workflowartifacts.NewArtifact(workflowartifacts.DevelopmentCheckResults, map[string]any{
					"sourceDigest": current.sourceDigest,
					"checks":       checked.results(),
				})
				if err != nil {
					return contract.RuntimeWorkResult{}, err
				}
				available[checks.ID] = checks
				current.outputs = append(current.outputs, checks.ID)
				current.outputArtifacts = append(current.outputArtifacts, workflowartifacts.OutputBindings([]workflowartifacts.Artifact{checks})...)
			}
			if _, err := t.remaining(ctx); err != nil {
				return contract.RuntimeWorkResult{}, err
			}
			mu.Lock()
			done := observed(observations)
			mu.Unlock()
			if next, err = domain.WorkflowDispatch(judged, kind, done); err != nil {
				return contract.RuntimeWorkResult{}, err
			}
			if len(next) > 0 {
				var edge contract.WorkflowHandoff
				for _, handoff := range profile.Workflow.Handoffs {
					if handoff.From == step.ID && handoff.To == next[0].ID {
						edge = handoff
						break
					}
				}
				handed, err := workflowartifacts.Delivered(edge.Artifacts, available)
				if err != nil {
					return contract.RuntimeWorkResult{}, err
				}
				available = byID(handed)
				if !slices.Contains(edge.Artifacts, workflowartifacts.ChangeCandidate) {
					source = nil
					checked.clear()
				}
			}
		}
		mu.Lock()
		done := observed(observations)
		mu.Unlock()
		if err := domain.ValidateWorkflowExecution(judged, kind, done); err != nil {
			return contract.RuntimeWorkResult{}, err
		}
		output, ok := available[candidateID]
		if !ok {
			return contract.RuntimeWorkResult{}, failure(contract.RuntimeErrorNotReady)
		}
		raw, err := json.Marshal(output.Value)
		if err != nil {
			return contract.RuntimeWorkResult{}, err
		}
		final, err := decodeCandidate(raw)
		if err != nil {
			return contract.RuntimeWorkResult{}, err
		}
		candidate = final
		for id, value := range workflowartifacts.CandidateArtifacts(candidate) {
			if id == candidateID {
				continue
			}
			digest, err := workflowartifacts.Fingerprint(value)
			if err != nil {
				return contract.RuntimeWorkResult{}, err
			}
			if artifact, ok := available[id]; !ok || artifact.Digest != digest {
				return contract.RuntimeWorkResult{}, failure(contract.RuntimeErrorNotReady)
			}
		}
		if candidate.Kind == changeKind {
			if source == nil {
				checked.clear()
				return contract.RuntimeWorkResult{}, failure(contract.RuntimeErrorNotReady)
			}
			now, err := ws.Tree()
			if err != nil {
				return contract.RuntimeWorkResult{}, err
			}
			if !workspace.UnchangedSource(source, now) || !domain.ChangeChecksHeld(profile.Checks, checked.results()) {
				checked.clear()
				return contract.RuntimeWorkResult{}, failure(contract.RuntimeErrorNotReady)
			}
			copied := *candidate
			copied.Checks = candidateChecks(checked.results())
			candidate = &copied
		}
		if _, err := t.remaining(ctx); err != nil {
			return contract.RuntimeWorkResult{}, err
		}
		return result(*candidate, false), nil
	}

	completed, err := body()
	if err == nil {
		return completed, nil
	}
	if codeOf(err) == contract.RuntimeErrorOutcomeUnknown {
		return contract.RuntimeWorkResult{}, err
	}
	if kind == changeKind {
		checkedFailure := false
		if !breached && !t.expired(ctx) && source != nil {
			now, treeErr := ws.Tree()
			if treeErr != nil {
				return contract.RuntimeWorkResult{}, treeErr
			}
			failed := slices.ContainsFunc(checked.results(), func(check domain.CheckResult) bool {
				return check.Status == contract.ProbeReceiptBaseStatusFailed
			})
			checkedFailure = workspace.UnchangedSource(source, now) && failed && candidate != nil &&
				candidate.Kind == changeKind && (candidate.ScopeChanged == nil || !*candidate.ScopeChanged)
		}
		summary, scopeChanged := "Work stopped before the workflow completed.", false
		if candidate != nil && candidate.Kind == changeKind {
			if candidate.Summary != nil {
				summary = *candidate.Summary
			}
			scopeChanged = candidate.ScopeChanged != nil && *candidate.ScopeChanged
		}
		stopped := result(changeCandidate(slices.Clone(changes), candidateChecks(checked.results()), summary, scopeChanged), !checkedFailure)
		if breached {
			stopped.IsolationViolated = pointer(true)
		}
		return stopped, nil
	}
	if candidate != nil {
		return result(*candidate, true), nil
	}
	if codeOf(err) != "" {
		return contract.RuntimeWorkResult{}, err
	}
	return contract.RuntimeWorkResult{}, failure(contract.InvalidInput)
}

// inputRequestedAnswer is the answer of a round whose turn asked for input it never receives: a change of
// nothing claimed, so the round goes on with the workspace the turn left.
func inputRequestedAnswer(workflow bool) string {
	change := map[string]any{"kind": "change", "changes": []any{}, "checks": []any{}, "summary": InputRequestedSummary, "scopeChanged": false}
	var value any = change
	if workflow {
		value = map[string]any{"candidate": change, "artifacts": []any{}}
	}
	raw, _ := json.Marshal(value)
	return string(raw)
}
