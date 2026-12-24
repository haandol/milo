package domain

import (
	"encoding/json"
	"errors"
	"reflect"
	"slices"
	"testing"

	"github.com/haandol/milo/server/internal/contract/runtime"
)

var (
	fixtureChecks = []DevelopmentCheck{{Name: "test", Command: []string{"node", "--test"}}}
	fixtureStages = []Stage{
		runtime.RuntimeReviewEvidenceSessionProfileStageBaseline, runtime.RuntimeReviewEvidenceSessionProfileStageOntology, runtime.RuntimeReviewEvidenceSessionProfileStageAnalysis, runtime.RuntimeReviewEvidenceSessionProfileStageDecision, runtime.RuntimeReviewEvidenceSessionProfileStageChange,
	}
	defaultLimits = runtime.Limits{ActiveMS: 240 * 60 * 1000, Rounds: 20}
	changeOnly    = []Stage{runtime.RuntimeReviewEvidenceSessionProfileStageChange}
)

// deepCopy copies a value through its JSON form, as the TypeScript tests use structuredClone.
func deepCopy[T any](t *testing.T, value T) T {
	t.Helper()
	raw, err := json.Marshal(value)
	if err != nil {
		t.Fatal(err)
	}
	var copied T
	if err := json.Unmarshal(raw, &copied); err != nil {
		t.Fatal(err)
	}
	return copied
}

func profileOf(t *testing.T, stages []Stage, checks []DevelopmentCheck, workflow *WorkflowDefinition) WorkflowProfile {
	t.Helper()
	profile := WorkflowProfile{Stages: stages, Checks: checks, Limits: defaultLimits}
	if workflow != nil {
		raw, err := json.Marshal(workflow)
		if err != nil {
			t.Fatal(err)
		}
		profile.Workflow = raw
	}
	return profile
}

func forkedWorkflow(t *testing.T, checks []DevelopmentCheck, bothChecked bool) WorkflowDefinition {
	template := DefaultWorkflow(changeOnly, checks).Steps[0]
	prepare := deepCopy(t, template)
	prepare.ID = "prepare"
	prepare.Responsibility = "고정한 범위를 두 허용 작업 경로에 전달한다."
	prepare.Outputs = []string{"work_scope"}
	prepare.RequiredChecks = []DevelopmentCheck{}
	var branches []WorkflowStep
	for _, id := range []string{"checked", "alternative"} {
		branch := deepCopy(t, template)
		branch.ID = id
		branch.Inputs = with(template.Inputs, "work_scope")
		branch.Outputs = []string{"change_candidate", "change_scope"}
		branch.RequiredChecks = []DevelopmentCheck{}
		if id == "checked" || bothChecked {
			branch.RequiredChecks = deepCopy(t, checks)
		}
		branches = append(branches, branch)
	}
	finish := deepCopy(t, template)
	finish.ID = "finish"
	finish.Responsibility = "인계받은 같은 변경의 검사 결과와 범위 결과를 반환한다."
	finish.Inputs = with(template.Inputs, "change_candidate", "change_scope")
	finish.Outputs = []string{"development_check_results"}
	finish.RequiredChecks = []DevelopmentCheck{}
	handoffs := []runtime.WorkflowHandoff{}
	for _, branch := range branches {
		handoffs = append(handoffs,
			runtime.WorkflowHandoff{From: prepare.ID, To: branch.ID, Artifacts: slices.Clone(branch.Inputs)},
			runtime.WorkflowHandoff{From: branch.ID, To: finish.ID, Artifacts: slices.Clone(finish.Inputs)},
		)
	}
	return WorkflowDefinition{
		Entries:  []runtime.WorkflowEntry{{Stage: runtime.RuntimeReviewEvidenceSessionProfileStageChange, StepID: prepare.ID}},
		Steps:    slices.Concat([]WorkflowStep{prepare}, branches, []WorkflowStep{finish}),
		Handoffs: handoffs,
	}
}

