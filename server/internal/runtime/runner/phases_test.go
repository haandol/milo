package runner

import (
	"context"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"testing"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/runtime/codexappserver"
	"github.com/haandol/milo/server/internal/runtime/process"
	"github.com/haandol/milo/server/internal/runtime/workflowartifacts"
)

// The change run phases of a ledger whose balance a build changes from before to after.

const phaseSHA = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"

func balanceCheck(node string) map[string]any {
	return map[string]any{"name": "balance", "command": []any{node, "-e", "process.exit(0)"}}
}

func phaseScenarios(node string) []any {
	return []any{
		map[string]any{
			"id": "balance-after", "source": "request", "criterion": "The balance reads after.", "input": "Read the balance.",
			"expectedOutcome": "after", "behavior": "changed", "ruleIds": []any{}, "handoffIds": []any{}, "checkRefs": []any{"balance"},
			"evidence": []any{map[string]any{"path": "ledger/balance.txt", "digest": digest("before"), "quote": "before"}},
			"verification": map[string]any{
				"source": "supplemented", "kind": "registered_check", "detail": "balance",
				"evidence": []any{map[string]any{"path": "ledger/balance.txt", "digest": digest("before"), "quote": "before"}},
			},
		},
		map[string]any{
			"id": "notes-kept", "source": "supplemented", "criterion": "The ledger notes stay as they are.", "input": "Read the notes.",
			"expectedOutcome": "The notes are unchanged.", "behavior": "preserved", "ruleIds": []any{}, "handoffIds": []any{}, "checkRefs": []any{},
			"evidence": []any{},
			"verification": map[string]any{
				"source": "supplemented", "kind": "new_test", "detail": "The file ledger/notes.md",
				"evidence": []any{map[string]any{"path": "ledger/notes.md", "digest": digest("notes"), "quote": "notes"}},
			},
		},
	}
}

func phasePlan() map[string]any {
	return map[string]any{
		"revision": 2,
		"scenarios": []any{
			map[string]any{"scenarioId": "balance-after", "interface": "The file ledger/balance.txt holds the balance as plain text.", "testMethod": "Read ledger/balance.txt with node:fs and compare it to after."},
			map[string]any{"scenarioId": "notes-kept", "interface": "The file ledger/notes.md keeps its text.", "testMethod": "Read ledger/notes.md with node:fs and compare it to notes."},
		},
		"notes":     "Both scenarios read plain files; no dependency is needed.",
		"createdAt": 1,
	}
}

// changedLedger is the candidate a build left: the balance changed, and a file only the change holds.
func changedLedger() []any {
	return []any{
		map[string]any{"path": "ledger/balance.txt", "content": "after", "encoding": "utf8", "executable": false},
		map[string]any{"path": "ledger/extra.md", "content": "CHANGED-ONLY-MARKER", "encoding": "utf8", "executable": false},
	}
}

func passedBalance(node string) []any {
	return []any{merge(balanceCheck(node), map[string]any{"exitCode": 0, "status": "passed", "durationMs": 1, "summary": "Registered check exited with code 0."})}
}

// hidden is what the evaluator must never receive: the request, decisions, other repository files, the change
// and digests.
func hidden(t *testing.T, node string) []string {
	changes := decode[[]contract.Change](t, changedLedger())
	checks := decode[[]contract.CandidateCheck](t, passedBalance(node))
	changeDigest, _ := workflowartifacts.Fingerprint(changes)
	checkDigest, _ := workflowartifacts.Fingerprint(checks)
	return []string{
		"Change the balance", "REQUEST-BODY-MARKER", "DECISION-TITLE-MARKER", "DECISION-BODY-MARKER", "VERIFICATION-MARKER",
		"ledger/hidden.md", "REPOSITORY-ONLY-TEXT", "ledger/extra.md", "CHANGED-ONLY-MARKER", phaseSHA,
		digest("before"), digest("notes"), digest("REPOSITORY-ONLY-TEXT"), changeDigest, checkDigest,
	}
}

// phaseWork is the work of one phase; an empty phase sends none.
func phaseWork(t *testing.T, node, phase string) contract.RuntimeWorkInput {
	evaluating := phase == "evaluate"
	rounds, changes, checks := 0, []any{}, []any{}
	if evaluating {
		rounds, changes, checks = 1, changedLedger(), passedBalance(node)
	}
	work := map[string]any{
		"run": merge(entity("phase-work"), map[string]any{
			"kind": "change", "requestId": "request-1", "logicalKey": "phases", "actorId": "actor", "originalActorId": "actor",
			"resumedBy": []any{}, "status": "running", "stage": "change", "reason": nil, "sourceSha": phaseSHA,
			"baselineId": "baseline", "ontologyId": nil,
			"profile": merge(entity("profile"), map[string]any{
				"name": "Phases", "checks": []any{balanceCheck(node)}, "requiredCi": []any{},
				"limits": map[string]any{"activeMs": 60_000, "rounds": 3}, "stages": []any{"change"}, "harnessInstructions": "",
				"extensions": []any{}, "compatible": true, "validated": true, "parentId": nil,
				// A modifying round would run these before Codex; the plan and evaluation phases never do.
				"factory": map[string]any{"hooks": map[string]any{"afterCreate": "touch hook-ran", "beforeRun": "touch hook-ran"}},
			}),
			"decisionIds": []any{}, "decisionRevisions": []any{}, "basis": "fixture", "activeMs": 0, "rounds": rounds,
			"activeSince": 1, "cancelRequested": false, "predecessorId": nil, "changes": changes, "checks": checks,
			"attempts": []any{}, "model": nil, "toolVersion": nil, "usage": nil, "resultId": nil,
			"execution": map[string]any{"stallMs": 300_000, "readTimeoutMs": 5_000, "maxTurns": 1},
		}),
		"remainingMs": 60_000,
		"project": merge(entity("project"), map[string]any{
			"name": "Phases", "status": "active", "profileId": "profile", "baselineId": "baseline", "ontologyEnabled": false, "authorityEpoch": 1,
		}),
		"snapshot": map[string]any{"sha": phaseSHA, "complete": true, "files": []any{
			snapshotFile("ledger/balance.txt", "before"), snapshotFile("ledger/notes.md", "notes"), snapshotFile("ledger/hidden.md", "REPOSITORY-ONLY-TEXT"),
		}},
		"request": map[string]any{"title": "Change the balance", "body": "REQUEST-BODY-MARKER"},
		// The runner only reads the frozen scope's scenarios.
		"analysis":        map[string]any{"workScope": map[string]any{"scenarios": phaseScenarios(node)}},
		"decisions":       []any{map[string]any{"title": "DECISION-TITLE-MARKER", "body": "DECISION-BODY-MARKER", "verification": []any{"VERIFICATION-MARKER"}}},
		"ontology":        nil,
		"previousFailure": nil,
	}
	if phase != "" {
		work["phase"] = phase
	}
	if phase != "plan" {
		work["plan"] = phasePlan()
	}
	return decode[contract.RuntimeWorkInput](t, work)
}

// modelCall is one one-shot invocation of a phase harness, with the files its workspace held.
type modelCall struct {
	workspace string
	opts      codexCall
	files     []string
}

// modelAction answers one one-shot invocation: a structured answer, or a process result itself.
type modelAction func(call modelCall) any

