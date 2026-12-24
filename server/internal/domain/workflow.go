package domain

import (
	"encoding/json"
	"errors"
	"fmt"
	"slices"
	"strings"

	"github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/jsjson"
)

// Stage is a kind of task, and the stage of the work a workflow step belongs to.
type Stage = runtime.RuntimeReviewEvidenceSessionProfileStage

// WorkflowDefinition is the within-stage workflow graph a profile freezes: an entry step per stage, the steps
// with their observable contracts, and the handoffs between steps of one stage. Its guards name controller
// obligations and confer no authority.
type WorkflowDefinition = runtime.Workflow

// WorkflowStep is one step of a workflow definition.
type WorkflowStep = runtime.WorkflowStep

// WorkflowObservation is what the controller observed of one executed step: the artifacts actually available
// and produced, and the checks actually executed, never a model's claimed workflow trace.
type WorkflowObservation = runtime.RuntimeWorkflowObservation

// WorkflowProfile is what a workflow is judged against: the profile's stages, registered checks and limits,
// and its explicit workflow. A nil Workflow means the profile has none, and the built-in contracts of its
// stages and checks apply; any other value, JSON null included, must be a valid workflow.
type WorkflowProfile struct {
	Stages   []Stage
	Checks   []DevelopmentCheck
	Limits   runtime.Limits
	Workflow json.RawMessage
}

// ErrMalformedProfile is the failure of a profile, or its explicit workflow, that does not match the runtime
// contract's structure. It is a structural parse failure and not a public failure category (*Error).
var ErrMalformedProfile = errors.New("the workflow profile does not match the contract")

type stageContract struct {
	purpose        string
	responsibility string
	inputs         []string
	outputs        []string
	preconditions  []runtime.WorkflowStepPrecondition
	stopRules      []runtime.WorkflowStepStopRule
}

var commonInputs = []string{"fixed_source", "fixed_profile"}

var commonPreconditions = []runtime.WorkflowStepPrecondition{
	runtime.CurrentAuthority, runtime.FixedBasis, runtime.CurrentMergePolicy, runtime.CumulativeBudget,
}

var commonStops = []runtime.WorkflowStepStopRule{
	runtime.AuthorityLost,
	runtime.ProjectInactive,
	runtime.WorkflowStepStopRuleCancelled,
	runtime.BasisChanged,
	runtime.WorkflowStepStopRuleBudgetExhausted,
	runtime.TerminationUnknown,
	runtime.WorkflowStepStopRuleOutcomeUnknown,
}

func with(base []string, more ...string) []string { return append(slices.Clone(base), more...) }