func passedResults(checks []DevelopmentCheck) []CheckResult {
	results := []CheckResult{}
	for _, check := range checks {
		exit := int64(0)
		results = append(results, CheckResult{
			Name:       check.Name,
			Command:    slices.Clone(check.Command),
			Status:     runtime.ProbeReceiptBaseStatusPassed,
			ExitCode:   &exit,
			DurationMS: 1,
			Summary:    "Controller-observed test check",
		})
	}
	return results
}

func observedPath(workflow WorkflowDefinition) []WorkflowObservation {
	var observations []WorkflowObservation
	for _, id := range []string{"prepare", "checked", "finish"} {
		step := workflow.Steps[slices.IndexFunc(workflow.Steps, func(s WorkflowStep) bool { return s.ID == id })]
		observations = append(observations, WorkflowObservation{
			StepID:  id,
			Inputs:  slices.Clone(step.Inputs),
			Outputs: slices.Clone(step.Outputs),
			Checks:  passedResults(step.RequiredChecks),
		})
	}
	return observations
}

func ids(steps []WorkflowStep) []string {
	result := []string{}
	for _, step := range steps {
		result = append(result, step.ID)
	}
	return result
}

func TestDefaultWorkflowIsValidAndRequiresTheRegisteredChecks(t *testing.T) {
	workflow := DefaultWorkflow(fixtureStages, fixtureChecks)
	raw, err := json.Marshal(workflow)
	if err != nil {
		t.Fatal(err)
	}
	if err := runtime.Validate("workflow", raw); err != nil {
		t.Fatalf("the default workflow does not match the contract: %v", err)
	}
	validated, err := ValidateWorkflow(profileOf(t, fixtureStages, fixtureChecks, &workflow))
	if err != nil {
		t.Fatal(err)
	}
	if !reflect.DeepEqual(validated, workflow) {
		t.Fatalf("validated workflow = %+v, want %+v", validated, workflow)
	}
	change := workflow.Steps[slices.IndexFunc(workflow.Steps, func(s WorkflowStep) bool { return s.Stage == runtime.RuntimeReviewEvidenceSessionProfileStageChange })]
	if !reflect.DeepEqual(change.RequiredChecks, fixtureChecks) {
		t.Fatalf("change step requires %+v, want %+v", change.RequiredChecks, fixtureChecks)
	}
}

func TestAcceptsAnExplicitForkedWorkflowAsItIs(t *testing.T) {
	workflow := forkedWorkflow(t, fixtureChecks, true)
	validated, err := ValidateWorkflow(profileOf(t, changeOnly, fixtureChecks, &workflow))
	if err != nil {
		t.Fatal(err)
	}
	if !reflect.DeepEqual(validated, workflow) {
		t.Fatalf("validated workflow = %+v, want %+v", validated, workflow)
	}
}

func TestGeneratesTheWorkflowOfTheStagesAndChecksWhenTheProfileHasNone(t *testing.T) {
	checks := []DevelopmentCheck{{Name: "lint", Command: []string{"node", "lint.js"}}}
	validated, err := ValidateWorkflow(profileOf(t, fixtureStages, checks, nil))
	if err != nil {
		t.Fatal(err)
	}
	if want := DefaultWorkflow(fixtureStages, checks); !reflect.DeepEqual(validated, want) {
		t.Fatalf("generated workflow = %+v, want %+v", validated, want)
	}
}