// phaseHarness is a runner whose one-shot invocations follow actions, whose modifying session writes after
// into the balance, and whose commands run on the host.
type phaseHarness struct {
	*harness
	mu       sync.Mutex
	calls    []modelCall
	events   []string
	commands []phaseCommand
	turns    []string
}

type phaseCommand struct {
	workspace string
	argv      []string
	balance   *string
}

func newPhaseHarness(t *testing.T, actions []modelAction, workspaceCache string) *phaseHarness {
	t.Helper()
	return newPhaseHarnessWith(t, actions, harnessOptions{workspaceCache: workspaceCache})
}

// newPhaseHarnessWith is newPhaseHarness over a runner made with options.
func newPhaseHarnessWith(t *testing.T, actions []modelAction, options harnessOptions) *phaseHarness {
	t.Helper()
	f := &phaseHarness{harness: newHarness(t, options)}
	f.iso.codexFn = func(ctx context.Context, call codexCall) (process.Result, error) {
		model := modelCall{workspace: call.workspace, opts: call, files: listing(t, call.workspace)}
		f.mu.Lock()
		index := len(f.calls)
		f.calls = append(f.calls, model)
		f.mu.Unlock()
		if index >= len(actions) {
			t.Errorf("unexpected model invocation %d", index+1)
			return process.Result{}, os.ErrInvalid
		}
		f.event("model:start")
		answer := actions[index](model)
		f.event("model:end")
		if result, ok := answer.(process.Result); ok {
			return result, nil
		}
		return oneShot(t, answer, 3, 5), nil
	}
	f.iso.sessionFn = inProcessAppServer(func(call inProcessTurn) (inProcessAnswer, error) {
		f.mu.Lock()
		f.turns = append(f.turns, call.text)
		f.mu.Unlock()
		write(t, filepath.Join(call.workspace, "ledger/balance.txt"), "after")
		return inProcessAnswer{answer: changeAnswer("Changed."), usage: usage(2, 1)}, nil
	})
	f.iso.commandFn = func(ctx context.Context, call commandCall) (process.Result, error) {
		f.event("command:" + call.argv[len(call.argv)-1])
		var balance *string
		if data, err := os.ReadFile(filepath.Join(call.workspace, "ledger/balance.txt")); err == nil {
			balance = pointer(string(data))
		}
		f.mu.Lock()
		f.commands = append(f.commands, phaseCommand{workspace: call.workspace, argv: call.argv, balance: balance})
		f.mu.Unlock()
		f.iso.record(call)
		return process.Run(ctx, call.argv[0], call.argv[1:], process.Options{Dir: call.workspace, Timeout: call.opts.Timeout})
	}
	return f
}

func (f *phaseHarness) event(name string) {
	f.mu.Lock()
	f.events = append(f.events, name)
	f.mu.Unlock()
}

func (f *phaseHarness) balances() []any {
	var out []any
	for _, command := range f.commands {
		if command.balance == nil {
			out = append(out, nil)
		} else {
			out = append(out, *command.balance)
		}
	}
	return out
}

const (
	balanceProbe = "process.exit(require(\"node:fs\").readFileSync(\"ledger/balance.txt\",\"utf8\")===\"after\"?0:1)\n"
	notesProbe   = "process.exit(require(\"node:fs\").readFileSync(\"ledger/notes.md\",\"utf8\")===\"notes\"?0:1)\n"
)

func probeCommand(node, name string) []any { return []any{node, ".milo-evaluation/" + name} }

// writeProbes is the first evaluation of a plan revision: one probe per scenario under its evaluation directory.
func writeProbes(t *testing.T, node string) modelAction {
	return func(call modelCall) any {
		write(t, filepath.Join(call.workspace, ".milo-evaluation/balance.cjs"), balanceProbe)
		write(t, filepath.Join(call.workspace, ".milo-evaluation/notes.cjs"), notesProbe)
		return map[string]any{"probes": []any{
			map[string]any{"scenarioId": "balance-after", "paths": []any{".milo-evaluation/balance.cjs"}, "command": probeCommand(node, "balance.cjs")},
			map[string]any{"scenarioId": "notes-kept", "paths": []any{".milo-evaluation/notes.cjs"}, "command": probeCommand(node, "notes.cjs")},
		}}
	}
}

func fixedProbes(node string) []any {
	return []any{
		map[string]any{"scenarioId": "balance-after", "files": []any{map[string]any{"path": ".milo-evaluation/balance.cjs", "content": balanceProbe}}, "command": probeCommand(node, "balance.cjs")},
		map[string]any{"scenarioId": "notes-kept", "files": []any{map[string]any{"path": ".milo-evaluation/notes.cjs", "content": notesProbe}}, "command": probeCommand(node, "notes.cjs")},
	}
}

// unchangedBalance is the candidate an evaluation receives when the build did not change the balance.
func unchangedBalance(work contract.RuntimeWorkInput) contract.RuntimeWorkInput {
	work.Run.Changes = slices.DeleteFunc(slices.Clone(work.Run.Changes), func(change contract.RuntimeWorkInputRunChange) bool {
		return change.Path == "ledger/balance.txt"
	})
	return work
}

// planDocument is the evaluator's PLAN.json: the plan's scenarios with the approved wording, and no free text
// of the plan.
func planDocument(node string) map[string]any {
	scenarios := phaseScenarios(node)
	planned := phasePlan()["scenarios"].([]any)
	out := []any{}
	for _, item := range planned {
		plannedScenario := item.(map[string]any)
		for _, candidate := range scenarios {
			scenario := candidate.(map[string]any)
			if scenario["id"] == plannedScenario["scenarioId"] {
				out = append(out, map[string]any{
					"scenarioId": scenario["id"], "criterion": scenario["criterion"], "input": scenario["input"],
					"expectedOutcome": scenario["expectedOutcome"], "behavior": scenario["behavior"],
					"interface": plannedScenario["interface"], "testMethod": plannedScenario["testMethod"],
				})
			}
		}
	}
	return map[string]any{"scenarios": out}
}

func evaluationData(t *testing.T, prompt string) map[string]any {
	return parsed(t, after(prompt, "Evaluation (data):\n")).(map[string]any)
}

func fingerprint(t *testing.T, value any) string {
	t.Helper()
	digest, err := workflowartifacts.Fingerprint(value)
	if err != nil {
		t.Fatal(err)
	}
	return digest
}

