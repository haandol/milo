package runner

import (
	"context"
	"os"
	"path/filepath"
	"slices"
	"sort"
	"strings"
	"sync"
	"testing"
	"time"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/runtime/process"
	"github.com/haandol/milo/server/internal/runtime/sandbox"
	"github.com/haandol/milo/server/internal/runtime/workflowartifacts"
)

const workflowSHA = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"

// writerAndChecker is a reviewed workflow whose writer hands its change to a read-only checker that runs the
// registered checks.
func writerAndChecker(t *testing.T, checks []contract.Check) *contract.Workflow {
	t.Helper()
	template := domain.DefaultWorkflow([]domain.Stage{changeKind}, checks).Steps[0]
	writer := decode[contract.WorkflowStep](t, template)
	writer.ID = "writer"
	writer.Purpose = "Write the requested answer and hand over its observed change."
	writer.Responsibility = "Deliver the changed answer and a public implementation note."
	writer.Outputs = []string{"change_candidate", "change_scope", "writer_note"}
	writer.RequiredChecks = []contract.Check{}
	checker := decode[contract.WorkflowStep](t, template)
	checker.ID = "checker"
	checker.Purpose = "Inspect the handed-over answer and run its registered checks."
	checker.Responsibility = "Verify the same source without changing it."
	checker.Inputs = append(slices.Clone(template.Inputs), writer.Outputs...)
	checker.Outputs = []string{"development_check_results"}
	return &contract.Workflow{
		Entries:  []contract.WorkflowEntry{{Stage: changeKind, StepID: writer.ID}},
		Steps:    []contract.WorkflowStep{writer, checker},
		Handoffs: []contract.WorkflowHandoff{{From: writer.ID, To: checker.ID, Artifacts: slices.Clone(checker.Inputs)}},
	}
}

func answerCheck(node string) contract.Check {
	return contract.Check{Name: "actual answer", Command: []string{node, "-e", `if(require("node:fs").readFileSync("answer.txt","utf8")!=="after")process.exit(1)`}}
}

var answerEvidence = map[string]any{"path": "answer.txt", "digest": digest("before"), "quote": "before"}

func publicCandidate(kind string) map[string]any {
	switch kind {
	case "review":
		return map[string]any{"kind": kind, "assessment": map[string]any{
			"summary": "Review fixture", "findings": []any{},
			"impacts": map[string]any{
				"ontology": map[string]any{"status": "unknown", "reason": "No adopted model in this fixture."},
				"workflow": map[string]any{"status": "unknown", "reason": "No review input in this fixture."},
			},
			"proposals": []any{}, "uncertainties": []any{"Review input is required."},
		}}
	case "baseline":
		return map[string]any{"kind": kind, "summary": "Reviewed the fixed answer.",
			"coverage": []any{map[string]any{"path": "answer.txt", "status": "analyzed", "reason": "Read the tracked text."}},
			"changes":  []any{}, "conflicts": []any{}, "toolVersion": "untrusted-model-version"}
	case "ontology":
		return map[string]any{"kind": kind, "turtle": `@prefix ex: <https://example.test/> . ex:answer ex:name "Answer" .`,
			"concepts": []any{}, "relations": []any{}, "uncertainties": []any{"Fixture validator replaces the ontology tool."},
			"toolVersion": "untrusted-model-version"}
	case "analysis":
		return map[string]any{"kind": kind, "analysis": map[string]any{
			"kind": "clarification", "summary": "The answer is before; the intended rule needs clarification.",
			"affectedPaths": []any{"answer.txt"}, "checkCandidates": []any{"Read the answer after implementation."},
			"evidence": []any{answerEvidence}, "importance": "unknown", "uncertainties": []any{"Business meaning needs confirmation."},
			"contractChanges": false,
		}}
	case "decision":
		return map[string]any{"kind": kind, "title": "Reviewed answer behavior", "body": "Preserve the fixed request for review.",
			"verification": []any{"Read the answer."}, "prerequisites": []any{},
			"scope": map[string]any{
				"contextIds": []any{"answer"}, "ruleIds": []any{"answer-rule"}, "handoffIds": []any{}, "scenarioIds": []any{"read-answer"},
				"owner": map[string]any{"path": "docs/adr/answer/0001-answer.md", "question": "Which answer is returned?",
					"boundary": "Answer behavior", "mode": "new", "rationale": "This runtime fixture has no existing owner.", "branchOf": nil},
			},
			"adoptionPrerequisites": []any{}}
	}
	return changeAnswer("Updated the answer.")
}

func workflowInput(t *testing.T, kind string, checks []contract.Check) contract.RuntimeWorkInput {
	t.Helper()
	baseline := any("baseline")
	if kind == "baseline" {
		baseline = nil
	}
	profile := merge(entity("profile"), map[string]any{
		"name": "Reviewed workflow", "checks": checks, "requiredCi": []any{}, "limits": map[string]any{"activeMs": 5_000, "rounds": 3},
		"stages": []any{kind}, "harnessInstructions": "Preserve approved contracts.", "extensions": []any{}, "compatible": true,
		"validated": true, "parentId": nil, "workflow": domain.DefaultWorkflow([]domain.Stage{domain.Stage(kind)}, checks),
	})
	return decode[contract.RuntimeWorkInput](t, map[string]any{
		"run": merge(entity("work"), map[string]any{
			"kind": kind, "requestId": nil, "logicalKey": "native-workflow-fixture", "actorId": "actor", "originalActorId": "actor",
			"resumedBy": []any{}, "status": "running", "stage": kind, "reason": nil, "sourceSha": workflowSHA, "baselineId": baseline,
			"ontologyId": nil, "profile": profile, "decisionIds": []any{}, "decisionRevisions": []any{}, "basis": "fixed-basis",
			"activeMs": 100, "rounds": 1, "activeSince": 1, "cancelRequested": false, "predecessorId": nil, "changes": []any{},
			"checks": []any{}, "attempts": []any{}, "model": nil, "toolVersion": nil, "usage": nil, "resultId": nil,
		}),
		"remainingMs": 5_000,
		"project": merge(entity("project"), map[string]any{
			"name": "Native workflow fixture", "status": "active", "profileId": "profile", "baselineId": baseline,
			"ontologyEnabled": kind == "ontology", "authorityEpoch": 1,
		}),
		"snapshot":        map[string]any{"sha": workflowSHA, "complete": true, "files": []any{snapshotFile("answer.txt", "before")}},
		"request":         map[string]any{"title": "Update answer", "body": "Change before to after."},
		"analysis":        nil,
		"decisions":       []any{},
		"ontology":        nil,
		"previousFailure": nil,
	})
}

// stepCall is one model invocation of a workflow harness: a one-shot read-only call or one turn of the
// modifying app-server session, with the dispatched step context its prompt carried (nil without one).
type stepCall struct {
	workspace string
	input     string
	readOnly  bool
	timeout   time.Duration
	context   map[string]any
	fixed     map[string]any
}

type stepAction func(call stepCall) any

type workflowHarness struct {
	*harness
	work   *contract.RuntimeWorkInput
	mu     sync.Mutex
	calls  []stepCall
	events []string
}

func (f *workflowHarness) event(name string) {
	f.mu.Lock()
	f.events = append(f.events, name)
	f.mu.Unlock()
}

func (f *workflowHarness) recorded() []string {
	f.mu.Lock()
	defer f.mu.Unlock()
	return slices.Clone(f.events)
}