func TestRejectsWorkflowContractViolations(t *testing.T) {
	type violation struct {
		name   string
		mutate func(*WorkflowDefinition)
	}
	violations := []violation{
		{"an empty explicit workflow", func(w *WorkflowDefinition) {
			w.Steps = []WorkflowStep{}
			w.Entries = []runtime.WorkflowEntry{}
		}},
		{"a missing purpose", func(w *WorkflowDefinition) { w.Steps[0].Purpose = " " }},
		{"a missing responsibility", func(w *WorkflowDefinition) { w.Steps[0].Responsibility = "" }},
		{"missing fixed source input", func(w *WorkflowDefinition) {
			w.Steps[0].Inputs = slices.DeleteFunc(w.Steps[0].Inputs, func(id string) bool { return id == "fixed_source" })
		}},
		{"missing change output", func(w *WorkflowDefinition) {
			w.Steps[0].Outputs = slices.DeleteFunc(w.Steps[0].Outputs, func(id string) bool { return id == "change_candidate" })
		}},
		{"forged approval input", func(w *WorkflowDefinition) {
			w.Steps[0].Outputs = append(w.Steps[0].Outputs, "decision_approvals")
		}},
		{"a candidate from another task kind", func(w *WorkflowDefinition) {
			w.Steps[0].Outputs = append(w.Steps[0].Outputs, "decision_candidate")
		}},
		{"a missing registered check", func(w *WorkflowDefinition) { w.Steps[0].RequiredChecks = []DevelopmentCheck{} }},
		{"a different command under the registered name", func(w *WorkflowDefinition) {
			w.Steps[0].RequiredChecks[0].Command = []string{"true"}
		}},
		{"an unregistered check", func(w *WorkflowDefinition) {
			w.Steps[0].RequiredChecks = append(w.Steps[0].RequiredChecks, DevelopmentCheck{Name: "claimed", Command: []string{"true"}})
		}},
		{"a dangling handoff", func(w *WorkflowDefinition) {
			w.Handoffs = append(w.Handoffs, runtime.WorkflowHandoff{From: "change", To: "missing", Artifacts: []string{"change_candidate"}})
		}},
		{"an undeclared context reference", func(w *WorkflowDefinition) { w.Steps[0].ContextIDS = []string{"unconfirmed-context"} }},
		{"an undeclared decision reference", func(w *WorkflowDefinition) { w.Steps[0].DecisionIDS = []string{"unreviewed-decision"} }},
		{"an undeclared contract reference", func(w *WorkflowDefinition) { w.Steps[0].AdrPaths = []string{"unconfirmed-contract.md"} }},
	}
	template := DefaultWorkflow(changeOnly, nil).Steps[0]
	for _, condition := range template.Preconditions {
		violations = append(violations, violation{"missing " + string(condition), func(w *WorkflowDefinition) {
			w.Steps[0].Preconditions = slices.DeleteFunc(w.Steps[0].Preconditions, func(entry runtime.WorkflowStepPrecondition) bool { return entry == condition })
		}})
	}
	for _, rule := range template.StopRules {
		violations = append(violations, violation{"missing stop on " + string(rule), func(w *WorkflowDefinition) {
			w.Steps[0].StopRules = slices.DeleteFunc(w.Steps[0].StopRules, func(entry runtime.WorkflowStepStopRule) bool { return entry == rule })
		}})
	}
	for _, v := range violations {
		t.Run(v.name, func(t *testing.T) {
			workflow := DefaultWorkflow(changeOnly, fixtureChecks)
			v.mutate(&workflow)
			if _, err := ValidateWorkflow(profileOf(t, changeOnly, fixtureChecks, &workflow)); err == nil {
				t.Fatal("the workflow was accepted")
			}
		})
	}
}

func TestRejectsAPermittedPathThatBreaksTheGraph(t *testing.T) {
	for _, violation := range []string{"unchecked branch", "missing handoff input", "cycle with an exit", "change after checks"} {
		t.Run(violation, func(t *testing.T) {
			workflow := forkedWorkflow(t, fixtureChecks, violation != "unchecked branch")
			switch violation {
			case "missing handoff input":
				workflow.Handoffs[0].Artifacts = []string{"work_scope"}
			case "cycle with an exit":
				branch := workflow.Steps[slices.IndexFunc(workflow.Steps, func(s WorkflowStep) bool { return s.ID == "checked" })]
				workflow.Handoffs = append(workflow.Handoffs, runtime.WorkflowHandoff{From: branch.ID, To: branch.ID, Artifacts: slices.Clone(branch.Inputs)})
			case "change after checks":
				last := &workflow.Steps[len(workflow.Steps)-1]
				last.Outputs = append(last.Outputs, "change_candidate")
			}
			if _, err := ValidateWorkflow(profileOf(t, changeOnly, fixtureChecks, &workflow)); err == nil {
				t.Fatal("the workflow was accepted")
			}
		})
	}
}