func TestCarriesThePhaseThePlanAndTheEvaluationFeedbackOnTheWireAndReturnsAPlan(t *testing.T) {
	node := nodePath(t)
	work := tree(t, phaseWork(t, node, "build")).(map[string]any)
	// The runtime contract needs a complete analysis; this one has none.
	work["analysis"] = nil
	work["evaluationFeedback"] = "Store after, not before."
	valid := func(work map[string]any) error {
		return contract.Validate("runtimeInput", []byte(text(t, map[string]any{"kind": "perform", "work": work})))
	}
	if err := valid(work); err != nil {
		t.Fatalf("the phase input is refused: %v", err)
	}
	parsedInput := decode[contract.RuntimeInput](t, map[string]any{"kind": "perform", "work": work})
	matches(t, "work", parsedInput.Work, map[string]any{"phase": "build", "plan": phasePlan(), "evaluationFeedback": "Store after, not before."})
	if valid(merge(work, map[string]any{"phase": "review"})) == nil {
		t.Fatal("an unknown phase is accepted")
	}
	if valid(merge(work, map[string]any{"evaluationFeedback": strings.Repeat("x", 8001)})) == nil {
		t.Fatal("feedback over its bound is accepted")
	}
	planned := map[string]any{
		"candidate":      changeAnswer("Planned."),
		"plan":           map[string]any{"scenarios": phasePlan()["scenarios"], "notes": "", "scenarioProblems": []any{}},
		"model":          "fixture-model",
		"toolVersion":    codexVersion,
		"usage":          nil,
		"stalled":        true,
		"stalledProcess": "planning",
	}
	if err := contract.Validate("runtimeWorkResult", []byte(text(t, planned))); err != nil {
		t.Fatalf("a planned result is refused: %v", err)
	}
	result := decode[contract.RuntimeWorkResult](t, planned)
	equal(t, "plan", result.Plan, planned["plan"])
}

func TestPlansWithOneReadOnlyInvocationInAFreshCopyWithoutHooksOrTheCache(t *testing.T) {
	node := nodePath(t)
	cache := directory(t)
	var f *phaseHarness
	f = newPhaseHarness(t, []modelAction{func(call modelCall) any {
		if !call.opts.opts.ReadOnly {
			t.Error("the planner may write")
		}
		// The planner reports its quiet time to the work's watch; nothing times it for a stall.
		if call.opts.opts.Watch != f.watch {
			t.Error("the planner reports to another watch")
		}
		// The planner reads the fixed start point; no hook prepared it and it is not the request's cache.
		equal(t, "files", call.files, []string{"ledger/balance.txt", "ledger/hidden.md", "ledger/notes.md"})
		if strings.HasPrefix(call.workspace, cache) {
			t.Error("the planner works in the request's cache")
		}
		contains(t, "plan prompt", call.opts.opts.Input, "scenarioProblems")
		// The planner answers in the contract's plan answer schema, as the TypeScript runtime gives it.
		given, err := os.ReadFile(call.opts.opts.SchemaPath)
		if err != nil {
			t.Fatal(err)
		}
		want, _ := contract.AnswerSchema("planOutput")
		equal(t, "plan answer schema", parsed(t, string(given)), parsed(t, string(want)))
		payload := parsed(t, after(call.opts.opts.Input, "Plan input (data):\n"))
		scenarios := []any{}
		for _, item := range phaseScenarios(node) {
			s := item.(map[string]any)
			scenarios = append(scenarios, map[string]any{
				"id": s["id"], "criterion": s["criterion"], "input": s["input"], "expectedOutcome": s["expectedOutcome"],
				"behavior": s["behavior"], "source": s["source"], "verification": s["verification"],
			})
		}
		equal(t, "plan input", payload, map[string]any{
			"request": map[string]any{"title": "Change the balance", "body": "REQUEST-BODY-MARKER"},
			// The planner learns whether the request stated each scenario and how it is judged before merge.
			"scenarios": scenarios,
			"decisions": []any{map[string]any{
				"title": "DECISION-TITLE-MARKER", "body": "DECISION-BODY-MARKER", "verification": []any{"VERIFICATION-MARKER"}, "requiredScenarios": []any{},
			}},
			"previousPlan": nil, "evaluationFeedback": nil, "planRejection": nil, "repairEvidence": nil,
			// The language tools a test method may use besides the runtime image's; this profile declares none.
			"languageTools": map[string]any{},
		})
		padded := []any{}
		for _, item := range phasePlan()["scenarios"].([]any) {
			scenario := merge(item.(map[string]any))
			scenario["testMethod"] = " " + scenario["testMethod"].(string) + " "
			padded = append(padded, scenario)
		}
		return map[string]any{"scenarios": padded, "notes": phasePlan()["notes"], "scenarioProblems": []any{}}
	}}, cache)
	result := f.perform(phaseWork(t, node, "plan"))
	equal(t, "plan", result.Plan, map[string]any{"scenarios": phasePlan()["scenarios"], "notes": phasePlan()["notes"], "scenarioProblems": []any{}})
	candidate := tree(t, result.Candidate).(map[string]any)
	if _, ok := candidate["summary"].(string); !ok {
		t.Fatalf("candidate = %v", candidate)
	}
	delete(candidate, "summary")
	equal(t, "candidate", candidate, map[string]any{"kind": "change", "changes": []any{}, "checks": []any{}, "scopeChanged": false})
	equal(t, "usage", result.Usage, map[string]any{"inputTokens": 3, "outputTokens": 5})
	absent(t, result, "interrupted", "isolationViolated", "businessAssessment", "hooks", "workspace")
	// No hook, check or session ran, and the request's cache was neither used nor made.
	if len(f.iso.commands()) != 0 || len(f.iso.sessions()) != 0 {
		t.Fatalf("commands %d, sessions %d", len(f.iso.commands()), len(f.iso.sessions()))
	}
	equal(t, "cache", entries(t, cache), []string{})
	equal(t, "root", entries(t, f.root), []string{})
}

func TestGivesAReplanThePlanItRevisesTheFeedbackAndTheRepairEvidence(t *testing.T) {
	node := nodePath(t)
	input := phaseWork(t, node, "plan")
	input.Plan = contract.Of(decode[contract.EvaluationPlan](t, phasePlan()))
	input.EvaluationFeedback = contract.Of("Test the balance through its command instead.")
	input.Run.Changes = decode[[]contract.RuntimeWorkInputRunChange](t, changedLedger())
	f := newPhaseHarness(t, []modelAction{func(call modelCall) any {
		// The start point of a re-plan holds the change the control service accepted.
		if !slices.Contains(call.files, "ledger/extra.md") {
			t.Errorf("files = %v", call.files)
		}
		payload := parsed(t, after(call.opts.opts.Input, "Plan input (data):\n"))
		matches(t, "plan input", payload, map[string]any{
			"previousPlan": phasePlan(), "evaluationFeedback": "Test the balance through its command instead.",
		})
		return map[string]any{"scenarios": phasePlan()["scenarios"], "notes": "", "scenarioProblems": []any{}}
	}}, "")
	result := f.perform(input)
	equal(t, "scenarios", result.Plan.Scenarios, phasePlan()["scenarios"])
	// The plan phase echoes the change it planned from; it changes nothing.
	matches(t, "candidate", result.Candidate, map[string]any{"kind": "change", "changes": changedLedger()})
}

func TestReportsTheScenariosAPlannerSaysCannotRunAsApproved(t *testing.T) {
	node := nodePath(t)
	f := newPhaseHarness(t, []modelAction{func(modelCall) any {
		return map[string]any{
			"scenarios":        []any{phasePlan()["scenarios"].([]any)[1]},
			"notes":            "",
			"scenarioProblems": []any{map[string]any{"scenarioId": "balance-after", "reason": "The balance has no observable output."}},
		}
	}}, "")
	result := f.perform(phaseWork(t, node, "plan"))
	equal(t, "problems", result.Plan.ScenarioProblems, []any{map[string]any{"scenarioId": "balance-after", "reason": "The balance has no observable output."}})
}