var stageContracts = map[Stage]stageContract{
	runtime.RuntimeReviewEvidenceSessionProfileStageBaseline: {
		purpose:        "기존 결정과 개발 지침을 검토 가능한 기준선 후보로 보존한다.",
		responsibility: "고정한 소스 전체의 검토 범위와 기준선 후보를 반환한다.",
		inputs:         commonInputs,
		outputs:        []string{"baseline_candidate", "coverage"},
	},
	runtime.RuntimeReviewEvidenceSessionProfileStageOntology: {
		purpose:        "채택된 기준선의 업무 의미를 근거가 있는 모델 후보로 전달한다.",
		responsibility: "고정한 기준선과 소스에 대응하는 온톨로지 후보와 근거를 반환한다.",
		inputs:         with(commonInputs, "adopted_baseline"),
		outputs:        []string{"ontology_candidate", "source_evidence"},
		preconditions:  []runtime.WorkflowStepPrecondition{runtime.AdoptedBaseline, runtime.OntologyEnabled},
	},
	runtime.RuntimeReviewEvidenceSessionProfileStageAnalysis: {
		purpose:        "요청과 기존 계약의 차이를 분류하고 확인할 범위를 전달한다.",
		responsibility: "고정 요청의 분석 결과와 소스 근거, 검사 후보를 반환한다.",
		inputs:         with(commonInputs, "adopted_baseline", "fixed_request", "fixed_ontology"),
		outputs:        []string{"analysis", "source_evidence", "check_candidates"},
		preconditions:  []runtime.WorkflowStepPrecondition{runtime.AdoptedBaseline},
	},
	runtime.RuntimeReviewEvidenceSessionProfileStageDecision: {
		purpose:        "새 계약이나 계약 변경을 사용자가 검토할 결정 후보로 만든다.",
		responsibility: "분석에 대응하는 결정 후보와 관찰 기준, 선행 결정 참조를 반환한다.",
		inputs:         with(commonInputs, "adopted_baseline", "fixed_request", "fixed_ontology", "fixed_analysis"),
		outputs:        []string{"decision_candidate", "verification", "prerequisites"},
		preconditions:  []runtime.WorkflowStepPrecondition{runtime.AdoptedBaseline, runtime.AnalyzedRequest},
	},
	runtime.RuntimeReviewEvidenceSessionProfileStageChange: {
		purpose:        "승인된 범위의 실제 변경과 같은 변경에서 실행한 개발 검사 결과를 전달한다.",
		responsibility: "고정 분석과 필요한 결정 승인을 확인하고 변경 후보, 검사 결과와 범위 결과를 반환한다.",
		inputs: with(commonInputs,
			"adopted_baseline", "fixed_request", "fixed_ontology", "fixed_analysis", "decision_approvals"),
		outputs: []string{"change_candidate", "development_check_results", "change_scope"},
		preconditions: []runtime.WorkflowStepPrecondition{
			runtime.AdoptedBaseline,
			runtime.AnalyzedRequest,
			runtime.ApprovalOnNewContract,
			runtime.RegisteredDevelopmentChecks,
		},
		stopRules: []runtime.WorkflowStepStopRule{runtime.ApprovalMissing, runtime.CheckFailed, runtime.ScopeChanged},
	},
	runtime.RuntimeReviewEvidenceSessionProfileStageReview: {
		purpose:        "고정 실행의 관찰 근거를 검토하고 의미 변경 후보를 반환한다.",
		responsibility: "업무 경계와 인계·검사·중단을 대조하며 어떤 대상도 승인하지 않는다.",
		inputs:         with(commonInputs, "fixed_review"),
		outputs:        []string{"review_candidate"},
	},
}

// The stage whose step alone may produce each candidate artifact.
var candidateStages = map[string]Stage{
	"baseline_candidate": runtime.RuntimeReviewEvidenceSessionProfileStageBaseline,
	"ontology_candidate": runtime.RuntimeReviewEvidenceSessionProfileStageOntology,
	"analysis":           runtime.RuntimeReviewEvidenceSessionProfileStageAnalysis,
	"decision_candidate": runtime.RuntimeReviewEvidenceSessionProfileStageDecision,
	"change_candidate":   runtime.RuntimeReviewEvidenceSessionProfileStageChange,
	"review_candidate":   runtime.RuntimeReviewEvidenceSessionProfileStageReview,
}

const changeCandidate = "change_candidate"

// canonicalInput reports whether an artifact is a canonical input some stage contract receives; a step can
// never mint one.
func canonicalInput(artifact string) bool {
	for _, contract := range stageContracts {
		if slices.Contains(contract.inputs, artifact) {
			return true
		}
	}
	return false
}

// DefaultWorkflow is the built-in workflow of the stages and checks: one step per stage with its stage
// contract, the change step requiring every registered check, and no handoffs. Each entry describes one finite
// task iteration; retry admission and cumulative limits stay with the controller.
func DefaultWorkflow(stages []Stage, checks []DevelopmentCheck) WorkflowDefinition {
	workflow := WorkflowDefinition{
		Entries:  make([]runtime.WorkflowEntry, 0, len(stages)),
		Steps:    make([]WorkflowStep, 0, len(stages)),
		Handoffs: []runtime.WorkflowHandoff{},
	}
	for _, stage := range stages {
		contract := stageContracts[stage]
		required := []DevelopmentCheck{}
		if stage == runtime.RuntimeReviewEvidenceSessionProfileStageChange {
			for _, check := range checks {
				required = append(required, DevelopmentCheck{Name: check.Name, Command: slices.Clone(check.Command)})
			}
		}
		workflow.Entries = append(workflow.Entries, runtime.WorkflowEntry{Stage: stage, StepID: string(stage)})
		workflow.Steps = append(workflow.Steps, WorkflowStep{
			ID:             string(stage),
			Stage:          stage,
			Purpose:        contract.purpose,
			Responsibility: contract.responsibility,
			Inputs:         slices.Clone(contract.inputs),
			Outputs:        slices.Clone(contract.outputs),
			Preconditions:  append(slices.Clone(commonPreconditions), contract.preconditions...),
			StopRules:      append(slices.Clone(commonStops), contract.stopRules...),
			RequiredChecks: required,
			ContextIDS:     []string{},
			RuleIDS:        []string{},
			AdrPaths:       []string{},
			DecisionIDS:    []string{},
		})
	}
	return workflow
}