func TestRequiresEveryRegisteredCheckOccurrenceIncludingEqualNamesWithDifferentCommands(t *testing.T) {
	checks := []DevelopmentCheck{
		fixtureChecks[0],
		{Name: "test", Command: []string{"node", "--test", "integration.js"}},
		fixtureChecks[0],
	}
	workflow := DefaultWorkflow(changeOnly, checks)
	workflow.Steps[0].RequiredChecks = workflow.Steps[0].RequiredChecks[:len(workflow.Steps[0].RequiredChecks)-1]
	if _, err := ValidateWorkflow(profileOf(t, changeOnly, checks, &workflow)); err == nil {
		t.Fatal("a workflow missing one registered occurrence was accepted")
	}
	workflow = DefaultWorkflow(changeOnly, checks)
	validated, err := ValidateWorkflow(profileOf(t, changeOnly, checks, &workflow))
	if err != nil {
		t.Fatal(err)
	}
	if !reflect.DeepEqual(validated, workflow) {
		t.Fatalf("validated workflow = %+v, want %+v", validated, workflow)
	}
}

func TestRevalidatesAnExplicitWorkflowThatDropsTheRegisteredChecks(t *testing.T) {
	workflow := DefaultWorkflow(fixtureStages, fixtureChecks)
	change := slices.IndexFunc(workflow.Steps, func(s WorkflowStep) bool { return s.Stage == runtime.RuntimeReviewEvidenceSessionProfileStageChange })
	workflow.Steps[change].RequiredChecks = []DevelopmentCheck{}
	if _, err := ValidateWorkflow(profileOf(t, fixtureStages, fixtureChecks, &workflow)); err == nil {
		t.Fatal("the workflow was accepted")
	}
}

func TestAcceptsDeclaredModelSourceAndContractReferences(t *testing.T) {
	workflow := DefaultWorkflow(fixtureStages, fixtureChecks)
	workflow.References = &runtime.WorkflowReferences{
		Baseline:   runtime.WorkflowReferencesBaseline{ID: "baseline-1", Revision: 1, SourceSHA: "a1b2c3"},
		Ontology:   &runtime.WorkflowReferencesOntology{ID: "ontology-1", Revision: 2},
		ContextIDS: []string{"orders"},
		RuleIDS:    []string{"orders-read"},
		Adrs: []runtime.Evidence{
			{Path: "docs/adr/orders.md", Digest: "digest", Quote: "Only authorized users may read orders."},
		},
		Decisions: []runtime.WorkflowReferencesDecision{},
	}
	change := &workflow.Steps[slices.IndexFunc(workflow.Steps, func(s WorkflowStep) bool { return s.Stage == runtime.RuntimeReviewEvidenceSessionProfileStageChange })]
	change.AdrPaths = []string{"docs/adr/orders.md"}
	change.ContextIDS = []string{"orders"}
	change.RuleIDS = []string{"orders-read"}
	validated, err := ValidateWorkflow(profileOf(t, fixtureStages, fixtureChecks, &workflow))
	if err != nil {
		t.Fatal(err)
	}
	if !reflect.DeepEqual(validated.References, workflow.References) {
		t.Fatalf("references = %+v, want %+v", validated.References, workflow.References)
	}
}