func TestPlanIsAnIsolationViolationWithoutAPlanWhenThePlannerChangedItsWorkspace(t *testing.T) {
	node := nodePath(t)
	f := newPhaseHarness(t, []modelAction{func(call modelCall) any {
		write(t, filepath.Join(call.workspace, "ledger/balance.txt"), "written by the planner")
		return map[string]any{"scenarios": phasePlan()["scenarios"], "notes": "", "scenarioProblems": []any{}}
	}}, "")
	result := f.perform(phaseWork(t, node, "plan"))
	matches(t, "result", result, map[string]any{"interrupted": true, "isolationViolated": true})
	absent(t, result, "plan")
	matches(t, "candidate", result.Candidate, map[string]any{"kind": "change", "changes": []any{}})
}

func TestFinishesWithoutAPlanNotInterruptedWhenThePlannerAnswersOutsideThePlanSchema(t *testing.T) {
	node := nodePath(t)
	f := newPhaseHarness(t, []modelAction{func(modelCall) any { return map[string]any{"scenarios": phasePlan()["scenarios"]} }}, "")
	result := f.perform(phaseWork(t, node, "plan"))
	absent(t, result, "interrupted", "stalled", "plan", "isolationViolated")
}

func TestStallsAsAPlanningProcessWhenThePlannerWritesNothingForTheStallPeriod(t *testing.T) {
	node := nodePath(t)
	f := newPhaseHarness(t, []modelAction{func(modelCall) any { return stalledProcess }}, "")
	result := f.perform(phaseWork(t, node, "plan"))
	matches(t, "result", result, map[string]any{"stalled": true, "stalledProcess": "planning", "usage": nil})
	absent(t, result, "plan", "interrupted")
}

func TestBuildsFromTheAdoptedPlanAndRunsNoEvaluation(t *testing.T) {
	for _, phase := range []string{"", "build"} {
		t.Run("phase "+phase, func(t *testing.T) {
			node := nodePath(t)
			input := phaseWork(t, node, phase)
			input.Run.Profile.Factory = nil
			input.EvaluationFeedback = contract.Of("The balance still reads before.")
			// Even probes in the input never reach the build.
			input.EvaluationProbes = decode[[]contract.EvaluationProbe](t, fixedProbes(node))
			f := newPhaseHarness(t, nil, "")
			result := f.perform(input)
			if len(f.iso.codexes()) != 0 {
				t.Fatal("a one-shot model ran")
			}
			absent(t, result, "businessAssessment")
			matches(t, "candidate", result.Candidate, map[string]any{
				"kind":    "change",
				"changes": []any{map[string]any{"path": "ledger/balance.txt", "content": "after"}},
				"checks":  []any{map[string]any{"name": "balance", "status": "passed"}},
			})
			if len(f.turns) != 1 {
				t.Fatalf("turns = %d", len(f.turns))
			}
			prompt := f.turns[0]
			context := parsed(t, after(prompt, "Fixed context (data):\n"))
			plan := phasePlan()
			matches(t, "context", context, map[string]any{
				"adoptedPlan":        map[string]any{"revision": plan["revision"], "notes": plan["notes"], "scenarios": plan["scenarios"]},
				"evaluationFeedback": "The balance still reads before.",
			})
			notContains(t, "prompt", prompt, ".milo-evaluation", "readFileSync")
		})
	}
}

func TestGivesTheWriterOnlyThePlanThenRunsItsProbesOnTheBaseAndTheCandidateAfterItEnded(t *testing.T) {
	node := nodePath(t)
	cache := directory(t)
	input := phaseWork(t, node, "evaluate")
	analysis, _ := input.Analysis.Get()
	var received any
	var f *phaseHarness
	f = newPhaseHarness(t, []modelAction{func(call modelCall) any {
		// The writer's workspace holds the plan and nothing of the repository or the candidate.
		equal(t, "files", call.files, []string{"PLAN.json"})
		if call.opts.opts.ReadOnly {
			t.Error("the writer cannot write its probes")
		}
		if call.opts.opts.Watch != f.watch {
			t.Error("the writer reports to another watch")
		}
		content := read(t, filepath.Join(call.workspace, "PLAN.json"))
		received = parsed(t, content)
		for _, value := range []string{call.opts.opts.Input, content} {
			notContains(t, "evaluator input", value, hidden(t, node)...)
			notContains(t, "evaluator input", value, f.root, fingerprint(t, analysis.WorkScope))
		}
		return writeProbes(t, node)(call)
	}}, cache)
	result := f.perform(input)
	equal(t, "plan document", received, planDocument(node))
	// Every probe ran only after the writer had ended: base first, then the candidate, each in a fresh copy.
	equal(t, "events", f.events, []string{
		"model:start", "model:end",
		"command:.milo-evaluation/balance.cjs", "command:.milo-evaluation/balance.cjs",
		"command:.milo-evaluation/notes.cjs", "command:.milo-evaluation/notes.cjs",
	})
	equal(t, "balances", f.balances(), []any{"before", "after", "before", "after"})
	workspaces := map[string]bool{}
	for _, command := range f.commands {
		workspaces[command.workspace] = true
		if command.workspace == f.calls[0].workspace || strings.HasPrefix(command.workspace, cache) || exists(command.workspace) {
			t.Fatalf("probe workspace %s", command.workspace)
		}
	}
	if len(workspaces) != 4 {
		t.Fatalf("workspaces = %d", len(workspaces))
	}
	probes := result.BusinessAssessment.Probes
	equal(t, "probes", probes, fixedProbes(node))
	equal(t, "assessment", result.BusinessAssessment, map[string]any{
		"sourceSha":    phaseSHA,
		"scopeDigest":  fingerprint(t, analysis.WorkScope),
		"changeDigest": fingerprint(t, runChanges(input.Run.Changes)),
		"checkDigest":  fingerprint(t, runChecks(input.Run.Checks)),
		"planRevision": 2,
		"probes":       probes,
		"receipts": []any{
			map[string]any{"scenarioId": "balance-after", "digest": fingerprint(t, probes[0]),
				"base":      map[string]any{"status": "failed", "exitCode": 1, "output": ""},
				"candidate": map[string]any{"status": "passed", "exitCode": 0, "output": ""}},
			map[string]any{"scenarioId": "notes-kept", "digest": fingerprint(t, probes[1]),
				"base":      map[string]any{"status": "passed", "exitCode": 0, "output": ""},
				"candidate": map[string]any{"status": "passed", "exitCode": 0, "output": ""}},
		},
	})
	// The receipts prove every scenario: no judge ran and no choice is reported.
	if len(f.calls) != 1 || result.BusinessAssessment.Verdict != nil {
		t.Fatalf("calls %d, verdict %v", len(f.calls), result.BusinessAssessment.Verdict)
	}
	candidate := tree(t, result.Candidate).(map[string]any)
	if _, ok := candidate["summary"].(string); !ok {
		t.Fatalf("candidate = %v", candidate)
	}
	delete(candidate, "summary")
	equal(t, "candidate", candidate, map[string]any{"kind": "change", "changes": input.Run.Changes, "checks": input.Run.Checks, "scopeChanged": false})
	equal(t, "usage", result.Usage, map[string]any{"inputTokens": 3, "outputTokens": 5})
	// No hook ran, the session never started and the request's cache was neither used nor made.
	if len(f.iso.sessions()) != 0 {
		t.Fatal("a session started")
	}
	for _, command := range f.commands {
		if command.argv[0] != node {
			t.Fatalf("a command other than a probe ran: %v", command.argv)
		}
	}
	absent(t, result, "hooks", "workspace")
	equal(t, "cache", entries(t, cache), []string{})
	equal(t, "root", entries(t, f.root), []string{})
}