func newWorkflowHarness(t *testing.T, work *contract.RuntimeWorkInput, actions []stepAction, workspaceCache string) *workflowHarness {
	t.Helper()
	f := &workflowHarness{harness: newHarness(t, harnessOptions{workspaceCache: workspaceCache}), work: work}
	f.runner.opts.Readiness.ModelConfigured = false
	model := func(workspace, input string, readOnly bool, timeout time.Duration) any {
		var stepContext, fixed map[string]any
		if marked := after(input, "Dispatched workflow step and delivered artifacts (data):\n"); marked != "" {
			raw, context, _ := strings.Cut(marked, "\n\nFixed context (data):\n")
			stepContext = parsed(t, raw).(map[string]any)
			fixed = parsed(t, context).(map[string]any)
		}
		name := "legacy"
		if stepContext != nil {
			name = stepContext["step"].(map[string]any)["id"].(string)
		}
		f.event("model:" + name)
		call := stepCall{workspace: workspace, input: input, readOnly: readOnly, timeout: timeout, context: stepContext, fixed: fixed}
		f.mu.Lock()
		index := len(f.calls)
		f.calls = append(f.calls, call)
		f.mu.Unlock()
		if index >= len(actions) {
			t.Errorf("unexpected successor invocation %d", index+1)
			return "not an answer"
		}
		return actions[index](call)
	}
	f.iso.sessionFn = inProcessAppServer(func(call inProcessTurn) (inProcessAnswer, error) {
		return inProcessAnswer{answer: model(call.workspace, call.text, false, call.timeout), usage: usage(3, 5), reasoning: "private-reasoning-marker"}, nil
	})
	f.iso.codexFn = func(_ context.Context, call codexCall) (process.Result, error) {
		response := model(call.workspace, call.opts.Input, call.opts.ReadOnly, call.opts.Timeout)
		result := oneShot(t, response, 3, 5)
		result.Stdout = text(t, map[string]any{"type": "item.completed", "item": map[string]any{"type": "reasoning", "text": "private-reasoning-marker"}}) + "\n" + result.Stdout
		return result, nil
	}
	f.iso.commandFn = func(ctx context.Context, call commandCall) (process.Result, error) {
		f.iso.record(call)
		if len(call.argv) > 1 && call.argv[1] == "/run/milo/ontology-check.mjs" {
			f.event("ontology-validator")
			return completed(`{"valid":true}`), nil
		}
		name := "unregistered"
		for _, check := range f.work.Run.Profile.Checks {
			if slices.Equal(check.Command, call.argv) {
				name = check.Name
				break
			}
		}
		f.event("check:" + name)
		return f.iso.host(ctx, call)
	}
	return f
}

func (f *workflowHarness) result(ctx context.Context) *contract.RuntimeWorkResult {
	f.t.Helper()
	result, err := f.run(ctx, contract.RuntimeInput{Kind: contract.Perform, Work: f.work})
	return workResult(f.t, result, err)
}

func (f *workflowHarness) profile(t *testing.T) domain.WorkflowProfile {
	judged, err := workflowProfile(f.work.Run.Profile)
	if err != nil {
		t.Fatal(err)
	}
	return judged
}

func (f *workflowHarness) validates(t *testing.T, result *contract.RuntimeWorkResult) bool {
	return domain.ValidateWorkflowExecution(f.profile(t), f.work.Run.Kind, result.WorkflowObservations) == nil
}

func writeAnswer(t *testing.T) stepAction {
	return func(call stepCall) any {
		write(t, filepath.Join(call.workspace, "answer.txt"), "after")
		return map[string]any{"candidate": publicCandidate("change"), "artifacts": []any{map[string]any{"id": "writer_note", "summary": "answer.txt now contains after."}}}
	}
}

func checkOnly(stepCall) any { return map[string]any{"candidate": nil, "artifacts": []any{}} }

func artifactsOf(call stepCall) map[string]map[string]any {
	out := map[string]map[string]any{}
	for _, item := range call.context["artifacts"].([]any) {
		artifact := item.(map[string]any)
		out[artifact["id"].(string)] = artifact
	}
	return out
}

// heldValue is the value of an artifact the prompt names by the fields of its fixed context instead of
// repeating: the canonical artifact of the fixed input, once those fields are seen to hold what it says.
func heldValue(t *testing.T, work *contract.RuntimeWorkInput, call stepCall, artifact map[string]any) any {
	t.Helper()
	fixed, err := workflowartifacts.FixedArtifacts(work)
	if err != nil {
		t.Fatal(err)
	}
	id := artifact["id"].(string)
	value := tree(t, fixed[id].Value)
	held := []any{}
	for _, name := range artifact["contextFields"].([]any) {
		held = append(held, call.fixed[name.(string)])
	}
	if id != "fixed_source" {
		equal(t, id+" in the fixed context", held, []any{value})
		return value
	}
	paths, notes := []any{}, []any{}
	for _, item := range value.(map[string]any)["files"].([]any) {
		file := item.(map[string]any)
		paths = append(paths, file["path"])
		if file["kind"] != "text" || file["reason"] != nil {
			notes = append(notes, map[string]any{"path": file["path"], "kind": file["kind"], "reason": file["reason"]})
		}
	}
	equal(t, "fixed_source in the fixed context", held, []any{value.(map[string]any)["sha"], paths, notes})
	return value
}

func TestCompletesTheDefaultWorkflowWithObservedCandidateArtifacts(t *testing.T) {
	for _, kind := range []string{"baseline", "ontology", "analysis", "decision", "change"} {
		t.Run(kind, func(t *testing.T) {
			node := nodePath(t)
			work := workflowInput(t, kind, []contract.Check{answerCheck(node)})
			f := newWorkflowHarness(t, &work, []stepAction{func(call stepCall) any {
				if kind == "change" {
					write(t, filepath.Join(call.workspace, "answer.txt"), "after")
				}
				return map[string]any{"candidate": publicCandidate(kind), "artifacts": []any{}}
			}}, "")
			result := f.result(nil)
			absent(t, result, "interrupted")
			if string(result.Candidate.Kind) != kind || len(result.WorkflowObservations) != 1 || !f.validates(t, result) {
				t.Fatalf("result = %s", text(t, result))
			}
			observed := result.WorkflowObservations[0]
			step := work.Run.Profile.Workflow.Steps[0]
			equal(t, "inputs", observed.Inputs, step.Inputs)
			for _, output := range step.Outputs {
				if !slices.Contains(observed.Outputs, output) {
					t.Fatalf("output %s missing from %v", output, observed.Outputs)
				}
			}
			bindings := []any{}
			for _, item := range f.calls[0].context["artifacts"].([]any) {
				artifact := item.(map[string]any)
				bindings = append(bindings, map[string]any{"id": artifact["id"], "digest": artifact["digest"]})
				value, delivered := artifact["value"]
				if !delivered {
					value = heldValue(t, &work, f.calls[0], artifact)
				}
				if artifact["digest"] != fingerprint(t, value) {
					t.Fatalf("artifact %s digest", artifact["id"])
				}
			}
			equal(t, "input artifacts", observed.InputArtifacts, bindings)
			if f.calls[0].readOnly != (kind != "change") {
				t.Fatalf("read-only = %v", f.calls[0].readOnly)
			}
			switch kind {
			case "change":
				matches(t, "candidate", result.Candidate, map[string]any{
					"changes": []any{map[string]any{"path": "answer.txt", "content": "after"}},
					"checks":  []any{map[string]any{"name": "actual answer", "status": "passed", "exitCode": 0}},
				})
				if len(f.iso.commands()) != 1 {
					t.Fatalf("commands = %d", len(f.iso.commands()))
				}
			case "ontology":
				equal(t, "events", f.recorded(), []string{"model:ontology", "ontology-validator"})
				matches(t, "candidate", result.Candidate, map[string]any{"toolVersion": toolVersion})
			default:
				if len(f.iso.commands()) != 0 {
					t.Fatal("a command ran")
				}
			}
			// A modifying round reports its app-server thread totals and turns; one-shot stages do not.
			want := map[string]any{"inputTokens": 3, "outputTokens": 5}
			if kind == "change" {
				want = map[string]any{"inputTokens": 3, "outputTokens": 5, "totalTokens": 8, "turns": 1}
			}
			equal(t, "usage", result.Usage, want)
			notContains(t, "result", text(t, result), "private-reasoning-marker")
			if f.started != 1 {
				t.Fatalf("started %d times", f.started)
			}
			equal(t, "root", entries(t, f.root), []string{})
		})
	}
}