func TestRejectsMalformedProfilesAsContractFailures(t *testing.T) {
	workflow := DefaultWorkflow(changeOnly, fixtureChecks)
	cases := map[string]WorkflowProfile{
		"an unknown stage":        profileOf(t, []Stage{"deploy"}, fixtureChecks, nil),
		"a check without command": profileOf(t, changeOnly, []DevelopmentCheck{{Name: "test", Command: []string{}}}, nil),
		"a null workflow":         {Stages: changeOnly, Checks: fixtureChecks, Limits: defaultLimits, Workflow: json.RawMessage("null")},
		"an unknown workflow key": {Stages: changeOnly, Checks: fixtureChecks, Limits: defaultLimits, Workflow: json.RawMessage(`{"entries":[],"steps":[],"handoffs":[],"extra":1}`)},
		"limits without rounds":   {Stages: changeOnly, Checks: fixtureChecks, Limits: runtime.Limits{ActiveMS: 1}},
	}
	absolute := deepCopy(t, workflow)
	absolute.Steps[0].AdrPaths = []string{"/etc/contract.md"}
	cases["an absolute contract path"] = profileOf(t, changeOnly, fixtureChecks, &absolute)
	for name, profile := range cases {
		t.Run(name, func(t *testing.T) {
			_, err := ValidateWorkflow(profile)
			if !errors.Is(err, ErrMalformedProfile) {
				t.Fatalf("error = %v, want a malformed profile", err)
			}
			var public *Error
			if errors.As(err, &public) {
				t.Fatalf("a malformed profile is a public failure %q", public.Code)
			}
		})
	}
	duplicated := profileOf(t, []Stage{runtime.RuntimeReviewEvidenceSessionProfileStageChange, runtime.RuntimeReviewEvidenceSessionProfileStageChange}, fixtureChecks, nil)
	if _, err := ValidateWorkflow(duplicated); Safe(err).Code != InvalidInput {
		t.Fatalf("duplicate stages: error = %v, want invalid_input", err)
	}
}

func TestOffersOnlyTheEntryAndDeclaredSuccessorsAndRequiresAnObservedTerminalPath(t *testing.T) {
	workflow := forkedWorkflow(t, fixtureChecks, true)
	reviewed := profileOf(t, changeOnly, fixtureChecks, &workflow)
	observations := observedPath(workflow)
	dispatch := func(completed []WorkflowObservation) []string {
		t.Helper()
		next, err := WorkflowDispatch(reviewed, runtime.RuntimeReviewEvidenceSessionProfileStageChange, completed)
		if err != nil {
			t.Fatal(err)
		}
		return ids(next)
	}
	if got := dispatch(nil); !slices.Equal(got, []string{"prepare"}) {
		t.Fatalf("first dispatch = %v", got)
	}
	if got := dispatch(observations[:1]); !slices.Equal(got, []string{"checked", "alternative"}) {
		t.Fatalf("dispatch after prepare = %v", got)
	}
	if got := dispatch(observations[:2]); !slices.Equal(got, []string{"finish"}) {
		t.Fatalf("dispatch after checked = %v", got)
	}
	if err := ValidateWorkflowExecution(reviewed, runtime.RuntimeReviewEvidenceSessionProfileStageChange, nil); err == nil {
		t.Fatal("an execution without observations was accepted")
	}
	if err := ValidateWorkflowExecution(reviewed, runtime.RuntimeReviewEvidenceSessionProfileStageChange, observations[:2]); err == nil {
		t.Fatal("an execution that did not reach a terminal step was accepted")
	}
	if got := dispatch(observations); len(got) != 0 {
		t.Fatalf("dispatch after the terminal step = %v", got)
	}
	if err := ValidateWorkflowExecution(reviewed, runtime.RuntimeReviewEvidenceSessionProfileStageChange, observations); err != nil {
		t.Fatal(err)
	}
	if _, err := WorkflowDispatch(reviewed, runtime.RuntimeReviewEvidenceSessionProfileStageBaseline, nil); err == nil {
		t.Fatal("a stage without an entry was dispatched")
	}
}