func TestWritesNothingWhenTheProbesAreFixedAndRunsNoModelWhenTheirReceiptsProveEveryScenario(t *testing.T) {
	node := nodePath(t)
	input := phaseWork(t, node, "evaluate")
	input.EvaluationProbes = decode[[]contract.EvaluationProbe](t, fixedProbes(node))
	f := newPhaseHarness(t, nil, "")
	result := f.perform(input)
	if len(f.iso.codexes()) != 0 {
		t.Fatal("a model ran")
	}
	equal(t, "balances", f.balances(), []any{"before", "after", "before", "after"})
	probes := fixedProbes(node)
	matches(t, "assessment", result.BusinessAssessment, map[string]any{
		"planRevision": 2,
		"probes":       probes,
		"receipts": []any{
			map[string]any{"scenarioId": "balance-after", "digest": fingerprint(t, decode[contract.EvaluationProbe](t, probes[0]))},
			map[string]any{"scenarioId": "notes-kept", "digest": fingerprint(t, decode[contract.EvaluationProbe](t, probes[1]))},
		},
	})
	if result.BusinessAssessment.Verdict != nil {
		t.Fatal("a verdict without a judge")
	}
	equal(t, "usage", result.Usage, map[string]any{"inputTokens": 0, "outputTokens": 0})
}

func TestAsksAReadOnlyJudgeWithThePlanAndTheReceiptsOnlyWhenTheyDoNotProveEveryScenario(t *testing.T) {
	node := nodePath(t)
	input := unchangedBalance(phaseWork(t, node, "evaluate"))
	input.EvaluationProbes = decode[[]contract.EvaluationProbe](t, fixedProbes(node))
	f := newPhaseHarness(t, []modelAction{func(call modelCall) any {
		if !call.opts.opts.ReadOnly {
			t.Error("the judge may write")
		}
		// The probe copies are gone; the judge's workspace holds the plan and the probes alone.
		equal(t, "files", call.files, []string{".milo-evaluation/balance.cjs", ".milo-evaluation/notes.cjs", "PLAN.json"})
		notContains(t, "judge prompt", call.opts.opts.Input, hidden(t, node)...)
		data := evaluationData(t, call.opts.opts.Input)
		equal(t, "plan", data["plan"], planDocument(node))
		// Each receipt reaches the judge as its status and exit code; what a probe printed never does.
		equal(t, "observations", data["observations"], []any{
			map[string]any{
				"scenarioId": "balance-after",
				"probe":      map[string]any{"files": []any{".milo-evaluation/balance.cjs"}, "command": probeCommand(node, "balance.cjs")},
				"receipts":   map[string]any{"base": map[string]any{"status": "failed", "exitCode": 1}, "candidate": map[string]any{"status": "failed", "exitCode": 1}},
				"evidence":   "failed",
			},
			map[string]any{
				"scenarioId": "notes-kept",
				"probe":      map[string]any{"files": []any{".milo-evaluation/notes.cjs"}, "command": probeCommand(node, "notes.cjs")},
				"receipts":   map[string]any{"base": map[string]any{"status": "passed", "exitCode": 0}, "candidate": map[string]any{"status": "passed", "exitCode": 0}},
				"evidence":   "executed",
			},
		})
		return map[string]any{"next": "rebuild", "feedback": "The balance still reads before; store after."}
	}}, "")
	result := f.perform(input)
	if index := slices.Index(f.events, "model:start"); index != 4 {
		t.Fatalf("the judge started at %d: %v", index, f.events)
	}
	equal(t, "verdict", result.BusinessAssessment.Verdict, map[string]any{"next": "rebuild", "feedback": "The balance still reads before; store after."})
	statuses := []any{}
	for _, receipt := range result.BusinessAssessment.Receipts {
		statuses = append(statuses, string(receipt.Candidate.Status))
	}
	equal(t, "candidate statuses", statuses, []any{"failed", "passed"})
	equal(t, "usage", result.Usage, map[string]any{"inputTokens": 3, "outputTokens": 5})
}

func TestGivesTheJudgeEachProbesStatusAndExitCodeNeverWhatAProbePrinted(t *testing.T) {
	node := nodePath(t)
	// A probe whose failure output carries the candidate's own code and a changed path the plan never names,
	// as a traceback through a changed file does.
	leaking := "const fs = require(\"node:fs\")\n" +
		"try { console.error(\"at ledger/extra.md: \" + fs.readFileSync(\"ledger/extra.md\", \"utf8\")) } catch {}\n" +
		"process.exit(1)\n"
	input := phaseWork(t, node, "evaluate")
	probes := fixedProbes(node)
	first := merge(probes[0].(map[string]any))
	first["files"] = []any{map[string]any{"path": ".milo-evaluation/balance.cjs", "content": leaking}}
	input.EvaluationProbes = decode[[]contract.EvaluationProbe](t, []any{first, probes[1]})
	f := newPhaseHarness(t, []modelAction{func(modelCall) any {
		return map[string]any{"next": "rebuild", "feedback": "The balance still reads before; store after."}
	}}, "")
	result := f.perform(input)
	if len(f.calls) != 1 {
		t.Fatalf("calls = %d", len(f.calls))
	}
	judged := f.calls[0].opts.opts.Input
	notContains(t, "judge prompt", judged, hidden(t, node)...)
	receipts := []any{}
	for _, observation := range evaluationData(t, judged)["observations"].([]any) {
		receipts = append(receipts, observation.(map[string]any)["receipts"])
	}
	equal(t, "receipts", receipts, []any{
		map[string]any{"base": map[string]any{"status": "failed", "exitCode": 1}, "candidate": map[string]any{"status": "failed", "exitCode": 1}},
		map[string]any{"base": map[string]any{"status": "passed", "exitCode": 0}, "candidate": map[string]any{"status": "passed", "exitCode": 0}},
	})
	// What the probe printed stays the runner's receipt for the control service.
	contains(t, "receipt output", result.BusinessAssessment.Receipts[0].Candidate.Output, "at ledger/extra.md: CHANGED-ONLY-MARKER")
	if result.BusinessAssessment.Verdict == nil || result.BusinessAssessment.Verdict.Next != "rebuild" {
		t.Fatalf("verdict = %v", result.BusinessAssessment.Verdict)
	}
}

func TestReportsNoChoiceWhenTheJudgeAnswersOutsideTheVerdictSchema(t *testing.T) {
	node := nodePath(t)
	input := unchangedBalance(phaseWork(t, node, "evaluate"))
	input.EvaluationProbes = decode[[]contract.EvaluationProbe](t, fixedProbes(node))
	f := newPhaseHarness(t, []modelAction{func(modelCall) any { return map[string]any{"next": "pass", "feedback": "It passed."} }}, "")
	result := f.perform(input)
	if len(f.calls) != 1 {
		t.Fatalf("calls = %d", len(f.calls))
	}
	absent(t, result, "interrupted")
	matches(t, "assessment", result.BusinessAssessment, map[string]any{"probes": fixedProbes(node)})
	if len(result.BusinessAssessment.Receipts) != 2 || result.BusinessAssessment.Verdict != nil {
		t.Fatalf("assessment = %s", text(t, result.BusinessAssessment))
	}
}