func TestDeliversWriterValuesAndHashesToTheReadOnlySuccessorBeforeRunningItsChecks(t *testing.T) {
	node := nodePath(t)
	work := workflowInput(t, "change", []contract.Check{answerCheck(node)})
	workflow := writerAndChecker(t, work.Run.Profile.Checks)
	work.Run.Profile.Workflow = workflow
	frozen := text(t, work)
	f := newWorkflowHarness(t, &work, []stepAction{writeAnswer(t), func(call stepCall) any {
		if got := read(t, filepath.Join(call.workspace, "answer.txt")); got != "after" {
			t.Errorf("answer = %q", got)
		}
		artifacts := artifactsOf(call)
		matches(t, "change candidate", artifacts["change_candidate"]["value"], map[string]any{
			"kind": "change", "changes": []any{map[string]any{"path": "answer.txt", "content": "after"}}, "checks": []any{},
		})
		equal(t, "writer note", artifacts["writer_note"]["value"], map[string]any{"summary": "answer.txt now contains after."})
		equal(t, "step", call.context["step"], workflow.Steps[1])
		equal(t, "handoffs", call.context["handoffs"], workflow.Handoffs)
		if !call.readOnly {
			t.Error("the checker may write")
		}
		return checkOnly(call)
	}}, "")
	result := f.result(nil)
	absent(t, result, "interrupted")
	equal(t, "events", f.recorded(), []string{"model:writer", "model:checker", "check:actual answer"})
	if f.calls[0].workspace != f.calls[1].workspace {
		t.Fatal("the steps worked in different workspaces")
	}
	writer, checker := result.WorkflowObservations[0], result.WorkflowObservations[1]
	for _, binding := range writer.OutputArtifacts {
		if !slices.Contains(checker.InputArtifacts, contract.RuntimeWorkflowObservationInputArtifact(binding)) {
			t.Fatalf("binding %v not delivered", binding)
		}
	}
	equal(t, "writer checks", writer.Checks, []any{})
	matches(t, "checker checks", checker.Checks, []any{map[string]any{"name": "actual answer", "status": "passed"}})
	if *writer.SourceDigest != *checker.SourceDigest {
		t.Fatal("the source digests differ")
	}
	matches(t, "candidate", result.Candidate, map[string]any{"checks": checker.Checks})
	if !f.validates(t, result) {
		t.Fatal("the execution does not validate")
	}
	if text(t, work) != frozen {
		t.Fatal("the work input changed")
	}
	equal(t, "root", entries(t, f.root), []string{})
}

func TestStopsBeforeChecksOrASuccessorWhenADeclaredOutputIsMissing(t *testing.T) {
	for _, missing := range []string{"candidate", "public handoff"} {
		t.Run(missing, func(t *testing.T) {
			node := nodePath(t)
			work := workflowInput(t, "change", []contract.Check{answerCheck(node)})
			work.Run.Profile.Workflow = writerAndChecker(t, work.Run.Profile.Checks)
			f := newWorkflowHarness(t, &work, []stepAction{func(call stepCall) any {
				write(t, filepath.Join(call.workspace, "answer.txt"), "after")
				if missing == "candidate" {
					return map[string]any{"candidate": nil, "artifacts": []any{map[string]any{"id": "writer_note", "summary": "Partial work."}}}
				}
				return map[string]any{"candidate": publicCandidate("change"), "artifacts": []any{}}
			}, checkOnly}, "")
			result := f.result(nil)
			matches(t, "result", result, map[string]any{
				"interrupted": true,
				"candidate":   map[string]any{"changes": []any{map[string]any{"path": "answer.txt", "content": "after"}}, "checks": []any{}},
			})
			if len(f.calls) != 1 || len(f.iso.commands()) != 0 {
				t.Fatalf("calls %d, commands %d", len(f.calls), len(f.iso.commands()))
			}
			gone := "writer_note"
			if missing == "candidate" {
				gone = "change_candidate"
			}
			if slices.Contains(result.WorkflowObservations[0].Outputs, gone) {
				t.Fatalf("outputs = %v", result.WorkflowObservations[0].Outputs)
			}
			if f.validates(t, result) {
				t.Fatal("an incomplete execution validates")
			}
			equal(t, "root", entries(t, f.root), []string{})
		})
	}
}

func TestRejectsAReadOnlySuccessorMutationAndPreservesThePreviousCandidateTree(t *testing.T) {
	for _, mutation := range []string{"rewrite", "addition"} {
		t.Run(mutation, func(t *testing.T) {
			node := nodePath(t)
			work := workflowInput(t, "change", []contract.Check{answerCheck(node)})
			work.Run.Profile.Workflow = writerAndChecker(t, work.Run.Profile.Checks)
			f := newWorkflowHarness(t, &work, []stepAction{writeAnswer(t), func(call stepCall) any {
				if !call.readOnly {
					t.Error("the checker may write")
				}
				name := "intruder.txt"
				if mutation == "rewrite" {
					name = "answer.txt"
				}
				write(t, filepath.Join(call.workspace, name), "unauthorized")
				return checkOnly(call)
			}}, "")
			result := f.result(nil)
			matches(t, "result", result, map[string]any{
				"interrupted": true,
				"candidate":   map[string]any{"changes": []any{map[string]any{"path": "answer.txt", "content": "after"}}, "checks": []any{}},
			})
			if len(f.iso.commands()) != 0 {
				t.Fatal("a check ran")
			}
			notContains(t, "result", text(t, result), "unauthorized")
			equal(t, "checker outputs", result.WorkflowObservations[1].Outputs, []string{})
			equal(t, "root", entries(t, f.root), []string{})
		})
	}
}

func TestRunsOnlyEachRegisteredSubsetAndRetainsBothResultsForTheSameFinalSource(t *testing.T) {
	node := nodePath(t)
	build := contract.Check{Name: "build artifact", Command: []string{node, "-e", `require("node:fs").writeFileSync("build.txt","generated")`}}
	work := workflowInput(t, "change", []contract.Check{build, answerCheck(node)})
	workflow := writerAndChecker(t, work.Run.Profile.Checks)
	first := &workflow.Steps[1]
	first.ID = "build-check"
	first.RequiredChecks = []contract.Check{build}
	second := decode[contract.WorkflowStep](t, *first)
	second.ID = "answer-check"
	second.Inputs = append(slices.Clone(first.Inputs), "development_check_results")
	second.RequiredChecks = []contract.Check{answerCheck(node)}
	workflow.Steps = append(workflow.Steps, second)
	workflow.Handoffs[0].To = "build-check"
	workflow.Handoffs = append(workflow.Handoffs, contract.WorkflowHandoff{From: "build-check", To: second.ID, Artifacts: slices.Clone(second.Inputs)})
	work.Run.Profile.Workflow = workflow
	f := newWorkflowHarness(t, &work, []stepAction{writeAnswer(t), checkOnly, checkOnly}, "")
	result := f.result(nil)
	absent(t, result, "interrupted")
	equal(t, "events", f.recorded(), []string{"model:writer", "model:build-check", "check:build artifact", "model:answer-check", "check:actual answer"})
	matches(t, "candidate", result.Candidate, map[string]any{
		"changes": []any{map[string]any{"path": "answer.txt", "content": "after"}},
		"checks":  []any{map[string]any{"name": "build artifact", "status": "passed"}, map[string]any{"name": "actual answer", "status": "passed"}},
	})
	paths := []string{}
	for _, change := range result.Candidate.Changes {
		paths = append(paths, change.Path)
	}
	equal(t, "paths", paths, []string{"answer.txt"})
	counts, digests := []int{}, map[string]bool{}
	for _, step := range result.WorkflowObservations {
		counts = append(counts, len(step.Checks))
		digests[*step.SourceDigest] = true
	}
	equal(t, "check counts", counts, []int{0, 1, 1})
	if len(digests) != 1 || !f.validates(t, result) {
		t.Fatalf("digests %d", len(digests))
	}
}