// conform checks value against the named contract document, as the profile's structure requires.
func conform(name string, value any) error {
	raw, err := json.Marshal(value)
	if err != nil {
		return fmt.Errorf("%w: %w", ErrMalformedProfile, err)
	}
	if err := runtime.Validate(name, raw); err != nil {
		return fmt.Errorf("%w: %s: %w", ErrMalformedProfile, name, err)
	}
	return nil
}

// parseWorkflow reads a workflow, checking the contract's structure and the rules it states only in code: a
// step's purpose and responsibility say something, and its contract paths are relative repository paths.
func parseWorkflow(raw json.RawMessage) (WorkflowDefinition, error) {
	var workflow WorkflowDefinition
	if err := runtime.Decode("workflow", raw, &workflow); err != nil {
		return WorkflowDefinition{}, fmt.Errorf("%w: workflow: %w", ErrMalformedProfile, err)
	}
	for _, step := range workflow.Steps {
		if jsjson.Trim(step.Purpose) == "" || jsjson.Trim(step.Responsibility) == "" {
			return WorkflowDefinition{}, fmt.Errorf("%w: a step's purpose or responsibility is blank", ErrMalformedProfile)
		}
		for _, path := range step.AdrPaths {
			if !repositoryPath(path) {
				return WorkflowDefinition{}, fmt.Errorf("%w: a step's contract path is not a relative repository path", ErrMalformedProfile)
			}
		}
	}
	if workflow.References != nil {
		for _, adr := range workflow.References.Adrs {
			if adr.Path != RequestStatementPath && !repositoryPath(adr.Path) {
				return WorkflowDefinition{}, fmt.Errorf("%w: a contract reference is not a relative repository path", ErrMalformedProfile)
			}
		}
	}
	return workflow, nil
}