func TestJudgesTheFirstEvaluationTooAfterItsOwnProbesRan(t *testing.T) {
	node := nodePath(t)
	input := unchangedBalance(phaseWork(t, node, "evaluate"))
	f := newPhaseHarness(t, []modelAction{writeProbes(t, node), func(call modelCall) any {
		if !call.opts.opts.ReadOnly {
			t.Error("the judge may write")
		}
		equal(t, "files", call.files, []string{".milo-evaluation/balance.cjs", ".milo-evaluation/notes.cjs", "PLAN.json"})
		return map[string]any{"next": "replan", "feedback": "Read the balance through its command instead of the file."}
	}}, "")
	result := f.perform(input)
	equal(t, "events", f.events, []string{
		"model:start", "model:end",
		"command:.milo-evaluation/balance.cjs", "command:.milo-evaluation/balance.cjs",
		"command:.milo-evaluation/notes.cjs", "command:.milo-evaluation/notes.cjs",
		"model:start", "model:end",
	})
	if result.BusinessAssessment.Verdict == nil || result.BusinessAssessment.Verdict.Next != "replan" {
		t.Fatalf("verdict = %v", result.BusinessAssessment.Verdict)
	}
	equal(t, "usage", result.Usage, map[string]any{"inputTokens": 6, "outputTokens": 10})
}

func TestGivesNoEvaluationAtAllWhenTheWriterAnswersOutsideTheProbeSchema(t *testing.T) {
	node := nodePath(t)
	f := newPhaseHarness(t, []modelAction{func(modelCall) any {
		return map[string]any{"probes": []any{map[string]any{"scenarioId": "balance-after"}}}
	}}, "")
	result := f.perform(phaseWork(t, node, "evaluate"))
	if len(f.calls) != 1 || len(f.commands) != 0 {
		t.Fatalf("calls %d, commands %d", len(f.calls), len(f.commands))
	}
	absent(t, result, "interrupted")
	// Missing probes never read as scenarios no plan could execute.
	absent(t, result, "businessAssessment")
}

func TestIsAnIsolationViolationWithoutAnAssessmentWhenTheWriterWritesOutsideItsDirectory(t *testing.T) {
	for _, target := range []string{"a file beside the plan", "the plan file"} {
		t.Run(target, func(t *testing.T) {
			node := nodePath(t)
			f := newPhaseHarness(t, []modelAction{func(call modelCall) any {
				answer := writeProbes(t, node)(call)
				name := "ledger.txt"
				if target == "the plan file" {
					name = "PLAN.json"
				}
				write(t, filepath.Join(call.workspace, name), "written outside the evaluation directory")
				return answer
			}}, "")
			result := f.perform(phaseWork(t, node, "evaluate"))
			matches(t, "result", result, map[string]any{"interrupted": true, "isolationViolated": true})
			absent(t, result, "businessAssessment")
			if len(f.commands) != 0 {
				t.Fatal("a probe ran")
			}
		})
	}
}

func TestStallsAsAnEvaluatingProcessWithoutAnAssessmentWhenTheWriterWritesNothing(t *testing.T) {
	node := nodePath(t)
	f := newPhaseHarness(t, []modelAction{func(modelCall) any { return stalledProcess }}, "")
	result := f.perform(phaseWork(t, node, "evaluate"))
	matches(t, "result", result, map[string]any{"stalled": true, "stalledProcess": "evaluating", "usage": nil})
	absent(t, result, "businessAssessment", "interrupted")
	if len(f.commands) != 0 {
		t.Fatal("a probe ran")
	}
}

func TestStallsAsAnEvaluatingProcessWhenTheJudgeWritesNothingKeepingTheProbesAndTheirReceipts(t *testing.T) {
	node := nodePath(t)
	input := unchangedBalance(phaseWork(t, node, "evaluate"))
	input.EvaluationProbes = decode[[]contract.EvaluationProbe](t, fixedProbes(node))
	f := newPhaseHarness(t, []modelAction{func(modelCall) any { return stalledProcess }}, "")
	result := f.perform(input)
	if len(f.commands) != 4 {
		t.Fatalf("commands = %d", len(f.commands))
	}
	matches(t, "result", result, map[string]any{"stalled": true, "stalledProcess": "evaluating", "usage": nil})
	// The plan revision keeps the probes its first evaluation wrote; the stall gives no choice.
	matches(t, "assessment", result.BusinessAssessment, map[string]any{"planRevision": 2, "probes": fixedProbes(node)})
	if len(result.BusinessAssessment.Receipts) != 2 || result.BusinessAssessment.Verdict != nil {
		t.Fatalf("assessment = %s", text(t, result.BusinessAssessment))
	}
}

func TestRefusesAnEvaluationWithoutAPlanOrApprovedWordingBeforeAnyProcessStarts(t *testing.T) {
	for _, fault := range []string{"no adopted plan", "a plan scenario without approved wording"} {
		t.Run(fault, func(t *testing.T) {
			node := nodePath(t)
			input := phaseWork(t, node, "evaluate")
			if fault == "no adopted plan" {
				input.Plan = contract.Null[contract.EvaluationPlan]()
			} else {
				plan, _ := input.Plan.Get()
				plan.Scenarios = append(plan.Scenarios, contract.PlannedScenario{ScenarioID: "unknown", Interface: "None.", TestMethod: "None."})
				input.Plan = contract.Of(plan)
			}
			f := newPhaseHarness(t, nil, "")
			if code := f.performErr(nil, input); code != contract.InvalidInput {
				t.Fatalf("code = %s", code)
			}
			if len(f.iso.codexes()) != 0 || len(f.commands) != 0 {
				t.Fatal("a process started")
			}
		})
	}
}