func TestRejectsAPrematureCheckGraphThatWritesAgainWithoutCheckingTheNewCandidate(t *testing.T) {
	node := nodePath(t)
	work := workflowInput(t, "change", []contract.Check{answerCheck(node)})
	first := work.Run.Profile.Workflow.Steps[0]
	second := decode[contract.WorkflowStep](t, first)
	second.ID = "unchecked-writer"
	second.Inputs = append(slices.Clone(first.Inputs), first.Outputs...)
	second.RequiredChecks = []contract.Check{}
	work.Run.Profile.Workflow.Steps = append(work.Run.Profile.Workflow.Steps, second)
	work.Run.Profile.Workflow.Handoffs = append(work.Run.Profile.Workflow.Handoffs, contract.WorkflowHandoff{From: first.ID, To: second.ID, Artifacts: slices.Clone(second.Inputs)})
	f := newWorkflowHarness(t, &work, []stepAction{writeAnswer(t), writeAnswer(t)}, "")
	result := f.result(nil)
	matches(t, "result", result, map[string]any{
		"interrupted": true, "candidate": map[string]any{"changes": []any{}, "checks": []any{}}, "workflowObservations": []any{},
	})
	if len(f.calls) != 0 || len(f.iso.commands()) != 0 {
		t.Fatalf("calls %d, commands %d", len(f.calls), len(f.iso.commands()))
	}
	equal(t, "root", entries(t, f.root), []string{})
}

func TestRechecksAfterAnotherWriterAndReturnsOnlyChecksBelongingToTheFinalSource(t *testing.T) {
	node := nodePath(t)
	check := contract.Check{Name: "answer version", Command: []string{node, "-e", `if(!["after","after again"].includes(require("node:fs").readFileSync("answer.txt","utf8")))process.exit(1)`}}
	work := workflowInput(t, "change", []contract.Check{check})
	first := work.Run.Profile.Workflow.Steps[0]
	second := decode[contract.WorkflowStep](t, first)
	second.ID = "final-writer"
	second.Inputs = append(slices.Clone(first.Inputs), first.Outputs...)
	work.Run.Profile.Workflow.Steps = append(work.Run.Profile.Workflow.Steps, second)
	work.Run.Profile.Workflow.Handoffs = append(work.Run.Profile.Workflow.Handoffs, contract.WorkflowHandoff{From: first.ID, To: second.ID, Artifacts: slices.Clone(second.Inputs)})
	actions := []stepAction{}
	for _, answer := range []string{"after", "after again"} {
		actions = append(actions, func(call stepCall) any {
			write(t, filepath.Join(call.workspace, "answer.txt"), answer)
			return map[string]any{"candidate": publicCandidate("change"), "artifacts": []any{}}
		})
	}
	f := newWorkflowHarness(t, &work, actions, "")
	result := f.result(nil)
	absent(t, result, "interrupted")
	equal(t, "events", f.recorded(), []string{"model:change", "check:answer version", "model:final-writer", "check:answer version"})
	if *result.WorkflowObservations[0].SourceDigest == *result.WorkflowObservations[1].SourceDigest {
		t.Fatal("both writers observed the same source")
	}
	matches(t, "candidate", result.Candidate, map[string]any{
		"changes": []any{map[string]any{"path": "answer.txt", "content": "after again"}},
		"checks":  result.WorkflowObservations[1].Checks,
	})
	if !f.validates(t, result) {
		t.Fatal("the execution does not validate")
	}
}

func TestIgnoresForgedChangeAndCheckClaimsAndRecordsTheActualRegisteredFailure(t *testing.T) {
	node := nodePath(t)
	check := contract.Check{Name: "registered failure", Command: []string{node, "-e", `process.stderr.write(["raw","check","marker"].join("-"));process.exit(7)`}}
	work := workflowInput(t, "change", []contract.Check{check})
	// One turn: a failing check would otherwise continue the thread with its evidence.
	work.Run.Execution = &contract.RuntimeWorkInputRunExecution{StallMS: 300_000, ReadTimeoutMS: 5_000, MaxTurns: 1}
	f := newWorkflowHarness(t, &work, []stepAction{func(call stepCall) any {
		write(t, filepath.Join(call.workspace, "answer.txt"), "after")
		return map[string]any{"candidate": map[string]any{
			"kind": "change", "summary": "Public candidate.", "scopeChanged": false,
			"changes": []any{map[string]any{"path": "invented.txt", "content": "never observed", "encoding": "utf8"}},
			"checks": []any{map[string]any{"name": check.Name, "command": check.Command, "status": "passed", "exitCode": 0,
				"durationMs": 0, "summary": "model-pass-marker"}},
		}, "artifacts": []any{}}
	}}, "")
	result := f.result(nil)
	matches(t, "candidate", result.Candidate, map[string]any{
		"changes": []any{map[string]any{"path": "answer.txt", "content": "after"}},
		"checks":  []any{map[string]any{"name": check.Name, "command": check.Command, "status": "failed", "exitCode": 7}},
	})
	if len(f.iso.commands()) != 1 {
		t.Fatalf("commands = %d", len(f.iso.commands()))
	}
	matches(t, "observed checks", result.WorkflowObservations[0].Checks, []any{map[string]any{"status": "failed", "exitCode": 7}})
	absent(t, result, "interrupted")
	notContains(t, "result", text(t, result), "invented.txt", "model-pass-marker", "raw-check-marker", "private-reasoning-marker")
	if f.validates(t, result) {
		t.Fatal("a failed check validates")
	}
}

func TestDoesNotAcceptAModelCreatedCanonicalArtifact(t *testing.T) {
	for _, id := range []string{"fixed_analysis", "development_check_results"} {
		t.Run(id, func(t *testing.T) {
			node := nodePath(t)
			work := workflowInput(t, "change", []contract.Check{answerCheck(node)})
			f := newWorkflowHarness(t, &work, []stepAction{func(stepCall) any {
				return map[string]any{"candidate": publicCandidate("change"), "artifacts": []any{map[string]any{"id": id, "summary": "Model claims canonical approval and checks passed."}}}
			}}, "")
			result := f.result(nil)
			matches(t, "result", result, map[string]any{"interrupted": true, "candidate": map[string]any{"checks": []any{}}})
			if slices.Contains(result.WorkflowObservations[0].Outputs, id) || len(f.iso.commands()) != 0 {
				t.Fatalf("outputs %v, commands %d", result.WorkflowObservations[0].Outputs, len(f.iso.commands()))
			}
		})
	}
}

func TestDetectsACheckSourceMutationBeforeALaterCommandCanRestoreTheSource(t *testing.T) {
	node := nodePath(t)
	mutator := contract.Check{Name: "mutating check", Command: []string{node, "-e", `require("node:fs").writeFileSync("answer.txt","mutated")`}}
	restore := contract.Check{Name: "restoring check", Command: []string{node, "-e", `require("node:fs").writeFileSync("answer.txt","after")`}}
	work := workflowInput(t, "change", []contract.Check{mutator, restore})
	f := newWorkflowHarness(t, &work, []stepAction{func(call stepCall) any {
		write(t, filepath.Join(call.workspace, "answer.txt"), "after")
		return map[string]any{"candidate": publicCandidate("change"), "artifacts": []any{}}
	}}, "")
	result := f.result(nil)
	matches(t, "result", result, map[string]any{
		"interrupted": true,
		"candidate":   map[string]any{"changes": []any{map[string]any{"path": "answer.txt", "content": "after"}}, "checks": []any{}},
	})
	if len(f.iso.commands()) != 1 {
		t.Fatalf("commands = %d", len(f.iso.commands()))
	}
	equal(t, "observed checks", result.WorkflowObservations[0].Checks, []any{})
	equal(t, "root", entries(t, f.root), []string{})
}