// repositoryPath reports whether path is a relative repository path: no leading slash, no backslash, no
// empty, `.` or `..` segment and no control character.
func repositoryPath(path string) bool {
	if strings.HasPrefix(path, "/") || strings.Contains(path, `\`) {
		return false
	}
	for _, part := range strings.Split(path, "/") {
		if part == "" || part == "." || part == ".." {
			return false
		}
	}
	for _, r := range path {
		if r < 32 {
			return false
		}
	}
	return true
}

func unique[T comparable](values []T) bool {
	seen := make(map[T]struct{}, len(values))
	for _, value := range values {
		if _, ok := seen[value]; ok {
			return false
		}
		seen[value] = struct{}{}
	}
	return true
}

// includesAll reports whether actual holds every required value.
func includesAll[T comparable](actual, required []T) bool {
	for _, value := range required {
		if !slices.Contains(actual, value) {
			return false
		}
	}
	return true
}

// counts is how many times each check identity occurs.
func counts(checks []DevelopmentCheck) map[string]int {
	result := make(map[string]int, len(checks))
	for _, check := range checks {
		result[CheckIdentity(check.Name, check.Command)]++
	}
	return result
}

// ValidateWorkflow returns the workflow the profile permits, or why it permits none. A profile without a
// workflow uses its stages' built-in contracts; an explicit malformed graph is never replaced by them. A
// profile or workflow whose structure does not match the contract fails with ErrMalformedProfile; a
// structurally valid graph that breaks a workflow rule fails with InvalidInput.
//
// Every step keeps its stage's mandatory inputs, guards and stop rules, references only what the workflow
// declares, and produces no candidate of another stage and no canonical input. Entry steps take exactly their
// stage contract's inputs and have no incoming handoff; every other step is reached by handoffs within one
// stage that supply its inputs. Every terminal step yields its stage contract's outputs, and a terminal change
// step holds every registered check occurrence on every permitted path: check evidence is intersected at joins
// and invalidated by another change, so a passing branch cannot hide an unchecked path. A cycle, even one
// with an exit, is refused; retry uses the bounded controller.
func ValidateWorkflow(profile WorkflowProfile) (WorkflowDefinition, error) {
	for _, stage := range profile.Stages {
		if _, ok := stageContracts[stage]; !ok {
			return WorkflowDefinition{}, fmt.Errorf("%w: unknown stage", ErrMalformedProfile)
		}
	}
	for _, check := range profile.Checks {
		if err := conform("check", check); err != nil {
			return WorkflowDefinition{}, err
		}
	}
	if err := conform("limits", profile.Limits); err != nil {
		return WorkflowDefinition{}, err
	}
	if !unique(profile.Stages) {
		return WorkflowDefinition{}, NewError(InvalidInput)
	}
	raw := profile.Workflow
	if raw == nil {
		var err error
		if raw, err = json.Marshal(DefaultWorkflow(profile.Stages, profile.Checks)); err != nil {
			return WorkflowDefinition{}, fmt.Errorf("%w: %w", ErrMalformedProfile, err)
		}
	}
	workflow, err := parseWorkflow(raw)
	if err != nil {
		return WorkflowDefinition{}, err
	}
	if err := checkGraph(profile, workflow); err != nil {
		return WorkflowDefinition{}, err
	}
	return workflow, nil
}

func checkGraph(profile WorkflowProfile, workflow WorkflowDefinition) error {
	fail := NewError(InvalidInput)
	stages := profile.Stages
	steps := make(map[string]*WorkflowStep, len(workflow.Steps))
	for i := range workflow.Steps {
		steps[workflow.Steps[i].ID] = &workflow.Steps[i]
	}
	if len(steps) != len(workflow.Steps) {
		return fail
	}
	entryStages := make([]Stage, len(workflow.Entries))
	for i, entry := range workflow.Entries {
		entryStages[i] = entry.Stage
	}
	if !unique(entryStages) || len(workflow.Entries) != len(stages) || !includesAll(stages, entryStages) {
		return fail
	}
	entries := make([]string, 0, len(workflow.Entries))
	isEntry := map[string]bool{}
	for _, entry := range workflow.Entries {
		if !isEntry[entry.StepID] {
			entries = append(entries, entry.StepID)
			isEntry[entry.StepID] = true
		}
	}
	for _, entry := range workflow.Entries {
		if step := steps[entry.StepID]; step == nil || step.Stage != entry.Stage {
			return fail
		}
	}
	incoming := map[string][]runtime.WorkflowHandoff{}
	outgoing := map[string][]runtime.WorkflowHandoff{}
	edges := map[[2]string]bool{}
	for _, edge := range workflow.Handoffs {
		from, to := steps[edge.From], steps[edge.To]
		key := [2]string{edge.From, edge.To}
		if from == nil || to == nil || from.Stage != to.Stage || edges[key] {
			return fail
		}
		if !unique(edge.Artifacts) ||
			!includesAll(slices.Concat(from.Inputs, from.Outputs), edge.Artifacts) ||
			!includesAll(edge.Artifacts, to.Inputs) {
			return fail
		}
		edges[key] = true
		incoming[edge.To] = append(incoming[edge.To], edge)
		outgoing[edge.From] = append(outgoing[edge.From], edge)
	}
	registered := counts(profile.Checks)
	references := workflow.References
	var contextIDs, ruleIDs, adrPaths, decisionIDs []string
	if references != nil {
		for _, adr := range references.Adrs {
			adrPaths = append(adrPaths, adr.Path)
		}
		for _, decision := range references.Decisions {
			decisionIDs = append(decisionIDs, decision.ID)
		}
		contextIDs, ruleIDs = references.ContextIDS, references.RuleIDS
		if !unique(contextIDs) || !unique(ruleIDs) || !unique(adrPaths) || !unique(decisionIDs) {
			return fail
		}
		if references.Ontology == nil && (len(contextIDs) > 0 || len(ruleIDs) > 0) {
			return fail
		}
	}
	for i := range workflow.Steps {
		step := &workflow.Steps[i]
		contract := stageContracts[step.Stage]
		if !slices.Contains(stages, step.Stage) || !includesAll(step.Inputs, commonInputs) {
			return fail
		}
		for _, artifact := range step.Outputs {
			if stage, ok := candidateStages[artifact]; ok && stage != step.Stage {
				return fail
			}
		}
		if !unique(step.Inputs) || !unique(step.Outputs) || !unique(step.Preconditions) ||
			!unique(step.StopRules) || !unique(step.ContextIDS) || !unique(step.RuleIDS) ||
			!unique(step.AdrPaths) || !unique(step.DecisionIDS) {
			return fail
		}
		if !includesAll(step.Preconditions, slices.Concat(commonPreconditions, contract.preconditions)) ||
			!includesAll(step.StopRules, slices.Concat(commonStops, contract.stopRules)) ||
			!includesAll(contextIDs, step.ContextIDS) ||
			!includesAll(ruleIDs, step.RuleIDS) ||
			!includesAll(adrPaths, step.AdrPaths) ||
			!includesAll(decisionIDs, step.DecisionIDS) {
			return fail
		}
		for key, count := range counts(step.RequiredChecks) {
			if count > registered[key] {
				return fail
			}
		}
		if isEntry[step.ID] {
			if len(incoming[step.ID]) > 0 ||
				!includesAll(step.Inputs, contract.inputs) || !includesAll(contract.inputs, step.Inputs) {
				return fail
			}
		} else if len(incoming[step.ID]) == 0 {
			return fail
		}
	}

	// Steps in topological order from the entries, with how many of each registered check every permitted
	// path to each step has passed on its current change.
	remaining := make(map[string]int, len(workflow.Steps))
	for _, step := range workflow.Steps {
		remaining[step.ID] = len(incoming[step.ID])
	}
	ready := slices.Clone(entries)
	checked := map[string]map[string]int{}
	for index := 0; index < len(ready); index++ {
		step := steps[ready[index]]
		edges := incoming[step.ID]
		// Only artifacts explicitly handed over survive; canonical input cannot be minted by a step.
		for _, artifact := range step.Outputs {
			if canonicalInput(artifact) {
				return fail
			}
		}
		available := slices.Concat(step.Inputs, step.Outputs)
		passed := map[string]int{}
		if len(edges) > 0 && !slices.Contains(step.Outputs, changeCandidate) {
			for key, count := range registered {
				least := count
				for _, edge := range edges {
					carried := 0
					if slices.Contains(edge.Artifacts, changeCandidate) {
						carried = checked[edge.From][key]
					}
					least = min(least, carried)
				}
				passed[key] = least
			}
		}
		if len(step.RequiredChecks) > 0 {
			if step.Stage != runtime.RuntimeReviewEvidenceSessionProfileStageChange || !slices.Contains(available, changeCandidate) {
				return fail
			}
			for key, count := range counts(step.RequiredChecks) {
				passed[key] = min(registered[key], passed[key]+count)
			}
		}
		checked[step.ID] = passed
		if len(outgoing[step.ID]) == 0 {
			if !includesAll(available, stageContracts[step.Stage].outputs) {
				return fail
			}
			if step.Stage == runtime.RuntimeReviewEvidenceSessionProfileStageChange {
				for key, count := range registered {
					if passed[key] != count {
						return fail
					}
				}
			}
		}
		for _, edge := range outgoing[step.ID] {
			remaining[edge.To]--
			if remaining[edge.To] == 0 {
				ready = append(ready, edge.To)
			}
		}
	}
	// A cycle with an exit still permits endless iterations; retry must use the existing bounded controller.
	return invariant(len(checked) == len(steps), InvalidInput)
}

// WorkflowDispatch returns the next steps the profile's workflow permits for the stage after the observed
// prefix of completed steps, in handoff order; none once the observed path has reached a terminal step. Call
// it before each dispatch.
//
// The stage must have an entry (NotReady). Each observation must be of a step offered next (Conflict), name
// each artifact once (InvalidInput), hold the step's inputs and outputs, produce no other stage's candidate,
// have had every artifact its handoff carries, and carry exactly the step's required checks, all passed, or
// none when it requires none (NotReady). A change path that ends must hold the registered checks on its
// current change (NotReady). The current actor, conditional decision approval, basis, budget and stop
// admission remain the controller's; an artifact's presence grants no authority.
func WorkflowDispatch(profile WorkflowProfile, stage Stage, completed []WorkflowObservation) ([]WorkflowStep, error) {
	workflow, err := ValidateWorkflow(profile)
	if err != nil {
		return nil, err
	}
	entry := slices.IndexFunc(workflow.Entries, func(item runtime.WorkflowEntry) bool { return item.Stage == stage })
	if entry < 0 {
		return nil, NewError(NotReady)
	}
	steps := make(map[string]WorkflowStep, len(workflow.Steps))
	for _, step := range workflow.Steps {
		steps[step.ID] = step
	}
	next := []WorkflowStep{steps[workflow.Entries[entry].StepID]}
	var previous *WorkflowObservation
	registered := counts(profile.Checks)
	passed := map[string][]CheckResult{}
	for i := range completed {
		observed := &completed[i]
		at := slices.IndexFunc(next, func(item WorkflowStep) bool { return item.ID == observed.StepID })
		if at < 0 {
			return nil, NewError(Conflict)
		}
		step := next[at]
		if !unique(observed.Inputs) || !unique(observed.Outputs) {
			return nil, NewError(InvalidInput)
		}
		if !includesAll(observed.Inputs, step.Inputs) || !includesAll(observed.Outputs, step.Outputs) {
			return nil, NewError(NotReady)
		}
		for _, artifact := range observed.Outputs {
			if owner, ok := candidateStages[artifact]; ok && owner != stage {
				return nil, NewError(NotReady)
			}
		}
		if previous != nil {
			from := previous.StepID
			edge := workflow.Handoffs[slices.IndexFunc(workflow.Handoffs, func(item runtime.WorkflowHandoff) bool {
				return item.From == from && item.To == step.ID
			})]
			if !includesAll(slices.Concat(previous.Inputs, previous.Outputs), edge.Artifacts) {
				return nil, NewError(NotReady)
			}
			if !slices.Contains(edge.Artifacts, changeCandidate) {
				clear(passed)
			}
		}
		held := len(observed.Checks) == 0
		if len(step.RequiredChecks) > 0 {
			held = DevelopmentChecksPassed(step.RequiredChecks, observed.Checks)
		}
		if !held {
			return nil, NewError(NotReady)
		}
		if slices.Contains(observed.Outputs, changeCandidate) {
			clear(passed)
		}
		for _, check := range observed.Checks {
			key := CheckIdentity(check.Name, check.Command)
			results := append(passed[key], check)
			// Only the latest results of as many occurrences as the profile registers count.
			if limit, ok := registered[key]; ok && len(results) > limit {
				results = results[len(results)-limit:]
			}
			passed[key] = results
		}
		next = next[:0:0]
		for _, edge := range workflow.Handoffs {
			if edge.From == step.ID {
				next = append(next, steps[edge.To])
			}
		}
		// A bootstrap change (no registered check) completes on its observed path alone.
		if len(next) == 0 && stage == runtime.RuntimeReviewEvidenceSessionProfileStageChange {
			var results []CheckResult
			for _, values := range passed {
				results = append(results, values...)
			}
			if !ChangeChecksHeld(profile.Checks, results) {
				return nil, NewError(NotReady)
			}
		}
		previous = observed
	}
	return next, nil
}

// ValidateWorkflowExecution accepts completed only as an observed path that reached a terminal step of the
// stage's workflow with its actual checks (see WorkflowDispatch); a valid saved graph alone is insufficient.
// No observation at all is NotReady.
func ValidateWorkflowExecution(profile WorkflowProfile, stage Stage, completed []WorkflowObservation) error {
	if len(completed) == 0 {
		return NewError(NotReady)
	}
	next, err := WorkflowDispatch(profile, stage, completed)
	if err != nil {
		return err
	}
	return invariant(len(next) == 0, NotReady)
}
