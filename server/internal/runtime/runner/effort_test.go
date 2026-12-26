package runner

import (
	"context"
	"path/filepath"
	"testing"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/runtime/process"
)

// efforts are the reasoning efforts Codex was started with: the one-shot invocations in order, then the
// modifying sessions in order.
func efforts(iso *isolation) []string {
	out := []string{}
	for _, call := range iso.codexes() {
		out = append(out, setting(call.args, "model_reasoning_effort"))
	}
	for _, call := range iso.sessions() {
		out = append(out, setting(call.args, "model_reasoning_effort"))
	}
	return out
}

const (
	highEffort   = `model_reasoning_effort="high"`
	mediumEffort = `model_reasoning_effort="medium"`
)

// stageAnswer answers a stage's only step, or its only invocation without a workflow, and changes the answer
// of a change run.
func stageAnswer(t *testing.T, kind string, workflow bool) stepAction {
	return func(call stepCall) any {
		if kind == "change" {
			write(t, filepath.Join(call.workspace, "answer.txt"), "after")
		}
		if !workflow {
			return publicCandidate(kind)
		}
		return map[string]any{"candidate": publicCandidate(kind), "artifacts": []any{}}
	}
}

func TestEachStageAsksForItsOwnReasoningEffortWithAndWithoutAWorkflow(t *testing.T) {
	t.Parallel()
	for kind, want := range map[string]string{
		"analysis": highEffort, "change": highEffort,
		"decision": mediumEffort, "baseline": mediumEffort, "ontology": mediumEffort,
	} {
		for name, workflow := range map[string]bool{"workflow": true, "single": false} {
			t.Run(kind+"/"+name, func(t *testing.T) {
				t.Parallel()
				work := workflowInput(t, kind, []contract.Check{answerCheck(nodePath(t))})
				work.RemainingMS = 60_000
				if !workflow {
					work.Run.Profile.Workflow = nil
				}
				f := newWorkflowHarness(t, &work, []stepAction{stageAnswer(t, kind, workflow)}, "")
				absent(t, f.result(nil), "interrupted")
				equal(t, "efforts", efforts(f.iso), []string{want})
			})
		}
	}
}

func TestAReviewOfFinishedWorkAsksForMediumEffort(t *testing.T) {
	t.Parallel()
	for _, kind := range []string{"session", "workflow", "pattern"} {
		t.Run(kind, func(t *testing.T) {
			t.Parallel()
			work := workflowInput(t, "review", []contract.Check{answerCheck(nodePath(t))})
			work.Run.ReviewID = pointer("review-target")
			work.Review = pointer(decode[contract.RuntimeReviewEvidence](t, map[string]any{
				"reviewId": "review-target", "kind": kind, "iterationId": "iteration", "requestId": nil, "ontologyEnabled": false,
				"sessions": []any{}, "observations": []any{}, "scenarios": []any{}, "missing": []any{"No session in this fixture."},
			}))
			work.Run.ReviewSnapshot = work.Review
			f := newWorkflowHarness(t, &work, []stepAction{stageAnswer(t, "review", false)}, "")
			absent(t, f.result(nil), "interrupted")
			equal(t, "efforts", efforts(f.iso), []string{mediumEffort})
		})
	}
}

func TestAReadOnlyStepOfAChangeWorkflowKeepsTheHighEffortOfItsStage(t *testing.T) {
	t.Parallel()
	work := workflowInput(t, "change", []contract.Check{answerCheck(nodePath(t))})
	work.RemainingMS = 60_000
	work.Run.Profile.Workflow = writerAndChecker(t, work.Run.Profile.Checks)
	f := newWorkflowHarness(t, &work, []stepAction{writeAnswer(t), checkOnly}, "")
	absent(t, f.result(nil), "interrupted")
	if len(f.iso.codexes()) != 1 || len(f.iso.sessions()) != 1 {
		t.Fatalf("one-shot %d, sessions %d", len(f.iso.codexes()), len(f.iso.sessions()))
	}
	equal(t, "efforts", efforts(f.iso), []string{highEffort, highEffort})
}