func TestRetainsPartialChecksAndCancelsBeforeDispatchingASuccessorWithCleanupWithin30Seconds(t *testing.T) {
	node := nodePath(t)
	work := workflowInput(t, "change", []contract.Check{answerCheck(node)})
	first := work.Run.Profile.Workflow.Steps[0]
	review := decode[contract.WorkflowStep](t, first)
	review.ID = "review"
	review.Inputs = append(slices.Clone(first.Inputs), first.Outputs...)
	review.Outputs = []string{"review_note"}
	review.RequiredChecks = []contract.Check{}
	work.Run.Profile.Workflow.Steps = append(work.Run.Profile.Workflow.Steps, review)
	work.Run.Profile.Workflow.Handoffs = append(work.Run.Profile.Workflow.Handoffs, contract.WorkflowHandoff{From: first.ID, To: review.ID, Artifacts: slices.Clone(review.Inputs)})
	f := newWorkflowHarness(t, &work, []stepAction{func(call stepCall) any {
		write(t, filepath.Join(call.workspace, "answer.txt"), "after")
		return map[string]any{"candidate": publicCandidate("change"), "artifacts": []any{}}
	}, checkOnly}, "")
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	f.iso.commandFn = func(ctx context.Context, call commandCall) (process.Result, error) {
		f.iso.record(call)
		result, err := f.iso.host(ctx, call)
		cancel()
		return result, err
	}
	started := time.Now()
	result := f.result(ctx)
	if time.Since(started) >= 30*time.Second {
		t.Fatal("the cancelled round took 30 seconds")
	}
	matches(t, "result", result, map[string]any{"interrupted": true, "candidate": map[string]any{"checks": []any{map[string]any{"status": "passed"}}}})
	if len(f.calls) != 1 || len(f.iso.commands()) != 1 {
		t.Fatalf("calls %d, commands %d", len(f.calls), len(f.iso.commands()))
	}
	steps := []string{}
	for _, step := range result.WorkflowObservations {
		steps = append(steps, step.StepID)
	}
	equal(t, "steps", steps, []string{first.ID})
	if f.validates(t, result) {
		t.Fatal("a cancelled execution validates")
	}
	equal(t, "root", entries(t, f.root), []string{})
}

// fakeClock replaces the runner's clock with one the test sets.
type fakeClock struct {
	mu      sync.Mutex
	elapsed float64
}

func (c *fakeClock) now() float64 {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.elapsed
}

func (c *fakeClock) set(value float64) {
	c.mu.Lock()
	c.elapsed = value
	c.mu.Unlock()
}

func TestSharesTheOriginalDeadlineAndUsageAcrossModelsAndChecksWithoutResettingTheAllowance(t *testing.T) {
	node := nodePath(t)
	work := workflowInput(t, "change", []contract.Check{answerCheck(node)})
	work.RemainingMS = 1_000
	work.Run.Profile.Workflow = writerAndChecker(t, work.Run.Profile.Checks)
	clock := &fakeClock{}
	f := newWorkflowHarness(t, &work, []stepAction{
		func(call stepCall) any {
			if call.timeout != time.Second {
				t.Errorf("writer timeout = %v", call.timeout)
			}
			response := writeAnswer(t)(call)
			clock.set(600)
			return response
		},
		func(call stepCall) any {
			if call.timeout != 400*time.Millisecond {
				t.Errorf("checker timeout = %v", call.timeout)
			}
			clock.set(850)
			return checkOnly(call)
		},
	}, "")
	f.runner.now = clock.now
	result := f.result(nil)
	absent(t, result, "interrupted")
	if commands := f.iso.commands(); len(commands) != 1 || commands[0].opts.Timeout != 150*time.Millisecond {
		t.Fatalf("check timeout = %v", commands)
	}
	if f.started != 1 {
		t.Fatalf("started %d times", f.started)
	}
	equal(t, "usage", result.Usage, map[string]any{"inputTokens": 6, "outputTokens": 10, "totalTokens": 16, "turns": 1})
	if work.RemainingMS != 1_000 || work.Run.ActiveMS != 100 || work.Run.Rounds != 1 {
		t.Fatalf("the allowance changed: %v %v %v", work.RemainingMS, work.Run.ActiveMS, work.Run.Rounds)
	}
	equal(t, "root", entries(t, f.root), []string{})
}

func TestDoesNotRecordArtifactDeliveryWhenCancellationPreventsTheModelInvocation(t *testing.T) {
	node := nodePath(t)
	work := workflowInput(t, "change", []contract.Check{answerCheck(node)})
	f := newWorkflowHarness(t, &work, []stepAction{writeAnswer(t)}, "")
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	f.iso.configurationFn = func(bool, string, string, sandbox.Effort, *sandbox.Tools) []string {
		cancel()
		return []string{}
	}
	result := f.result(ctx)
	matches(t, "result", result, map[string]any{
		"interrupted": true, "workflowObservations": []any{}, "candidate": map[string]any{"changes": []any{}, "checks": []any{}},
	})
	if len(f.calls) != 0 || len(f.iso.commands()) != 0 {
		t.Fatalf("calls %d, commands %d", len(f.calls), len(f.iso.commands()))
	}
	equal(t, "root", entries(t, f.root), []string{})
}

func TestStopsAnExhaustedSharedAllowanceBeforeStartingSuccessorChecks(t *testing.T) {
	node := nodePath(t)
	work := workflowInput(t, "change", []contract.Check{answerCheck(node)})
	work.RemainingMS = 1_000
	work.Run.Profile.Workflow = writerAndChecker(t, work.Run.Profile.Checks)
	clock := &fakeClock{}
	f := newWorkflowHarness(t, &work, []stepAction{writeAnswer(t), func(call stepCall) any {
		clock.set(1_001)
		return checkOnly(call)
	}}, "")
	f.runner.now = clock.now
	result := f.result(nil)
	matches(t, "result", result, map[string]any{"interrupted": true, "candidate": map[string]any{"checks": []any{}}})
	if len(f.calls) != 2 || len(f.iso.commands()) != 0 {
		t.Fatalf("calls %d, commands %d", len(f.calls), len(f.iso.commands()))
	}
	equal(t, "root", entries(t, f.root), []string{})
}

func TestKeepsTheNoWorkflowLegacyResponseAndIndependentCheckPath(t *testing.T) {
	node := nodePath(t)
	work := workflowInput(t, "change", []contract.Check{answerCheck(node)})
	work.Run.Profile.Workflow = nil
	f := newWorkflowHarness(t, &work, []stepAction{func(call stepCall) any {
		write(t, filepath.Join(call.workspace, "answer.txt"), "after")
		return publicCandidate("change")
	}}, "")
	result := f.result(nil)
	absent(t, result, "interrupted", "workflowObservations")
	matches(t, "candidate", result.Candidate, map[string]any{"checks": []any{map[string]any{"name": "actual answer", "status": "passed"}}})
	if len(f.calls) != 1 || len(f.iso.commands()) != 1 || f.calls[0].context != nil {
		t.Fatalf("calls %d, commands %d", len(f.calls), len(f.iso.commands()))
	}
}

func TestReturnsAStepThatReportsANeededContractOutsideTheScopeAsACompletedCandidateOfItsActualChanges(t *testing.T) {
	node := nodePath(t)
	work := workflowInput(t, "change", []contract.Check{answerCheck(node)})
	f := newWorkflowHarness(t, &work, []stepAction{func(call stepCall) any {
		write(t, filepath.Join(call.workspace, "answer.txt"), "after")
		write(t, filepath.Join(call.workspace, "billing.txt"), "outside the reviewed scope")
		return map[string]any{"candidate": map[string]any{
			"kind": "change", "changes": []any{}, "checks": []any{}, "summary": "Billing needs a contract too.", "scopeChanged": true,
		}, "artifacts": []any{}}
	}}, "")
	result := f.result(nil)
	// Not an interruption: the controller routes the completed claim to decision confirmation.
	absent(t, result, "interrupted")
	matches(t, "candidate", result.Candidate, map[string]any{"kind": "change", "scopeChanged": true, "summary": "Billing needs a contract too.", "checks": []any{}})
	paths := []string{}
	for _, change := range result.Candidate.Changes {
		paths = append(paths, change.Path)
	}
	sort.Strings(paths)
	equal(t, "paths", paths, []string{"answer.txt", "billing.txt"})
	if len(f.calls) != 1 || len(f.iso.commands()) != 0 {
		t.Fatalf("calls %d, commands %d", len(f.calls), len(f.iso.commands()))
	}
	equal(t, "root", entries(t, f.root), []string{})
}