func TestKeepsWhatAReplansPlannerWroteAboutTheCandidateFromTheNextEvaluationAndGivesItToTheBuild(t *testing.T) {
	node := nodePath(t)
	// A re-plan starts from the accepted candidate, so its planner reads the candidate's code and which files
	// it changed. A planner that describes them in its free-text notes:
	replan := phaseWork(t, node, "plan")
	replan.Plan = contract.Of(decode[contract.EvaluationPlan](t, phasePlan()))
	replan.EvaluationFeedback = contract.Of("Test the balance through its command instead.")
	replan.Run.Changes = decode[[]contract.RuntimeWorkInputRunChange](t, changedLedger())
	planner := newPhaseHarness(t, []modelAction{func(call modelCall) any {
		if !slices.Contains(call.files, "ledger/extra.md") {
			t.Errorf("files = %v", call.files)
		}
		candidateOnly := read(t, filepath.Join(call.workspace, "ledger/extra.md"))
		return map[string]any{
			"scenarios":        phasePlan()["scenarios"],
			"notes":            "Earlier builds changed ledger/balance.txt and ledger/extra.md, which holds: " + candidateOnly,
			"scenarioProblems": []any{},
		}
	}}, "")
	planned := planner.perform(replan)
	contains(t, "notes", planned.Plan.Notes, "CHANGED-ONLY-MARKER")
	adopted := contract.EvaluationPlan{Revision: 3, Scenarios: planned.Plan.Scenarios, Notes: planned.Plan.Notes, CreatedAt: 2}
	// The next evaluation writes its probes and, as they do not prove every scenario, asks the judge.
	evaluation := unchangedBalance(phaseWork(t, node, "evaluate"))
	evaluation.Plan = contract.Of(adopted)
	planFile := ""
	evaluator := newPhaseHarness(t, []modelAction{
		func(call modelCall) any {
			equal(t, "files", call.files, []string{"PLAN.json"})
			planFile = read(t, filepath.Join(call.workspace, "PLAN.json"))
			return writeProbes(t, node)(call)
		},
		func(modelCall) any {
			return map[string]any{"next": "rebuild", "feedback": "The balance still reads before; store after."}
		},
	}, "")
	result := evaluator.perform(evaluation)
	if len(evaluator.calls) != 2 || result.BusinessAssessment.Verdict == nil || result.BusinessAssessment.Verdict.Next != "rebuild" {
		t.Fatalf("calls %d, assessment %s", len(evaluator.calls), text(t, result.BusinessAssessment))
	}
	writerPrompt, judgePrompt := evaluator.calls[0].opts.opts.Input, evaluator.calls[1].opts.opts.Input
	for _, value := range []string{planFile, writerPrompt, judgePrompt} {
		notContains(t, "evaluator input", value, hidden(t, node)...)
		notContains(t, "evaluator input", value, "Earlier builds changed")
	}
	// The evaluator receives the plan's scenarios, interfaces and test methods, and no free text.
	document := planDocument(node)
	equal(t, "plan file", parsed(t, planFile), document)
	equal(t, "judged plan", evaluationData(t, judgePrompt)["plan"], document)
	// The build, which works on the candidate anyway, still receives the notes.
	build := phaseWork(t, node, "build")
	build.Plan = contract.Of(adopted)
	build.Run.Profile.Factory = nil
	builder := newPhaseHarness(t, nil, "")
	builder.perform(build)
	context := parsed(t, after(builder.turns[0], "Fixed context (data):\n"))
	matches(t, "context", context, map[string]any{"adoptedPlan": map[string]any{"notes": adopted.Notes}})
}

// The stalls of an evaluation and a plan, with the conductor's watch.

func stallWork(t *testing.T, node string) contract.RuntimeWorkInput {
	check := map[string]any{"name": "answer", "command": []any{node, "-e", "process.exit(0)"}}
	return decode[contract.RuntimeWorkInput](t, map[string]any{
		"run": merge(entity("stall-work"), map[string]any{
			"kind": "change", "requestId": nil, "logicalKey": "stall", "actorId": "actor", "originalActorId": "actor",
			"resumedBy": []any{}, "status": "running", "stage": "change", "reason": nil, "sourceSha": strings.Repeat("a", 40),
			"baselineId": "baseline", "ontologyId": nil,
			"profile": merge(entity("profile"), map[string]any{
				"name": "Stall", "checks": []any{check}, "requiredCi": []any{}, "limits": map[string]any{"activeMs": 60_000, "rounds": 3},
				"stages": []any{"change"}, "harnessInstructions": "", "extensions": []any{}, "compatible": true, "validated": true, "parentId": nil,
			}),
			"decisionIds": []any{}, "decisionRevisions": []any{}, "basis": "fixture", "activeMs": 0, "rounds": 1, "activeSince": 1,
			"cancelRequested": false, "predecessorId": nil, "changes": []any{}, "checks": []any{}, "attempts": []any{},
			"model": nil, "toolVersion": nil, "usage": nil, "resultId": nil,
			"execution": map[string]any{"stallMs": 300_000, "readTimeoutMs": 5_000, "maxTurns": 1},
		}),
		"remainingMs": 60_000,
		"project": merge(entity("project"), map[string]any{
			"name": "Stall", "status": "active", "profileId": "profile", "baselineId": "baseline", "ontologyEnabled": false, "authorityEpoch": 1,
		}),
		"snapshot": map[string]any{"sha": strings.Repeat("a", 40), "complete": true, "files": []any{snapshotFile("answer.txt", "before")}},
		"request":  map[string]any{"title": "Change the answer", "body": "Write after."},
		// The runner only reads the frozen scope's scenarios.
		"analysis": map[string]any{"workScope": map[string]any{"scenarios": []any{map[string]any{
			"id": "scenario-1", "criterion": "The answer is after.", "input": "Read answer.txt.", "expectedOutcome": "after",
			"behavior": "changed", "ruleIds": []any{}, "handoffIds": []any{}, "checkRefs": []any{}, "evidence": []any{},
		}}}},
		"plan": map[string]any{"revision": 1, "scenarios": []any{map[string]any{
			"scenarioId": "scenario-1", "interface": "answer.txt holds the answer.", "testMethod": "Read answer.txt and compare it to after.",
		}}, "notes": "", "createdAt": 1},
		"decisions": []any{}, "ontology": nil, "previousFailure": nil,
	})
}

// stallHarness is a runner whose one-shot invocations all stall, whose session writes after into the answer
// and whose commands run on the host.
func stallHarness(t *testing.T) *harness {
	t.Helper()
	h := newHarness(t, harnessOptions{})
	h.iso.codexFn = func(context.Context, codexCall) (process.Result, error) { return stalledProcess, nil }
	h.iso.sessionFn = inProcessAppServer(func(call inProcessTurn) (inProcessAnswer, error) {
		write(t, filepath.Join(call.workspace, "answer.txt"), "after")
		return inProcessAnswer{answer: changeAnswer("Changed."), usage: usage(2, 1)}, nil
	})
	h.iso.commandFn = func(ctx context.Context, call commandCall) (process.Result, error) {
		h.iso.record(call)
		return process.Run(ctx, call.argv[0], call.argv[1:], process.Options{Dir: call.workspace, Timeout: call.opts.Timeout})
	}
	return h
}

func (h *harness) performAny(work contract.RuntimeWorkInput) *contract.RuntimeWorkResult {
	h.t.Helper()
	result, err := h.run(nil, contract.RuntimeInput{Kind: contract.Perform, Work: &work})
	if err != nil || result.Work == nil {
		h.t.Fatalf("run: %v", err)
	}
	return result.Work
}

func TestReturnsTheChangeAndItsChecksWithoutAnyEvaluationEvenWithAScopeAndAnAdoptedPlan(t *testing.T) {
	node := nodePath(t)
	f := stallHarness(t)
	result := f.performAny(stallWork(t, node))
	if len(f.iso.codexes()) != 0 {
		t.Fatal("a one-shot model ran")
	}
	absent(t, result, "stalled", "businessAssessment")
	matches(t, "candidate", result.Candidate, map[string]any{
		"kind": "change", "changes": []any{map[string]any{"path": "answer.txt", "content": "after"}}, "checks": []any{map[string]any{"status": "passed"}},
	})
}

var stallChanges = []any{map[string]any{"path": "answer.txt", "content": "after", "encoding": "utf8", "executable": false}}