func TestRefusesDispatchAndCompletionAfterAWrongObservation(t *testing.T) {
	failures := []string{
		"skipped entry",
		"undeclared transition",
		"repeated step",
		"missing input",
		"missing output",
		"missing check",
		"failed check",
		"unknown check",
		"different command",
		"another change after checks",
	}
	for _, failure := range failures {
		t.Run(failure, func(t *testing.T) {
			workflow := forkedWorkflow(t, fixtureChecks, true)
			reviewed := profileOf(t, changeOnly, fixtureChecks, &workflow)
			observations := observedPath(workflow)
			switch failure {
			case "skipped entry":
				observations = observations[1:]
			case "undeclared transition":
				observations = []WorkflowObservation{observations[0], observations[2]}
			case "repeated step":
				observations = slices.Insert(observations, 2, deepCopy(t, observations[1]))
			case "missing input":
				observations[1].Inputs = slices.DeleteFunc(observations[1].Inputs, func(id string) bool { return id == "work_scope" })
			case "missing output":
				observations[0].Outputs = []string{}
			case "missing check":
				observations[1].Checks = []CheckResult{}
			case "failed check":
				for i := range observations[1].Checks {
					exit := int64(1)
					observations[1].Checks[i].Status = runtime.ProbeReceiptBaseStatusFailed
					observations[1].Checks[i].ExitCode = &exit
				}
			case "unknown check":
				for i := range observations[1].Checks {
					observations[1].Checks[i].Status = runtime.ProbeReceiptBaseStatusUnknown
					observations[1].Checks[i].ExitCode = nil
				}
			case "different command":
				for i := range observations[1].Checks {
					observations[1].Checks[i].Command = []string{"true"}
				}
			case "another change after checks":
				observations[2].Outputs = append(observations[2].Outputs, "change_candidate")
			}
			if _, err := WorkflowDispatch(reviewed, runtime.RuntimeReviewEvidenceSessionProfileStageChange, observations); err == nil {
				t.Fatal("dispatch continued")
			}
			if err := ValidateWorkflowExecution(reviewed, runtime.RuntimeReviewEvidenceSessionProfileStageChange, observations); err == nil {
				t.Fatal("the execution was accepted")
			}
		})
	}
}

func TestCompletesBootstrapChangeWorkOnItsObservedPathWhenNoCheckIsRegistered(t *testing.T) {
	workflow := DefaultWorkflow(fixtureStages, nil)
	reviewed := profileOf(t, fixtureStages, []DevelopmentCheck{}, &workflow)
	next, err := WorkflowDispatch(reviewed, runtime.RuntimeReviewEvidenceSessionProfileStageChange, nil)
	if err != nil {
		t.Fatal(err)
	}
	step := next[0]
	observed := WorkflowObservation{StepID: step.ID, Inputs: step.Inputs, Outputs: step.Outputs, Checks: []CheckResult{}}
	if err := ValidateWorkflowExecution(reviewed, runtime.RuntimeReviewEvidenceSessionProfileStageChange, []WorkflowObservation{observed}); err != nil {
		t.Fatal(err)
	}
	unregistered := observed
	exit := int64(0)
	unregistered.Checks = []CheckResult{{
		Name: "unregistered", Command: []string{"true"}, Status: runtime.ProbeReceiptBaseStatusPassed, ExitCode: &exit, DurationMS: 1,
	}}
	if err := ValidateWorkflowExecution(reviewed, runtime.RuntimeReviewEvidenceSessionProfileStageChange, []WorkflowObservation{unregistered}); err == nil {
		t.Fatal("an unregistered check result was accepted")
	}
	if err := ValidateWorkflowExecution(reviewed, runtime.RuntimeReviewEvidenceSessionProfileStageChange, nil); err == nil {
		t.Fatal("an execution without observations was accepted")
	}
}