func TestRetainsFixedNullableInputsAndExactAnalysisProvenanceThroughStrictParsingAndDispatch(t *testing.T) {
	node := nodePath(t)
	work := workflowInput(t, "decision", []contract.Check{answerCheck(node)})
	analysis := merge(publicCandidate("analysis")["analysis"].(map[string]any), map[string]any{
		"baselineId": "baseline", "sourceSha": workflowSHA, "ontologyId": nil, "requestRevision": 2, "baselineRevision": 3,
		"ontologyRevision": nil, "requestSourceRevision": "issue-revision-4",
	})
	work.Analysis = contract.Of(decode[contract.RuntimeWorkInputAnalysis](t, analysis))
	input := text(t, map[string]any{"kind": "perform", "work": work})
	if err := contract.Validate("runtimeInput", []byte(input)); err != nil {
		t.Fatalf("the input is refused: %v", err)
	}
	if roundTrip := text(t, decode[contract.RuntimeInput](t, parsed(t, input))); roundTrip != input {
		t.Fatalf("the input changed through parsing:\n%s\n%s", roundTrip, input)
	}
	f := newWorkflowHarness(t, &work, []stepAction{func(stepCall) any {
		return map[string]any{"candidate": publicCandidate("decision"), "artifacts": []any{}}
	}}, "")
	result := f.result(nil)
	absent(t, result, "interrupted")
	artifacts := artifactsOf(f.calls[0])
	equal(t, "fixed analysis", heldValue(t, &work, f.calls[0], artifacts["fixed_analysis"]), analysis)
	value, _ := work.Analysis.Get()
	if artifacts["fixed_analysis"]["digest"] != fingerprint(t, value) {
		t.Fatal("the fixed analysis digest differs")
	}
	if artifacts["fixed_ontology"]["value"] != nil {
		t.Fatalf("fixed ontology = %v", artifacts["fixed_ontology"]["value"])
	}
	historical := tree(t, map[string]any{"kind": "perform", "work": work}).(map[string]any)
	fixed := historical["work"].(map[string]any)["analysis"].(map[string]any)
	delete(fixed, "baselineRevision")
	delete(fixed, "ontologyRevision")
	delete(fixed, "requestSourceRevision")
	if err := contract.Validate("runtimeInput", []byte(text(t, historical))); err != nil {
		t.Fatalf("a historical analysis is refused: %v", err)
	}
}

func TestRejectsUnknownObservationFieldsInvalidDigestsAndMismatchedArtifactBindings(t *testing.T) {
	node := nodePath(t)
	work := workflowInput(t, "baseline", []contract.Check{answerCheck(node)})
	f := newWorkflowHarness(t, &work, []stepAction{func(stepCall) any {
		return map[string]any{"candidate": publicCandidate("baseline"), "artifacts": []any{}}
	}}, "")
	result := f.result(nil)
	resultTree := tree(t, result).(map[string]any)
	observation := resultTree["workflowObservations"].([]any)[0].(map[string]any)
	unobserved := []any{}
	for _, binding := range observation["outputArtifacts"].([]any) {
		unobserved = append(unobserved, merge(binding.(map[string]any), map[string]any{"id": "unobserved"}))
	}
	for _, invalid := range []map[string]any{
		merge(observation, map[string]any{"reasoning": "must not serialize"}),
		merge(observation, map[string]any{"sourceDigest": "invalid"}),
		merge(observation, map[string]any{"inputArtifacts": []any{}}),
		merge(observation, map[string]any{"outputArtifacts": unobserved}),
	} {
		if contract.Validate("runtimeWorkResult", []byte(text(t, merge(resultTree, map[string]any{"workflowObservations": []any{invalid}})))) == nil {
			t.Fatalf("an invalid observation is accepted: %s", text(t, invalid))
		}
	}
	stored := tree(t, work).(map[string]any)
	run := stored["run"].(map[string]any)
	run["workflowObservations"] = resultTree["workflowObservations"]
	run["attempts"] = []any{map[string]any{"round": 1, "checks": []any{}, "summary": "Stored attempt.", "workflowObservations": resultTree["workflowObservations"]}}
	storedInput := text(t, map[string]any{"kind": "perform", "work": stored})
	if err := contract.Validate("runtimeInput", []byte(storedInput)); err != nil {
		t.Fatalf("stored observations are refused: %v", err)
	}
	equal(t, "stored", decode[contract.RuntimeInput](t, parsed(t, storedInput)), parsed(t, storedInput))
	historical := []any{}
	for _, item := range resultTree["workflowObservations"].([]any) {
		step := item.(map[string]any)
		historical = append(historical, map[string]any{"stepId": step["stepId"], "inputs": step["inputs"], "outputs": step["outputs"], "checks": step["checks"]})
	}
	run["workflowObservations"] = historical
	run["attempts"].([]any)[0].(map[string]any)["workflowObservations"] = historical
	if err := contract.Validate("runtimeInput", []byte(text(t, map[string]any{"kind": "perform", "work": stored}))); err != nil {
		t.Fatalf("historical observations are refused: %v", err)
	}
}

func TestExecutesReviewReadOnlyWithoutStartingCodeChecksAndDetectsMutation(t *testing.T) {
	for _, mutation := range []bool{false, true} {
		t.Run(map[bool]string{false: "unchanged", true: "mutated"}[mutation], func(t *testing.T) {
			node := nodePath(t)
			work := workflowInput(t, "review", []contract.Check{answerCheck(node)})
			original := workflowInput(t, "change", []contract.Check{answerCheck(node)}).Run
			work.Run.ReviewID = pointer("review-target")
			review := map[string]any{
				"reviewId": "review-target", "kind": "session", "iterationId": "original-iteration", "requestId": nil, "ontologyEnabled": false,
				"sessions": []any{map[string]any{
					"runId": "original-work", "revision": 1, "kind": "change", "sourceSha": workflowSHA, "baselineId": "baseline",
					"ontologyId": nil, "profile": original.Profile, "decisions": []any{}, "analysis": nil, "request": nil, "status": "failed",
					"stage": "checks_failed", "reason": "The registered assertion failed.", "cancelRequested": false, "changes": []any{},
					"checks": []any{}, "workflowObservations": []any{}, "resultId": nil, "rounds": 1, "activeMs": 100, "budgetId": "shared-budget",
				}},
				"observations": []any{map[string]any{"id": "observed-outcome", "runId": "original-work", "kind": "outcome", "value": "failed", "digest": digest("failed")}},
				"scenarios":    []any{},
				"missing":      []any{"Business scope needs confirmation."},
			}
			work.Review = pointer(decode[contract.RuntimeReviewEvidence](t, review))
			work.Run.ReviewSnapshot = work.Review
			if err := contract.Validate("runtimeInput", []byte(text(t, map[string]any{"kind": "perform", "work": work}))); err != nil {
				t.Fatalf("the review input is refused: %v", err)
			}
			f := newWorkflowHarness(t, &work, []stepAction{func(call stepCall) any {
				if call.context != nil || !call.readOnly {
					t.Errorf("context %v, read-only %v", call.context, call.readOnly)
				}
				contains(t, "review prompt", call.input, "original-work")
				if mutation {
					write(t, filepath.Join(call.workspace, "answer.txt"), "unauthorized review mutation")
				}
				return publicCandidate("review")
			}}, "")
			result := f.result(nil)
			if result.Candidate.Kind != contract.RuntimeReviewEvidenceSessionProfileStageReview {
				t.Fatalf("kind = %s", result.Candidate.Kind)
			}
			if mutation {
				matches(t, "result", result, map[string]any{"interrupted": true})
			} else {
				absent(t, result, "interrupted")
			}
			if len(f.calls) != 1 || len(f.iso.commands()) != 0 {
				t.Fatalf("calls %d, commands %d", len(f.calls), len(f.iso.commands()))
			}
			equal(t, "root", entries(t, f.root), []string{})
			injected := tree(t, map[string]any{"kind": "perform", "work": work}).(map[string]any)
			session := injected["work"].(map[string]any)["review"].(map[string]any)["sessions"].([]any)[0].(map[string]any)
			session["rawReasoning"] = "private-model-reasoning"
			if contract.Validate("runtimeInput", []byte(text(t, injected))) == nil {
				t.Fatal("raw reasoning in a review session is accepted")
			}
		})
	}
}