func TestStallsTheEvaluationPhaseWhenItsProbeWriterStallsWithNeitherProbesNorAnAssessment(t *testing.T) {
	node := nodePath(t)
	f := stallHarness(t)
	input := stallWork(t, node)
	input.Phase = pointer(contract.Evaluate)
	input.Run.Changes = decode[[]contract.RuntimeWorkInputRunChange](t, stallChanges)
	result := f.performAny(input)
	codexes := f.iso.codexes()
	if len(codexes) != 1 || codexes[0].opts.ReadOnly || codexes[0].opts.Watch != f.watch {
		t.Fatalf("writer invocations = %d", len(codexes))
	}
	// The writer is the evaluating process; no probe ran after it.
	matches(t, "result", result, map[string]any{"stalled": true, "stalledProcess": "evaluating", "usage": nil})
	absent(t, result, "businessAssessment")
	if len(f.iso.commands()) != 0 || len(f.iso.sessions()) != 0 {
		t.Fatal("a probe or a session ran")
	}
	matches(t, "candidate", result.Candidate, map[string]any{"kind": "change", "changes": stallChanges})
}

func TestStallsTheEvaluationPhaseWhenItsJudgeStallsAfterTheProbesRan(t *testing.T) {
	node := nodePath(t)
	f := stallHarness(t)
	// The fixed probe fails on both sides, so the receipts prove nothing and the judge runs.
	probes := []any{map[string]any{
		"scenarioId": "scenario-1",
		"files":      []any{map[string]any{"path": ".milo-evaluation/fail.cjs", "content": "process.exit(1)\n"}},
		"command":    []any{node, ".milo-evaluation/fail.cjs"},
	}}
	input := stallWork(t, node)
	input.Phase = pointer(contract.Evaluate)
	input.Run.Changes = decode[[]contract.RuntimeWorkInputRunChange](t, stallChanges)
	input.EvaluationProbes = decode[[]contract.EvaluationProbe](t, probes)
	result := f.performAny(input)
	codexes := f.iso.codexes()
	if len(f.iso.commands()) != 2 || len(codexes) != 1 || !codexes[0].opts.ReadOnly || codexes[0].opts.Watch != f.watch {
		t.Fatalf("commands %d, judges %d", len(f.iso.commands()), len(codexes))
	}
	matches(t, "result", result, map[string]any{"stalled": true, "stalledProcess": "evaluating", "usage": nil})
	// The probes the plan revision fixed and their receipts stay; the stalled judge gives no choice.
	matches(t, "assessment", result.BusinessAssessment, map[string]any{"probes": probes})
	if len(result.BusinessAssessment.Receipts) != 1 || result.BusinessAssessment.Verdict != nil {
		t.Fatalf("assessment = %s", text(t, result.BusinessAssessment))
	}
}

func TestStallsThePlanPhaseAsAPlanningProcessWithoutAPlan(t *testing.T) {
	node := nodePath(t)
	f := stallHarness(t)
	input := stallWork(t, node)
	input.Phase = pointer(contract.Plan)
	input.Plan = contract.Null[contract.EvaluationPlan]()
	result := f.performAny(input)
	codexes := f.iso.codexes()
	if len(codexes) != 1 || !codexes[0].opts.ReadOnly || codexes[0].opts.Watch != f.watch {
		t.Fatalf("planner invocations = %d", len(codexes))
	}
	matches(t, "result", result, map[string]any{"stalled": true, "stalledProcess": "planning", "usage": nil})
	absent(t, result, "plan")
	if len(f.iso.commands()) != 0 {
		t.Fatal("a command ran")
	}
}

// stalledChecker runs a reviewed workflow whose writer hands its change to a read-only checker that stalls,
// and, with plant, also changes its workspace.
func stalledChecker(t *testing.T, plant bool) (*harness, *contract.RuntimeWorkResult) {
	node := nodePath(t)
	answerCheck := map[string]any{"name": "actual answer", "command": []any{node, "-e", `if(require("node:fs").readFileSync("answer.txt","utf8")!=="after")process.exit(1)`}}
	input := stallWork(t, node)
	input.Run.Profile.Checks = decode[[]contract.Check](t, []any{answerCheck})
	input.Run.Profile.Workflow = writerAndChecker(t, input.Run.Profile.Checks)
	input.Analysis = contract.Null[contract.RuntimeWorkInputAnalysis]()
	h := newHarness(t, harnessOptions{})
	h.iso.sessionFn = inProcessAppServer(func(call inProcessTurn) (inProcessAnswer, error) {
		write(t, filepath.Join(call.workspace, "answer.txt"), "after")
		return inProcessAnswer{answer: map[string]any{
			"candidate": map[string]any{"kind": "change", "changes": []any{}, "checks": []any{}, "summary": "Updated.", "scopeChanged": false},
			"artifacts": []any{map[string]any{"id": "writer_note", "summary": "answer.txt now contains after."}},
		}, usage: usage(3, 5)}, nil
	})
	// The checker's one-shot read-only process is stopped by a stall order: no output, its end confirmed.
	h.iso.codexFn = func(_ context.Context, call codexCall) (process.Result, error) {
		if plant {
			write(t, filepath.Join(call.workspace, "planted.txt"), "written by a read-only step")
		}
		return stalledProcess, nil
	}
	h.iso.commandFn = func(ctx context.Context, call commandCall) (process.Result, error) {
		h.iso.record(call)
		return process.Run(ctx, call.argv[0], call.argv[1:], process.Options{Dir: call.workspace, Timeout: call.opts.Timeout})
	}
	h.runner.opts.Readiness.ModelConfigured = false
	return h, h.perform(input)
}

func TestStallsTheRoundAsAnEvaluatingProcessKeepingTheWritersChange(t *testing.T) {
	f, result := stalledChecker(t, false)
	codexes := f.iso.codexes()
	if len(codexes) != 1 || !codexes[0].opts.ReadOnly || codexes[0].opts.Watch != f.watch {
		t.Fatalf("checker invocations = %d", len(codexes))
	}
	matches(t, "result", result, map[string]any{
		// The stalled round still reports what its finished writer step used, so the request's token count
		// stays known.
		"stalled": true, "stalledProcess": "evaluating", "usage": map[string]any{"inputTokens": 3, "outputTokens": 5},
		"candidate": map[string]any{"kind": "change", "changes": []any{map[string]any{"path": "answer.txt", "content": "after"}}, "checks": []any{}},
	})
	absent(t, result, "interrupted", "isolationViolated")
	// The stalled step ran none of its checks.
	if len(f.iso.commands()) != 0 {
		t.Fatal("a check ran")
	}
}

func TestIsAnIsolationViolationNotAStallWhenTheStalledStepAlsoChangedItsWorkspace(t *testing.T) {
	_, result := stalledChecker(t, true)
	matches(t, "result", result, map[string]any{
		"interrupted": true, "isolationViolated": true,
		"candidate": map[string]any{"kind": "change", "changes": []any{map[string]any{"path": "answer.txt", "content": "after"}}, "checks": []any{}},
	})
	absent(t, result, "stalled")
	notContains(t, "result", text(t, result), "read-only step")
}

// The in-process stand-in is an app-server session.
var _ codexappserver.Session = (*memorySession)(nil)