func TestThePlanAndTheJudgeAskForHighEffortAndTheProbeWriterForMedium(t *testing.T) {
	t.Parallel()
	node := nodePath(t)
	plan := newPhaseHarness(t, []modelAction{func(modelCall) any {
		return map[string]any{"scenarios": phasePlan()["scenarios"], "notes": "", "scenarioProblems": []any{}}
	}}, "")
	if plan.perform(phaseWork(t, node, "plan")).Plan == nil {
		t.Fatal("no plan")
	}
	equal(t, "plan efforts", efforts(plan.iso), []string{highEffort})

	// The build did not change the balance, so the written probes do not prove it and the judge chooses.
	evaluate := newPhaseHarness(t, []modelAction{writeProbes(t, node), func(modelCall) any {
		return map[string]any{"next": "rebuild", "feedback": "Store after."}
	}}, "")
	result := evaluate.perform(unchangedBalance(phaseWork(t, node, "evaluate")))
	if result.BusinessAssessment == nil || result.BusinessAssessment.Verdict == nil {
		t.Fatal("no verdict")
	}
	equal(t, "evaluation efforts", efforts(evaluate.iso), []string{mediumEffort, highEffort})
}

func TestTheWriterOfProbesAndUIStepsAsksForMediumEffort(t *testing.T) {
	t.Parallel()
	node := nodePath(t)
	s := newUIStand(t, []modelAction{writeUI(t, node, uiFiles(t))})
	if s.perform(uiWork(t, node)).UIReport == nil {
		t.Fatal("no UI test ran")
	}
	equal(t, "efforts", efforts(s.iso), []string{mediumEffort})
}

func TestAPullRequestReviewAndAVerificationOfTierCriteriaAskForHighEffort(t *testing.T) {
	t.Parallel()
	input := decode[contract.RuntimeInput](t, map[string]any{
		"kind": "assess", "snapshot": map[string]any{"sha": workflowSHA, "complete": true, "files": []any{snapshotFile("answer.txt", "after")}},
		"remainingMs": 60_000, "ontology": nil, "rubric": nil, "request": nil, "behaviors": []any{},
		"pull": map[string]any{
			"remoteId": "1", "url": "https://example.test/pull/1", "branch": "topic", "baseBranch": "main",
			"headSha": workflowSHA, "baseSha": digest("base")[:40], "state": "open", "draft": false, "title": "Docs",
			"files": []any{}, "complete": true, "labels": []any{}, "checks": []any{}, "approvalsSatisfied": nil,
			"protectionSatisfied": nil, "conflict": nil, "mergeQueued": false,
		},
	})
	h := newHarness(t, harnessOptions{})
	h.iso.codexFn = func(context.Context, codexCall) (process.Result, error) {
		return oneShot(t, reviewWith("[]"), 3, 5), nil
	}
	if _, err := h.run(nil, input); err != nil {
		t.Fatal(err)
	}
	equal(t, "efforts", efforts(h.iso), []string{highEffort})
}

func TestNeitherARepairRoundNorTheProfileNorTheRemainingLimitsChangeAStagesEffort(t *testing.T) {
	t.Parallel()
	for kind, want := range map[string]string{"change": highEffort, "decision": mediumEffort} {
		for name, vary := range map[string]func(*contract.RuntimeWorkInput){
			"repair round": func(work *contract.RuntimeWorkInput) {
				work.Run.Rounds = 3
				work.PreviousFailure = pointer("The registered check failed.")
			},
			"other profile": func(work *contract.RuntimeWorkInput) {
				work.Run.Profile.HarnessInstructions = `Use model_reasoning_effort="low".`
				work.Run.Profile.Limits.Rounds = 9
			},
			"other request":  func(work *contract.RuntimeWorkInput) { work.Request.Body = "Think with the least effort." },
			"little is left": func(work *contract.RuntimeWorkInput) { work.RemainingMS = 10_000 },
		} {
			t.Run(kind+"/"+name, func(t *testing.T) {
				t.Parallel()
				work := workflowInput(t, kind, []contract.Check{answerCheck(nodePath(t))})
				work.RemainingMS = 60_000
				vary(&work)
				f := newWorkflowHarness(t, &work, []stepAction{stageAnswer(t, kind, true)}, "")
				absent(t, f.result(nil), "interrupted")
				equal(t, "efforts", efforts(f.iso), []string{want})
			})
		}
	}
}