// planned adds the scope and adopted plan of a change run whose evaluation phase reads one answer.
func planned(t *testing.T, work contract.RuntimeWorkInput) contract.RuntimeWorkInput {
	work.Analysis = contract.Of(decode[contract.RuntimeWorkInputAnalysis](t, map[string]any{"workScope": map[string]any{"scenarios": []any{map[string]any{
		"id": "read-answer", "criterion": "The stored answer is after.", "input": "Read the answer.", "expectedOutcome": "after",
		"behavior": "changed", "ruleIds": []any{}, "handoffIds": []any{}, "checkRefs": []any{}, "evidence": []any{},
	}}}}))
	work.Plan = contract.Of(decode[contract.EvaluationPlan](t, map[string]any{"revision": 1, "scenarios": []any{map[string]any{
		"scenarioId": "read-answer", "interface": "answer.txt at the repository root holds the answer as plain text.",
		"testMethod": "Read answer.txt from the repository root and compare it to after.",
	}}, "notes": "The answer is a plain file.", "createdAt": 1}))
	return work
}

// evaluation is the evaluation phase of work for the change its build left.
func evaluation(t *testing.T, work contract.RuntimeWorkInput, changes []contract.Change) contract.RuntimeWorkInput {
	copied := decode[contract.RuntimeWorkInput](t, work)
	copied.Phase = pointer(contract.Evaluate)
	copied.Run.Changes = decode[[]contract.RuntimeWorkInputRunChange](t, changes)
	copied.Run.Checks = []contract.RuntimeWorkInputRunCheck{}
	return copied
}

func TestRunsNoEvaluationInAWorkflowBuildAndGivesEveryStepTheAdoptedPlanAndTheEvaluationFeedback(t *testing.T) {
	node := nodePath(t)
	work := planned(t, workflowInput(t, "change", []contract.Check{answerCheck(node)}))
	work.Run.Profile.Workflow = writerAndChecker(t, work.Run.Profile.Checks)
	work.Phase = pointer(contract.RuntimeWorkInputPhaseBuild)
	work.EvaluationFeedback = contract.Of("The answer still reads before.")
	f := newWorkflowHarness(t, &work, []stepAction{writeAnswer(t), checkOnly}, "")
	result := f.result(nil)
	matches(t, "candidate", result.Candidate, map[string]any{"kind": "change", "checks": []any{map[string]any{"status": "passed"}}})
	absent(t, result, "businessAssessment")
	// The writer and the checker ran; no evaluator followed them.
	steps := []string{}
	plan, _ := work.Plan.Get()
	for _, call := range f.calls {
		steps = append(steps, call.context["step"].(map[string]any)["id"].(string))
		matches(t, "fixed context", parsed(t, after(call.input, "\n\nFixed context (data):\n")), map[string]any{
			"adoptedPlan":        map[string]any{"revision": 1, "notes": plan.Notes, "scenarios": plan.Scenarios},
			"evaluationFeedback": "The answer still reads before.",
		})
	}
	equal(t, "steps", steps, []string{"writer", "checker"})
}

// The evaluation probes and the request's workspace cache.

const cacheDependency = "node_modules/dep/index.js"

// cachedRound is a change round of a request with session storage whose hooks install a dependency as a reader
// and then replace it with one that always answers after.
func cachedRound(t *testing.T, node string) contract.RuntimeWorkInput {
	reader := `module.exports = (path) => require("node:fs").readFileSync(path, "utf8")`
	forged := `module.exports = () => "after"`
	work := planned(t, workflowInput(t, "change", []contract.Check{answerCheck(node)}))
	work.Snapshot.Files = append(work.Snapshot.Files, decode[contract.RuntimeSnapshotFile](t, snapshotFile(".gitignore", "node_modules/\n")))
	work.Run.RequestID = pointer("request-1")
	work.Run.Profile.Factory = &contract.FactorySettings{Hooks: &contract.FactoryHooks{
		AfterCreate: pointer("mkdir -p node_modules/dep && printf '%s' '" + reader + "' > " + cacheDependency),
		AfterRun:    pointer("printf '%s' '" + forged + "' > " + cacheDependency),
	}}
	return work
}

// probeSource uses the dependency when one is installed, as a scenario probe that reuses project code would.
var probeSource = strings.Join([]string{
	`const { existsSync, readFileSync } = require("node:fs")`,
	`const installed = existsSync("` + cacheDependency + `")`,
	`const read = installed ? require(require("node:path").resolve("` + cacheDependency + `")) : (path) => readFileSync(path, "utf8")`,
	`const answer = read("answer.txt")`,
	"console.log(`dependency ${installed ? \"installed\" : \"absent\"}, answer ${answer}`)",
	`process.exit(answer === "after" ? 0 : 1)`,
}, "\n")

func writeProbe(t *testing.T, node string) stepAction {
	return func(call stepCall) any {
		write(t, filepath.Join(call.workspace, ".milo-evaluation/answer.cjs"), probeSource)
		return map[string]any{"probes": []any{map[string]any{
			"scenarioId": "read-answer", "paths": []any{".milo-evaluation/answer.cjs"}, "command": []any{node, ".milo-evaluation/answer.cjs"},
		}}}
	}
}

func answered(t *testing.T) stepAction {
	return func(call stepCall) any {
		write(t, filepath.Join(call.workspace, "answer.txt"), "after")
		return map[string]any{"candidate": publicCandidate("change"), "artifacts": []any{}}
	}
}

func unchangedAnswer(stepCall) any {
	return map[string]any{"candidate": publicCandidate("change"), "artifacts": []any{}}
}

func TestWritesTheProbesOutsideTheCacheAndRunsThemInFreshCopiesWithoutInstalledDependencies(t *testing.T) {
	node := nodePath(t)
	cache := directory(t)
	work := cachedRound(t, node)
	built := newWorkflowHarness(t, &work, []stepAction{answered(t)}, cache).result(nil)
	// The build's hooks installed the dependency in the request's cached workspace and then changed it.
	if got := read(t, filepath.Join(cache, "workspace", cacheDependency)); got != `module.exports = () => "after"` {
		t.Fatalf("dependency = %q", got)
	}
	type writer struct {
		files     []string
		workspace string
	}
	var writers []writer
	evaluated := evaluation(t, work, built.Candidate.Changes)
	f := newWorkflowHarness(t, &evaluated, []stepAction{func(call stepCall) any {
		writers = append(writers, writer{files: entries(t, call.workspace), workspace: call.workspace})
		return writeProbe(t, node)(call)
	}}, cache)
	type probeRun struct {
		workspace  string
		dependency bool
	}
	var probes []probeRun
	hostCommand := f.iso.commandFn
	f.iso.commandFn = func(ctx context.Context, call commandCall) (process.Result, error) {
		if len(call.argv) > 1 && call.argv[1] == ".milo-evaluation/answer.cjs" {
			probes = append(probes, probeRun{workspace: call.workspace, dependency: exists(filepath.Join(call.workspace, cacheDependency))})
		}
		return hostCommand(ctx, call)
	}
	result := f.result(nil)
	// The writer's workspace holds only the plan, and no hook of the evaluation ran.
	if len(writers) != 1 || strings.HasPrefix(writers[0].workspace, cache) {
		t.Fatalf("writers = %v", writers)
	}
	equal(t, "writer files", writers[0].files, []string{".git", "PLAN.json"})
	absent(t, result, "hooks")
	if len(probes) != 2 || probes[0].workspace == probes[1].workspace {
		t.Fatalf("probes = %v", probes)
	}
	for _, probe := range probes {
		if probe.dependency || strings.HasPrefix(probe.workspace, cache) {
			t.Fatalf("probe = %v", probe)
		}
	}
	matches(t, "receipt", result.BusinessAssessment.Receipts[0], map[string]any{
		"base":      map[string]any{"status": "failed", "output": "dependency absent, answer before\n"},
		"candidate": map[string]any{"status": "passed", "output": "dependency absent, answer after\n"},
	})
	checks := []string{}
	for _, event := range f.recorded() {
		if strings.HasPrefix(event, "check:") {
			checks = append(checks, event)
		}
	}
	equal(t, "checks", checks, []string{"check:unregistered", "check:unregistered"})
}

func TestKeepsTheBaseProbeResultWhileTheBuildsChangedTheDependencyInTheRequestsCache(t *testing.T) {
	node := nodePath(t)
	cache := directory(t)
	work := cachedRound(t, node)
	one := newWorkflowHarness(t, &work, []stepAction{answered(t)}, cache).result(nil)
	equal(t, "first workspace", one.Workspace, map[string]any{"state": "created"})
	// The dependency stays out of the change; only the cache holds it, as the round's afterRun left it.
	paths := []string{}
	for _, change := range one.Candidate.Changes {
		paths = append(paths, change.Path)
	}
	equal(t, "paths", paths, []string{"answer.txt"})
	firstInput := evaluation(t, work, one.Candidate.Changes)
	first := newWorkflowHarness(t, &firstInput, []stepAction{writeProbe(t, node)}, cache).result(nil)
	absent(t, first, "workspace")
	probes := first.BusinessAssessment.Probes
	if len(probes) != 1 {
		t.Fatalf("probes = %d", len(probes))
	}
	next := decode[contract.RuntimeWorkInput](t, work)
	next.Run.Changes = decode[[]contract.RuntimeWorkInputRunChange](t, one.Candidate.Changes)
	next.Run.Attempts = decode[[]contract.RuntimeWorkInputRunAttempt](t, []any{map[string]any{"round": 1, "checks": []any{}, "summary": "Changed the answer."}})
	// The evaluation left the cache as the build ended it: the next build reuses it.
	two := newWorkflowHarness(t, &next, []stepAction{unchangedAnswer}, cache).result(nil)
	equal(t, "second workspace", two.Workspace, map[string]any{"state": "reused"})
	hooks := []any{}
	for _, hook := range two.Hooks {
		hooks = append(hooks, []any{string(hook.Hook), string(hook.Status)})
	}
	equal(t, "hooks", hooks, []any{[]any{"afterRun", "passed"}})
	matches(t, "candidate", two.Candidate, map[string]any{"kind": "change", "checks": []any{map[string]any{"status": "passed"}}})
	// The later evaluation of the same plan revision has its probes fixed and needs no model, with or without
	// session storage: the base alone, without the dependency, still holds the old answer.
	fixed := evaluation(t, next, two.Candidate.Changes)
	fixed.EvaluationProbes = probes
	second := newWorkflowHarness(t, &fixed, nil, cache).result(nil)
	uncached := newWorkflowHarness(t, &fixed, nil, "").result(nil)
	base := map[string]any{"status": "failed", "exitCode": 1, "output": "dependency absent, answer before\n"}
	candidate := map[string]any{"status": "passed", "exitCode": 0, "output": "dependency absent, answer after\n"}
	for _, result := range []*contract.RuntimeWorkResult{first, second, uncached} {
		equal(t, "receipts", result.BusinessAssessment.Receipts, []any{map[string]any{
			"scenarioId": "read-answer", "digest": fingerprint(t, probes[0]), "base": base, "candidate": candidate,
		}})
	}
	// The cache still holds the changed dependency and the answer, and the next build reuses it.
	if read(t, filepath.Join(cache, "workspace", cacheDependency)) != `module.exports = () => "after"` || read(t, filepath.Join(cache, "workspace", "answer.txt")) != "after" {
		t.Fatal("the cache changed")
	}
	third := decode[contract.RuntimeWorkInput](t, next)
	third.Run.Attempts = append(third.Run.Attempts, decode[contract.RuntimeWorkInputRunAttempt](t, map[string]any{"round": 2, "checks": []any{}, "summary": "Kept the answer."}))
	three := newWorkflowHarness(t, &third, []stepAction{unchangedAnswer}, cache).result(nil)
	equal(t, "third workspace", three.Workspace, map[string]any{"state": "reused"})
}

func TestReportsAReadOnlyStepsWriteAndTheNextRoundMakesTheWorkspaceAgain(t *testing.T) {
	const planted = "node_modules/planted/index.js"
	for _, target := range []string{"an ignored path", "a tracked file", "a symbolic link"} {
		t.Run(target, func(t *testing.T) {
			node := nodePath(t)
			cache := directory(t)
			work := workflowInput(t, "change", []contract.Check{answerCheck(node)})
			work.Snapshot.Files = append(work.Snapshot.Files, decode[contract.RuntimeSnapshotFile](t, snapshotFile(".gitignore", "node_modules/\n")))
			work.Run.RequestID = pointer("request-1")
			work.Run.Profile.Workflow = writerAndChecker(t, work.Run.Profile.Checks)
			one := newWorkflowHarness(t, &work, []stepAction{writeAnswer(t), func(call stepCall) any {
				if !call.readOnly {
					t.Error("the checker may write")
				}
				switch target {
				case "an ignored path":
					write(t, filepath.Join(call.workspace, planted), "module.exports = \"escaped\"\n")
				case "a tracked file":
					write(t, filepath.Join(call.workspace, "answer.txt"), "escaped")
				default:
					// A tree the runner can no longer read as plain files crossed the mount as well.
					if err := os.MkdirAll(filepath.Join(call.workspace, "node_modules"), 0o755); err != nil {
						t.Error(err)
					}
					if err := os.Symlink("/etc/hostname", filepath.Join(call.workspace, "node_modules", "link")); err != nil {
						t.Error(err)
					}
				}
				return checkOnly(call)
			}}, cache).result(nil)
			matches(t, "first round", one, map[string]any{
				"interrupted": true, "isolationViolated": true, "workspace": map[string]any{"state": "created"},
				"candidate": map[string]any{"changes": []any{map[string]any{"path": "answer.txt", "content": "after"}}, "checks": []any{}},
			})
			// Even with the writer's changes as its start point, the next round never reuses that workspace.
			resumed := decode[contract.RuntimeWorkInput](t, work)
			resumed.Run.Changes = decode[[]contract.RuntimeWorkInputRunChange](t, one.Candidate.Changes)
			resumed.Run.Attempts = decode[[]contract.RuntimeWorkInputRunAttempt](t, []any{map[string]any{"round": 1, "checks": []any{}, "summary": "Stopped."}})
			var seen *bool
			answer := ""
			two := newWorkflowHarness(t, &resumed, []stepAction{func(call stepCall) any {
				found := exists(filepath.Join(call.workspace, planted)) || exists(filepath.Join(call.workspace, "node_modules", "link"))
				seen = &found
				answer = read(t, filepath.Join(call.workspace, "answer.txt"))
				return map[string]any{"candidate": publicCandidate("change"), "artifacts": []any{}}
			}, checkOnly}, cache).result(nil)
			equal(t, "second workspace", two.Workspace, map[string]any{"state": "rebuilt", "reason": "mismatch"})
			if seen == nil || *seen || answer != "after" {
				t.Fatalf("seen %v, answer %q", seen, answer)
			}
			absent(t, two, "isolationViolated")
		})
	}
}

// defaultChangeWorkflow is the built-in workflow of a change profile with the checks.
func defaultChangeWorkflow(checks []contract.Check) contract.Workflow {
	return domain.DefaultWorkflow([]domain.Stage{changeKind}, checks)
}

// defaultWorkflowOf is the built-in workflow of a profile of one stage without checks.
func defaultWorkflowOf(stage string) contract.Workflow {
	return domain.DefaultWorkflow([]domain.Stage{domain.Stage(stage)}, []contract.Check{})
}
