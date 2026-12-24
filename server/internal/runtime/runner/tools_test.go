package runner

import (
	"context"
	"encoding/json"
	"errors"
	"net"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/runtime/factoryverification"
	"github.com/haandol/milo/server/internal/runtime/hooks"
	"github.com/haandol/milo/server/internal/runtime/languagetools"
	"github.com/haandol/milo/server/internal/runtime/process"
	"github.com/haandol/milo/server/internal/runtime/sandbox"
)

// The declared language tools of a round.

// toolCheck passes only when the declared tool `fakepy` is found on PATH and runs.
var toolCheck = contract.Check{Name: "runs with the declared tool", Command: []string{"fakepy", "-e", "process.exit(0)"}}

type toolWorkOptions struct {
	checks []contract.Check
	files  map[string]string
	order  []string
}

func toolWork(t *testing.T, factory map[string]any, options toolWorkOptions) contract.RuntimeWorkInput {
	checks := options.checks
	if checks == nil {
		checks = []contract.Check{toolCheck}
	}
	files := []any{snapshotFile("answer.txt", "before")}
	if options.files != nil {
		files = []any{}
		for _, path := range options.order {
			files = append(files, snapshotFile(path, options.files[path]))
		}
	}
	profile := merge(entity("profile"), map[string]any{
		"name": "Tools", "checks": checks, "requiredCi": []any{}, "limits": map[string]any{"activeMs": 60_000, "rounds": 3},
		"stages": []any{"change"}, "harnessInstructions": "", "extensions": []any{}, "compatible": true, "validated": true,
		"parentId": nil, "workflow": defaultChangeWorkflow(checks), "factory": factory,
	})
	return decode[contract.RuntimeWorkInput](t, map[string]any{
		"run": merge(entity("tools-work"), map[string]any{
			"kind": "change", "requestId": nil, "logicalKey": "tools", "actorId": "actor", "originalActorId": "actor", "resumedBy": []any{},
			"status": "running", "stage": "change", "reason": nil, "sourceSha": strings.Repeat("a", 40), "baselineId": "baseline",
			"ontologyId": nil, "profile": profile, "decisionIds": []any{}, "decisionRevisions": []any{}, "basis": "fixture",
			"activeMs": 0, "rounds": 1, "activeSince": 1, "cancelRequested": false, "predecessorId": nil, "changes": []any{},
			"checks": []any{}, "attempts": []any{}, "model": nil, "toolVersion": nil, "usage": nil, "resultId": nil,
			"execution": map[string]any{"stallMs": 300_000, "readTimeoutMs": 5_000, "maxTurns": 1},
		}),
		"remainingMs": 60_000,
		"project": merge(entity("project"), map[string]any{
			"name": "Tools", "status": "active", "profileId": "profile", "baselineId": "baseline", "ontologyEnabled": false, "authorityEpoch": 1,
		}),
		"snapshot":  map[string]any{"sha": strings.Repeat("a", 40), "complete": true, "files": files},
		"request":   map[string]any{"title": "Change the answer", "body": "Write after."},
		"decisions": []any{}, "ontology": nil, "previousFailure": nil,
	})
}

var balanceScenario = map[string]any{
	"id": "balance-after", "source": "request", "criterion": "The balance reads after.", "input": "Read the balance.",
	"expectedOutcome": "after", "behavior": "changed", "ruleIds": []any{}, "handoffIds": []any{}, "checkRefs": []any{}, "evidence": []any{},
	"verification": map[string]any{"source": "supplemented", "kind": "new_test", "detail": "balance.txt", "evidence": []any{}},
}

// toolEvaluation is an evaluation of a build that changed the balance, with its probe already fixed: it runs
// `fakepy`.
func toolEvaluation(t *testing.T, factory map[string]any) contract.RuntimeWorkInput {
	input := toolWork(t, factory, toolWorkOptions{files: map[string]string{"balance.txt": "before"}, order: []string{"balance.txt"}})
	input.Run.Changes = decode[[]contract.RuntimeWorkInputRunChange](t, []any{map[string]any{"path": "balance.txt", "content": "after", "encoding": "utf8"}})
	input.Phase = pointer(contract.Evaluate)
	input.Plan = contract.Of(decode[contract.EvaluationPlan](t, map[string]any{"revision": 1, "scenarios": []any{map[string]any{
		"scenarioId": "balance-after", "interface": "The file balance.txt holds the balance.", "testMethod": "Read balance.txt and compare it to after.",
	}}, "notes": "", "createdAt": 1}))
	input.Analysis = contract.Of(decode[contract.RuntimeWorkInputAnalysis](t, map[string]any{"workScope": map[string]any{"scenarios": []any{balanceScenario}}}))
	input.EvaluationProbes = decode[[]contract.EvaluationProbe](t, []any{map[string]any{
		"scenarioId": "balance-after",
		"files":      []any{map[string]any{"path": ".milo-evaluation/balance.js", "content": `process.exit(require("node:fs").readFileSync("balance.txt","utf8")==="after"?0:1)`}},
		"command":    []any{"fakepy", ".milo-evaluation/balance.js"},
	}})
	return input
}

// toolHarness runs on the host instead of in bubblewrap: the hook runner with the real supervisor proxy,
// everything else as it is, with the stand-in mise; a preview is only observed. Its session writes after.
func toolHarness(t *testing.T, input contract.RuntimeWorkInput) *harness {
	t.Helper()
	h := newHarness(t, harnessOptions{mise: true})
	hookScripts := &contract.FactoryHooks{}
	if input.Run.Profile.Factory != nil && input.Run.Profile.Factory.Hooks != nil {
		hookScripts = input.Run.Profile.Factory.Hooks
	}
	h.iso.commandFn = func(ctx context.Context, call commandCall) (process.Result, error) {
		switch {
		case isHookRunner(call.argv) && strings.HasPrefix(call.argv[4], "exec '"+h.mise+"' 'install'"):
			call.kind = "install"
		case isHookRunner(call.argv):
			call.kind = "hook:" + hookName(hookScripts, call.argv[4])
		case call.argv[0] == h.mise:
			call.kind = "bin-paths"
		case call.argv[0] == "bash" && call.opts.Loopback:
			call.kind = "preview"
		default:
			call.kind = "command"
		}
		h.iso.event(call.kind)
		h.iso.record(call)
		// A preview is only observed: its browser is not what these tests are about.
		if call.kind == "preview" {
			return completed(""), nil
		}
		return h.iso.host(ctx, call)
	}
	h.iso.sessionFn = inProcessAppServer(func(call inProcessTurn) (inProcessAnswer, error) {
		h.iso.event("model")
		write(t, filepath.Join(call.workspace, "answer.txt"), "after")
		return inProcessAnswer{answer: map[string]any{"candidate": changeAnswer("Changed."), "artifacts": []any{}}, usage: usage(2, 1)}, nil
	})
	h.iso.codexFn = func(context.Context, codexCall) (process.Result, error) {
		return process.Result{}, errors.New("no one-shot model process is expected")
	}
	return h
}

func (h *harness) callsOf(kinds ...string) []commandCall {
	var out []commandCall
	for _, call := range h.iso.commands() {
		for _, kind := range kinds {
			if call.kind == kind || (kind == "hook:" && strings.HasPrefix(call.kind, "hook:")) {
				out = append(out, call)
				break
			}
		}
	}
	return out
}

// setting is the value a `-c` option of Codex's configuration sets for key.
func setting(args []string, key string) string {
	for i := 1; i < len(args); i++ {
		if args[i-1] == "-c" && strings.HasPrefix(args[i], key+"=") {
			return args[i]
		}
	}
	return ""
}

func jsonString(value string) string {
	raw, _ := json.Marshal(value)
	return string(raw)
}

func TestInstallsExactlyTheDeclaredToolsBeforeAfterCreateAndEveryLaterProcessRunsWithThem(t *testing.T) {
	input := toolWork(t, map[string]any{
		// The declared order, which is also the order on PATH.
		"tools":   contract.Record[string]{{Key: "fakepy", Value: "3.13"}, {Key: "fakejava", Value: "21"}},
		"hooks":   map[string]any{"afterCreate": "fakepy > tool-version.txt", "beforeRun": "fakejava >> tool-version.txt"},
		"preview": map[string]any{"command": []any{"serve"}, "port": 4173, "routes": []any{"/"}},
	}, toolWorkOptions{})
	f := toolHarness(t, input)
	result := f.perform(input)
	equal(t, "events", f.iso.recorded(), []string{"install", "bin-paths", "hook:afterCreate", "hook:beforeRun", "model", "command", "preview", "preview"})
	path := []string{binPath("fakepy", "3.13"), binPath("fakejava", "21")}
	matches(t, "installation", result.Hooks[0], map[string]any{"hook": "installTools", "status": "passed"})
	// The record names the installed versions by their bin directories.
	lines := strings.Split(strings.TrimRight(result.Hooks[0].Output, "\n"), "\n")
	equal(t, "recorded bin directories", lines[len(lines)-2:], path)
	equal(t, "later hooks", hookSteps(&contract.RuntimeWorkResult{Hooks: result.Hooks[1:]}), []any{[]any{"afterCreate", "passed"}, []any{"beforeRun", "passed"}})
	// The registered check found the declared tool on PATH, and so did both hooks.
	matches(t, "candidate", result.Candidate, map[string]any{"kind": "change", "checks": []any{map[string]any{"status": "passed", "exitCode": 0}}})
	tools := &sandbox.Tools{Source: f.toolsRoot(), Path: path}
	for _, call := range f.callsOf("hook:", "command") {
		equal(t, call.kind+" tools", call.opts.Tools, tools)
	}
	// Both sides of the preview ran with the tools as well.
	previews := f.callsOf("preview")
	if len(previews) != 2 {
		t.Fatalf("previews = %d", len(previews))
	}
	for _, call := range previews {
		equal(t, "preview tools", call.opts.Tools, tools)
	}
	// Codex's commands get the tools readable and first on their PATH.
	sessions := f.iso.sessions()
	if len(sessions) != 1 {
		t.Fatalf("sessions = %d", len(sessions))
	}
	equal(t, "session tools", sessions[0].opts.Tools, tools)
	contains(t, "session PATH", setting(sessions[0].args, "shell_environment_policy.set"), "PATH="+jsonString(strings.Join(append(slices.Clone(path), sandbox.FixedCommandPath), ":")))
	contains(t, "session filesystem", setting(sessions[0].args, "permissions.milo-task.filesystem"), jsonString(sandbox.LanguageToolsRoot)+`="read"`)
	// The tools stay outside the workspace: the candidate is Codex's change alone, and nothing the hooks wrote
	// with the tools or any installed file is part of it.
	paths := []string{}
	for _, change := range result.Candidate.Changes {
		paths = append(paths, change.Path)
	}
	equal(t, "changes", paths, []string{"answer.txt"})
	equal(t, "installs", entries(t, filepath.Join(f.toolsRoot(), "installs")), []string{"fakejava", "fakepy"})
	asked := []any{}
	for _, call := range f.miseCalls() {
		asked = append(asked, []any{call.Command, call.Requests})
	}
	equal(t, "mise calls", asked, []any{[]any{"install", []any{"fakepy@3.13", "fakejava@21"}}, []any{"bin-paths", []any{"fakepy@3.13", "fakejava@21"}}})
}

func TestInstallsARoundsToolsWithTheHooksProxyOutsideTheRepositoryAndWithNoConfigurationThatCouldNameAnotherTool(t *testing.T) {
	input := toolWork(t, map[string]any{"tools": map[string]any{"fakepy": "3.13"}}, toolWorkOptions{
		files: map[string]string{"answer.txt": "before", ".mise.toml": "[tools]\nfakeruby = \"3.3\"\n", ".tool-versions": "fakeruby 3.3\n"},
		order: []string{"answer.txt", ".mise.toml", ".tool-versions"},
	})
	f := toolHarness(t, input)
	f.perform(input)
	installs := f.callsOf("install")
	if len(installs) != 1 {
		t.Fatalf("installations = %d", len(installs))
	}
	installation := installs[0]
	if !installation.opts.Loopback {
		t.Fatal("the installation has no proxy loopback")
	}
	if !slices.ContainsFunc(installation.opts.Mounts, func(m sandbox.Mount) bool { return m.Target == hooks.ProxySocket && m.Writable }) {
		t.Fatalf("mounts = %+v", installation.opts.Mounts)
	}
	if !slices.Contains(installation.opts.Mounts, sandbox.Mount{Source: f.toolsRoot(), Target: sandbox.LanguageToolsRoot, Writable: true}) {
		t.Fatalf("mounts = %+v", installation.opts.Mounts)
	}
	if !slices.Equal(installation.opts.Env, languagetools.MiseEnvironment()) {
		t.Fatalf("env = %+v", installation.opts.Env)
	}
	// mise's data is the tools mount; its global and system files are paths that hold nothing, and it neither
	// reads the user's home configuration nor searches above its own empty directory.
	env := map[string]string{}
	for _, variable := range installation.opts.Env {
		if !strings.HasPrefix(variable.Name, "MISE_") {
			t.Fatalf("variable %s", variable.Name)
		}
		env[variable.Name] = variable.Value
	}
	if env["MISE_DATA_DIR"] != sandbox.LanguageToolsRoot || env["MISE_CEILING_PATHS"] != "/workspace" {
		t.Fatalf("env = %v", env)
	}
	if !strings.HasPrefix(env["MISE_GLOBAL_CONFIG_FILE"], "/tmp/task/") || !strings.HasPrefix(env["MISE_SYSTEM_CONFIG_FILE"], "/tmp/task/") {
		t.Fatalf("env = %v", env)
	}
	// It ran in an empty directory, never in the round's workspace with the repository's tool version files.
	commands := f.callsOf("command")
	if len(commands) == 0 || installation.workspace == commands[0].workspace {
		t.Fatalf("installed in %s, the round's workspace is %v", installation.workspace, commands)
	}
	asked := []any{}
	for _, call := range f.miseCalls() {
		asked = append(asked, []any{call.Command, call.Requests, call.Entries})
	}
	equal(t, "mise calls", asked, []any{
		[]any{"install", []any{"fakepy@3.13"}, []any{}},
		[]any{"bin-paths", []any{"fakepy@3.13"}, []any{}},
	})
	equal(t, "installs", entries(t, filepath.Join(f.toolsRoot(), "installs")), []string{"fakepy"})
}

func TestInstallsNothingAndKeepsTheFixedPathWithoutDeclaredToolsWhateverTheRepositoryDeclares(t *testing.T) {
	node := nodePath(t)
	input := toolWork(t, map[string]any{}, toolWorkOptions{
		checks: []contract.Check{{Name: "plain", Command: []string{node, "-e", "process.exit(0)"}}},
		files:  map[string]string{"answer.txt": "before", ".mise.toml": "[tools]\nfakepy = \"3.13\"\n"},
		order:  []string{"answer.txt", ".mise.toml"},
	})
	f := toolHarness(t, input)
	result := f.perform(input)
	equal(t, "events", f.iso.recorded(), []string{"model", "command"})
	absent(t, result, "hooks")
	for _, call := range f.iso.commands() {
		if call.opts.Tools != nil || call.opts.Env != nil {
			t.Fatalf("%s ran with tools or an environment", call.kind)
		}
	}
	sessions := f.iso.sessions()
	contains(t, "session PATH", setting(sessions[0].args, "shell_environment_policy.set"), "PATH="+jsonString(sandbox.FixedCommandPath))
	notContains(t, "session filesystem", setting(sessions[0].args, "permissions.milo-task.filesystem"), sandbox.LanguageToolsRoot)
	if exists(f.toolsRoot()) {
		t.Fatal("a tools directory was made")
	}
}

func TestEndsTheRoundWithoutCodexWhenTheInstallationFailsWithItsEvidenceAsAfterAFailedAfterCreate(t *testing.T) {
	input := toolWork(t, map[string]any{
		"tools": map[string]any{"fakepy": "3-unreachable"},
		"hooks": map[string]any{"afterCreate": "true # after create", "beforeRemove": "true # before remove"},
	}, toolWorkOptions{})
	input.Run.Changes = decode[[]contract.RuntimeWorkInputRunChange](t, []any{map[string]any{"path": "answer.txt", "content": "previous round", "encoding": "utf8"}})
	f := toolHarness(t, input)
	result := f.perform(input)
	if len(f.iso.sessions()) != 0 {
		t.Fatal("Codex started")
	}
	equal(t, "events", f.iso.recorded(), []string{"install", "hook:beforeRemove"})
	absent(t, result, "interrupted")
	matches(t, "candidate", result.Candidate, map[string]any{
		"kind": "change", "changes": []any{map[string]any{"path": "answer.txt", "content": "previous round"}}, "checks": []any{},
	})
	matches(t, "hooks", result.Hooks, []any{
		map[string]any{"hook": "installTools", "status": "failed", "output": "mise ERROR failed to fetch fakepy@3-unreachable\n"},
		map[string]any{"hook": "beforeRemove", "status": "passed"},
	})
	equal(t, "usage", result.Usage, map[string]any{"inputTokens": 0, "outputTokens": 0, "totalTokens": 0, "turns": 0})
}

func TestEndsTheRoundWithoutCodexWhenTheInstallationExceedsTheHookTimeLimit(t *testing.T) {
	input := toolWork(t, map[string]any{"tools": map[string]any{"fakepy": "3-slow"}, "hooks": map[string]any{"timeoutMs": 300}}, toolWorkOptions{})
	f := toolHarness(t, input)
	started := time.Now()
	result := f.perform(input)
	if time.Since(started) >= 10*time.Second {
		t.Fatal("the installation ran past its limit")
	}
	if len(f.iso.sessions()) != 0 {
		t.Fatal("Codex started")
	}
	equal(t, "events", f.iso.recorded(), []string{"install"})
	matches(t, "hooks", result.Hooks, []any{map[string]any{"hook": "installTools", "status": "timed_out"}})
	matches(t, "candidate", result.Candidate, map[string]any{"kind": "change", "changes": []any{}, "checks": []any{}})
}

func TestRefusesAToolThatWouldStandInForTheSandboxHelperOfCodexsCommands(t *testing.T) {
	input := toolWork(t, map[string]any{"tools": map[string]any{"fakepy": "3-helper"}}, toolWorkOptions{})
	f := toolHarness(t, input)
	result := f.perform(input)
	if len(f.iso.sessions()) != 0 {
		t.Fatal("Codex started")
	}
	matches(t, "hooks", result.Hooks, []any{map[string]any{"hook": "installTools", "status": "failed"}})
	contains(t, "installation output", result.Hooks[0].Output, "codex-linux-sandbox")
}

func TestRefusesBinDirectoriesOutsideTheToolsRootThatMiseReports(t *testing.T) {
	input := toolWork(t, map[string]any{"tools": map[string]any{"fakepy": "3.13"}}, toolWorkOptions{})
	f := toolHarness(t, input)
	original := f.iso.commandFn
	f.iso.commandFn = func(ctx context.Context, call commandCall) (process.Result, error) {
		if call.argv[0] == f.mise {
			return completed("/workspace/.venv/bin\n"), nil
		}
		return original(ctx, call)
	}
	result := f.perform(input)
	if len(f.iso.sessions()) != 0 {
		t.Fatal("Codex started")
	}
	matches(t, "hooks", result.Hooks, []any{map[string]any{"hook": "installTools", "status": "failed"}})
}

func TestDeclaredToolsReachTheRunnerWithTheAdoptedProfileAndADefinitionOutsideTheMiseRegistryNeverDoes(t *testing.T) {
	input := func(tools map[string]any) []byte {
		return []byte(text(t, map[string]any{"kind": "perform", "work": toolWork(t, map[string]any{"tools": tools}, toolWorkOptions{})}))
	}
	tools := map[string]any{"python": "3.13", "java": "temurin-21"}
	var parsedInput contract.RuntimeInput
	if err := contract.Decode("runtimeInput", input(tools), &parsedInput); err != nil {
		t.Fatalf("declared tools are refused: %v", err)
	}
	equal(t, "tools", parsedInput.Work.Run.Profile.Factory.Tools, tools)
	for _, refused := range []map[string]any{{"asdf:python": "3.13"}, {"python": "latest"}} {
		if contract.Validate("runtimeInput", input(refused)) == nil {
			t.Fatalf("tools %v are accepted", refused)
		}
	}
}

func recheck(t *testing.T, tools map[string]any, timeoutMS int64) contract.RuntimeInput {
	input := map[string]any{
		"kind": "check", "snapshot": toolWork(t, map[string]any{}, toolWorkOptions{}).Snapshot, "checks": []any{toolCheck},
		"tools": tools, "remainingMs": 60_000,
	}
	if timeoutMS > 0 {
		input["toolsTimeoutMs"] = timeoutMS
	}
	return decode[contract.RuntimeInput](t, input)
}

func (h *harness) recheckResult(input contract.RuntimeInput) *contract.RuntimeCheckResult {
	h.t.Helper()
	result, err := h.run(nil, input)
	if err != nil || result.Check == nil {
		h.t.Fatalf("run: %v", err)
	}
	if err := contract.Validate("runtimeCheckResult", []byte(text(h.t, result.Check))); err != nil {
		h.t.Fatalf("the check result breaks the contract: %v", err)
	}
	return result.Check
}

func TestInstallsTheDeclaredToolsOfAHeadRecheckBeforeTheRegisteredChecksWhichFindThemOnPath(t *testing.T) {
	input := recheck(t, map[string]any{"fakepy": "3.13"}, 0)
	raw := text(t, input)
	if err := contract.Validate("runtimeInput", []byte(raw)); err != nil {
		t.Fatalf("the re-check is refused: %v", err)
	}
	equal(t, "parsed", decode[contract.RuntimeInput](t, parsed(t, raw)), input)
	f := toolHarness(t, toolWork(t, map[string]any{}, toolWorkOptions{}))
	result := f.recheckResult(input)
	equal(t, "events", f.iso.recorded(), []string{"install", "bin-paths", "command"})
	matches(t, "checks", result.Checks, []any{map[string]any{"name": toolCheck.Name, "status": "passed", "exitCode": 0}})
	equal(t, "tools", f.callsOf("command")[0].opts.Tools, &sandbox.Tools{Source: f.toolsRoot(), Path: []string{binPath("fakepy", "3.13")}})
	matches(t, "hooks", result.Hooks, []any{map[string]any{"hook": "installTools", "status": "passed"}})
}

func TestFailsEveryRecheckWithoutRunningItWhenTheInstallationFailsWithItsEvidence(t *testing.T) {
	for _, item := range []struct {
		label  string
		input  func(t *testing.T) contract.RuntimeInput
		status string
	}{
		{"fails", func(t *testing.T) contract.RuntimeInput {
			return recheck(t, map[string]any{"fakepy": "3-unreachable"}, 0)
		}, "failed"},
		{"exceeds the hook time limit", func(t *testing.T) contract.RuntimeInput { return recheck(t, map[string]any{"fakepy": "3-slow"}, 1_000) }, "timed_out"},
	} {
		t.Run(item.label, func(t *testing.T) {
			f := toolHarness(t, toolWork(t, map[string]any{}, toolWorkOptions{}))
			started := time.Now()
			result := f.recheckResult(item.input(t))
			if time.Since(started) >= 10*time.Second {
				t.Fatal("the installation ran past its limit")
			}
			equal(t, "events", f.iso.recorded(), []string{"install"})
			matches(t, "checks", result.Checks, []any{map[string]any{"name": toolCheck.Name, "status": "failed", "exitCode": nil}})
			matches(t, "hooks", result.Hooks, []any{map[string]any{"hook": "installTools", "status": item.status}})
		})
	}
}

func TestInstallsNothingAndReportsNoStepInARecheckWithoutDeclaredTools(t *testing.T) {
	node := nodePath(t)
	f := toolHarness(t, toolWork(t, map[string]any{}, toolWorkOptions{}))
	result := f.recheckResult(decode[contract.RuntimeInput](t, map[string]any{
		"kind": "check", "snapshot": toolWork(t, map[string]any{}, toolWorkOptions{}).Snapshot,
		"checks": []any{map[string]any{"name": "plain", "command": []any{node, "-e", "process.exit(0)"}}}, "remainingMs": 60_000,
	}))
	equal(t, "events", f.iso.recorded(), []string{"command"})
	object := tree(t, result).(map[string]any)
	if len(object) != 1 || len(result.Checks) != 1 || result.Checks[0].Status != contract.ProbeReceiptBaseStatusPassed {
		t.Fatalf("result = %s", text(t, result))
	}
}

func TestRefusesARecheckThatDeclaresAToolOutsideTheMiseRegistry(t *testing.T) {
	if contract.Validate("runtimeInput", []byte(text(t, recheck(t, map[string]any{"asdf:python": "3.13"}, 0)))) == nil {
		t.Fatal("a tool outside the registry is accepted")
	}
}

func TestInstallsTheToolsBeforeAnythingOfTheEvaluationRunsAndRunsTheProbesOnBothSidesWithThem(t *testing.T) {
	input := toolEvaluation(t, map[string]any{"tools": map[string]any{"fakepy": "3.13"}, "hooks": map[string]any{"afterCreate": "exit 1"}})
	f := toolHarness(t, input)
	result := f.perform(input)
	// No hook runs in an evaluation; the tools do, and the fixed probe found its tool on both sides.
	equal(t, "events", f.iso.recorded(), []string{"install", "bin-paths", "command", "command"})
	if len(f.iso.codexes()) != 0 {
		t.Fatal("a one-shot model ran")
	}
	tools := &sandbox.Tools{Source: f.toolsRoot(), Path: []string{binPath("fakepy", "3.13")}}
	for _, call := range f.callsOf("command") {
		equal(t, "probe tools", call.opts.Tools, tools)
	}
	matches(t, "receipts", result.BusinessAssessment.Receipts, []any{map[string]any{
		"scenarioId": "balance-after", "base": map[string]any{"status": "failed"}, "candidate": map[string]any{"status": "passed"},
	}})
	matches(t, "hooks", result.Hooks, []any{map[string]any{"hook": "installTools", "status": "passed"}})
}

func TestTellsTheProbeWriterTheDeclaredToolsAndItsCommandsRunWithThem(t *testing.T) {
	input := toolEvaluation(t, map[string]any{"tools": map[string]any{"fakepy": "3.13"}})
	fixed := input.EvaluationProbes[0]
	input.EvaluationProbes = nil
	f := toolHarness(t, input)
	var writer []codexCall
	// The writer writes the probe the other tests fix, and names it.
	f.iso.codexFn = func(_ context.Context, call codexCall) (process.Result, error) {
		f.iso.event("model")
		writer = append(writer, call)
		paths := []string{}
		for _, file := range fixed.Files {
			write(t, filepath.Join(call.workspace, file.Path), file.Content)
			paths = append(paths, file.Path)
		}
		return oneShot(t, map[string]any{"probes": []any{map[string]any{"scenarioId": "balance-after", "paths": paths, "command": fixed.Command}}}, 3, 5), nil
	}
	result := f.perform(input)
	equal(t, "events", f.iso.recorded(), []string{"install", "bin-paths", "model", "command", "command"})
	path := []string{binPath("fakepy", "3.13")}
	equal(t, "writer tools", writer[0].opts.Tools, &sandbox.Tools{Source: f.toolsRoot(), Path: path})
	equal(t, "environment", parsed(t, after(writer[0].opts.Input, "Environment (data):\n")), map[string]any{"languageTools": map[string]any{"fakepy": "3.13"}})
	contains(t, "writer PATH", setting(writer[0].args, "shell_environment_policy.set"), "PATH="+jsonString(strings.Join(append(path, sandbox.FixedCommandPath), ":")))
	matches(t, "receipts", result.BusinessAssessment.Receipts, []any{map[string]any{"base": map[string]any{"status": "failed"}, "candidate": map[string]any{"status": "passed"}}})
}

func TestGivesNoEvaluationAndStartsNoEvaluatorWhenTheInstallationFails(t *testing.T) {
	input := toolEvaluation(t, map[string]any{"tools": map[string]any{"fakepy": "3-unreachable"}})
	f := toolHarness(t, input)
	result := f.perform(input)
	equal(t, "events", f.iso.recorded(), []string{"install"})
	if len(f.iso.codexes()) != 0 {
		t.Fatal("an evaluator started")
	}
	absent(t, result, "businessAssessment", "interrupted")
	matches(t, "hooks", result.Hooks, []any{map[string]any{"hook": "installTools", "status": "failed"}})
}

// The factory-definition verification of a baseline run.

const public = "93.184.216.34"

func unitCheck() contract.Check {
	return contract.Check{Name: "unit", Command: []string{"fakenode", "-e", `process.exit(require("node:fs").existsSync("deps/ready")?0:1)`}}
}

// databaseCheck needs a database server: it connects to a port nothing listens on, as a network namespace
// with only the check's own loopback refuses it.
func databaseCheck(node string) contract.Check {
	return contract.Check{Name: "database", Command: []string{node, "-e",
		`require("node:net").connect(5999,"127.0.0.1").on("error",e=>{console.error("Error: connect "+e.code+" 127.0.0.1:5999");process.exit(1)})`}}
}

func failingCheck(node string) contract.Check {
	return contract.Check{Name: "lint", Command: []string{node, "-e", "process.exit(2)"}}
}

var missingCheck = contract.Check{Name: "format", Command: []string{"not-installed-anywhere", "--check"}}

func baselineWork(t *testing.T, verification map[string]any) contract.RuntimeWorkInput {
	profile := merge(entity("profile"), map[string]any{
		"name": "Default", "checks": []any{}, "requiredCi": []any{}, "limits": map[string]any{"activeMs": 60_000, "rounds": 3},
		"stages": []any{"baseline"}, "harnessInstructions": "", "extensions": []any{}, "compatible": true, "validated": true,
		"parentId": nil, "workflow": defaultWorkflowOf("baseline"),
	})
	return decode[contract.RuntimeWorkInput](t, map[string]any{
		"run": merge(entity("baseline-run"), map[string]any{
			"kind": "baseline", "requestId": nil, "logicalKey": "project:baseline", "actorId": "admin", "originalActorId": "admin",
			"resumedBy": []any{}, "status": "running", "stage": "baseline", "reason": nil, "sourceSha": strings.Repeat("a", 40),
			"baselineId": nil, "ontologyId": nil, "profile": profile, "decisionIds": []any{}, "decisionRevisions": []any{},
			"basis": "fixture", "activeMs": 0, "rounds": 0, "activeSince": 1, "cancelRequested": false, "predecessorId": nil,
			"changes": []any{}, "checks": []any{}, "attempts": []any{}, "model": nil, "toolVersion": nil, "usage": nil, "resultId": nil,
		}),
		"remainingMs": 60_000,
		"project": merge(entity("project"), map[string]any{
			"name": "Orders", "status": "active", "profileId": "profile", "baselineId": nil, "ontologyEnabled": false, "authorityEpoch": 1,
		}),
		"snapshot":            map[string]any{"sha": strings.Repeat("a", 40), "complete": true, "files": []any{snapshotFile("package.json", "{}")}},
		"request":             nil,
		"decisions":           []any{},
		"ontology":            nil,
		"previousFailure":     nil,
		"factoryVerification": merge(map[string]any{"source": "draft", "digest": digest("draft")}, verification),
	})
}

var importCandidate = map[string]any{
	"kind": "baseline", "summary": "Imported.", "coverage": []any{map[string]any{"path": "package.json", "status": "analyzed", "reason": "Read."}},
	"changes": []any{}, "conflicts": []any{}, "toolVersion": "model-claim",
}

type importCall struct {
	workspace string
	prepared  bool
}

type verificationHarness struct {
	*harness
	mu      sync.Mutex
	prompts []string
	imports []importCall
}

// verificationHarness runs on the host instead of in bubblewrap: the tool installation and the hook through
// the real in-sandbox runner and the real filtering proxy, checks as they are, with the tools mount mapped to
// its host directory. The import is a read-only one-shot model whose prompt is kept.
func newVerificationHarness(t *testing.T, input contract.RuntimeWorkInput, egress hooks.Egress, checkTimeout time.Duration) *verificationHarness {
	t.Helper()
	f := &verificationHarness{harness: newHarness(t, harnessOptions{mise: true, egress: egress, verificationTimeout: checkTimeout})}
	f.iso.commandFn = func(ctx context.Context, call commandCall) (process.Result, error) {
		if isHookRunner(call.argv) {
			call.kind = "hook:afterCreate"
			if strings.HasPrefix(call.argv[4], "exec '"+f.mise+"' 'install'") {
				call.kind = "install"
			}
			f.iso.event(call.kind)
			f.iso.record(call)
			return f.iso.host(ctx, call)
		}
		if call.argv[0] == f.mise {
			f.iso.event("bin-paths")
			return f.iso.host(ctx, call)
		}
		name := "unregistered"
		for _, check := range input.FactoryVerification.Checks {
			if slices.Equal(check.Command, call.argv) {
				name = check.Name
				break
			}
		}
		f.iso.event("check:" + name)
		call.kind = "check"
		f.iso.record(call)
		if call.argv[0] == missingCheck.Command[0] {
			return process.Result{Code: pointer(1), Stderr: "bwrap: execvp " + call.argv[0] + ": No such file or directory\n", Terminated: true}, nil
		}
		return f.iso.host(ctx, call)
	}
	f.iso.sessionFn = nil
	f.iso.codexFn = func(_ context.Context, call codexCall) (process.Result, error) {
		f.iso.event("model")
		f.mu.Lock()
		f.prompts = append(f.prompts, call.opts.Input)
		f.imports = append(f.imports, importCall{workspace: call.workspace, prepared: exists(filepath.Join(call.workspace, "deps", "ready"))})
		f.mu.Unlock()
		return oneShot(t, map[string]any{"candidate": importCandidate, "artifacts": []any{}}, 3, 5), nil
	}
	return f
}

func (f *verificationHarness) runWith(ctx context.Context, input contract.RuntimeWorkInput) (Result, error) {
	return f.runner.Run(ctxOr(ctx), contract.RuntimeInput{Kind: contract.Perform, Work: &input}, Hooks{
		Started: func(int64) { f.iso.event("started") },
		Watch:   f.watch,
	})
}

func (f *verificationHarness) verified(input contract.RuntimeWorkInput) *contract.RuntimeWorkResult {
	f.t.Helper()
	result, err := f.runWith(nil, input)
	return workResult(f.t, result, err)
}

func ctxOr(ctx context.Context) context.Context {
	if ctx == nil {
		return context.Background()
	}
	return ctx
}

// verifiedChecksOf is the verified checks the import's prompt carried in its fixed context; absent is nil.
func verifiedChecksOf(t *testing.T, prompt string) any {
	context := parsed(t, after(prompt, "Fixed context (data):\n")).(map[string]any)
	value, ok := context["verifiedChecks"]
	if !ok {
		return "absent"
	}
	return value
}

func TestInstallsTheToolsAndRunsAfterCreateThroughTheProxyRunsEachCheckWithoutNetworkThenImports(t *testing.T) {
	node := nodePath(t)
	origin := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) { w.Write([]byte("package-ok")) }))
	t.Cleanup(origin.Close)
	var mu sync.Mutex
	var dialled []string
	egress := hooks.Egress{
		Resolve: func(_ context.Context, host string) ([]string, error) {
			switch host {
			case "registry.example.test":
				return []string{public}, nil
			case "internal.example.test":
				return []string{"10.0.0.8"}, nil
			}
			return nil, nil
		},
		Dial: func(ctx context.Context, address string, _ int) (net.Conn, error) {
			mu.Lock()
			dialled = append(dialled, address)
			mu.Unlock()
			var dialer net.Dialer
			return dialer.DialContext(ctx, "tcp", origin.Listener.Addr().String())
		},
	}
	fetch := func(url string) string {
		return strconv.Quote(node) + ` -e 'require("http").get(` + strconv.Quote(url) + `,r=>{let b="";r.on("data",c=>b+=c);r.on("end",()=>{console.log(r.statusCode+" "+b)})})'`
	}
	input := baselineWork(t, map[string]any{
		"tools": map[string]any{"fakenode": "24"},
		"afterCreate": strings.Join([]string{
			fetch("http://registry.example.test/package"), fetch("http://169.254.169.254/latest/meta-data/"),
			fetch("http://169.254.170.2/v2/credentials"), fetch("http://internal.example.test/"), "mkdir -p deps && touch deps/ready",
		}, " && "),
		"hookTimeoutMs": 30_000,
		"checks":        []any{unitCheck(), databaseCheck(node)},
	})
	t.Setenv("AWS_SECRET_ACCESS_KEY", "never-in-verification")
	f := newVerificationHarness(t, input, egress, 0)
	result := f.verified(input)
	// Active time starts with the task, before the verification, and the import follows it.
	equal(t, "events", f.iso.recorded(), []string{"started", "install", "bin-paths", "hook:afterCreate", "check:unit", "check:database", "model"})
	// The hook reached the public registry only through the proxy; metadata, credentials and private addresses
	// were refused.
	equal(t, "dialled", dialled, []string{public})
	preparation := []any{}
	for _, step := range result.FactoryVerification.Preparation {
		preparation = append(preparation, []any{string(step.Hook), string(step.Status)})
	}
	equal(t, "preparation", preparation, []any{[]any{"installTools", "passed"}, []any{"afterCreate", "passed"}})
	if got := result.FactoryVerification.Preparation[1].Output; got != "200 package-ok\n403 \n403 \n403 \n" {
		t.Fatalf("afterCreate output = %q", got)
	}
	for _, call := range f.callsOf("install", "hook:afterCreate") {
		if !call.opts.Loopback || !slices.ContainsFunc(call.opts.Mounts, func(m sandbox.Mount) bool { return m.Target == hooks.ProxySocket }) {
			t.Fatalf("%s runs without the proxy", call.kind)
		}
		notContains(t, call.kind, text(t, call.opts)+strings.Join(call.argv, " "), "never-in-verification")
	}
	// Each check has the registered checks' isolation: a loopback of its own and nothing beyond it, no proxy,
	// nothing added to the environment.
	checks := f.callsOf("check")
	if len(checks) != 2 {
		t.Fatalf("checks = %d", len(checks))
	}
	for _, call := range checks {
		if !call.opts.Loopback || call.opts.Env != nil || len(call.opts.Mounts) != 0 || call.opts.Timeout > 60*time.Second {
			t.Fatalf("check isolation = %+v", call.opts)
		}
		equal(t, "check tools path", call.opts.Tools.Path, []string{sandbox.LanguageToolsRoot + "/installs/fakenode/24/bin"})
	}
	// A workspace of its own, made from the commit and prepared by the hook, and never the import's.
	if checks[0].workspace != f.callsOf("hook:afterCreate")[0].workspace {
		t.Fatal("the checks ran outside the prepared workspace")
	}
	if len(f.imports) != 1 || strings.Contains(f.imports[0].workspace, checks[0].workspace) || f.imports[0].prepared {
		t.Fatalf("imports = %v", f.imports)
	}
	matches(t, "verification", result.FactoryVerification, map[string]any{
		"digest": digest("draft"),
		"checks": []any{
			map[string]any{"name": "unit", "status": "passed", "reason": nil, "step": "check", "exitCode": 0},
			map[string]any{"name": "database", "status": "excluded", "reason": "network", "step": "check", "exitCode": 1},
		},
	})
	// The import learns only the confirmed checks, and runs with the fixed PATH, without the verified tools.
	equal(t, "verified checks", verifiedChecksOf(t, f.prompts[0]), []any{unitCheck()})
	notContains(t, "import prompt", f.prompts[0], "5999")
	if f.iso.codexes()[0].opts.Tools != nil {
		t.Fatal("the import runs with the verified tools")
	}
	matches(t, "candidate", result.Candidate, map[string]any{"kind": "baseline", "coverage": []any{map[string]any{"path": "package.json"}}})
}

func TestExcludesAMissingProgramAFailingCheckAndOneThatNeedsTheNetworkEachWithItsReason(t *testing.T) {
	node := nodePath(t)
	input := baselineWork(t, map[string]any{"checks": []any{missingCheck, failingCheck(node), databaseCheck(node)}})
	f := newVerificationHarness(t, input, hooks.Egress{}, 0)
	result := f.verified(input)
	equal(t, "events", f.iso.recorded(), []string{"started", "check:format", "check:lint", "check:database", "model"})
	equal(t, "preparation", result.FactoryVerification.Preparation, []any{})
	reasons := []any{}
	for _, check := range result.FactoryVerification.Checks {
		reasons = append(reasons, []any{check.Name, string(check.Status), string(*check.Reason)})
	}
	equal(t, "reasons", reasons, []any{
		[]any{"format", "excluded", "tool_missing"}, []any{"lint", "excluded", "failed"}, []any{"database", "excluded", "network"},
	})
	equal(t, "verified checks", verifiedChecksOf(t, f.prompts[0]), []any{})
}

func TestExcludesEveryCheckWithTheFailedInstallationsReasonAndRunsNoneOfThem(t *testing.T) {
	node := nodePath(t)
	input := baselineWork(t, map[string]any{
		"tools": map[string]any{"fakenode": "24-unreachable"}, "afterCreate": "touch never-ran", "checks": []any{unitCheck(), failingCheck(node)},
	})
	f := newVerificationHarness(t, input, hooks.Egress{}, 0)
	result := f.verified(input)
	equal(t, "events", f.iso.recorded(), []string{"started", "install", "model"})
	matches(t, "verification", result.FactoryVerification, map[string]any{
		"preparation": []any{map[string]any{"hook": "installTools", "status": "failed"}},
		"checks": []any{
			map[string]any{"name": "unit", "status": "excluded", "reason": "tool_missing", "step": "installTools"},
			map[string]any{"name": "lint", "status": "excluded", "reason": "tool_missing", "step": "installTools"},
		},
	})
}

func TestExcludesEveryCheckWhenAfterCreateFailsOrExceedsTheHookTimeLimit(t *testing.T) {
	failedInput := baselineWork(t, map[string]any{"afterCreate": "exit 3", "checks": []any{unitCheck()}})
	failed := newVerificationHarness(t, failedInput, hooks.Egress{}, 0)
	failure := failed.verified(failedInput)
	equal(t, "events", failed.iso.recorded(), []string{"started", "hook:afterCreate", "model"})
	matches(t, "checks", failure.FactoryVerification.Checks, []any{map[string]any{"status": "excluded", "reason": "failed", "step": "afterCreate"}})
	slowInput := baselineWork(t, map[string]any{"afterCreate": "sleep 20", "hookTimeoutMs": 300, "checks": []any{unitCheck()}})
	slow := newVerificationHarness(t, slowInput, hooks.Egress{}, 0)
	timedOut := slow.verified(slowInput)
	matches(t, "verification", timedOut.FactoryVerification, map[string]any{
		"preparation": []any{map[string]any{"hook": "afterCreate", "status": "timed_out"}},
		"checks":      []any{map[string]any{"status": "excluded", "reason": "timed_out", "step": "afterCreate"}},
	})
}

func TestStopsACheckAtItsOwnTimeLimitExcludesItAsTimedOutAndStillVerifiesTheNextOneAndImports(t *testing.T) {
	node := nodePath(t)
	hangs := contract.Check{Name: "hangs", Command: []string{node, "-e", "setTimeout(()=>{},20000)"}}
	passes := contract.Check{Name: "passes", Command: []string{node, "-e", "process.exit(0)"}}
	started := time.Now()
	input := baselineWork(t, map[string]any{"checks": []any{hangs, passes}})
	f := newVerificationHarness(t, input, hooks.Egress{}, 300*time.Millisecond)
	result := f.verified(input)
	if time.Since(started) >= 10*time.Second {
		t.Fatal("the hanging check ran past its limit")
	}
	equal(t, "events", f.iso.recorded(), []string{"started", "check:hangs", "check:passes", "model"})
	// Each check's limit is its own, within what remains of the run.
	for _, call := range f.iso.commands() {
		if call.opts.Timeout > 300*time.Millisecond {
			t.Fatalf("timeout = %v", call.opts.Timeout)
		}
	}
	matches(t, "checks", result.FactoryVerification.Checks, []any{
		map[string]any{"name": "hangs", "status": "excluded", "reason": "timed_out", "step": "check", "exitCode": nil},
		map[string]any{"name": "passes", "status": "passed", "reason": nil},
	})
	equal(t, "verified checks", verifiedChecksOf(t, f.prompts[0]), []any{passes})
	matches(t, "candidate", result.Candidate, map[string]any{"kind": "baseline"})
	absent(t, result, "interrupted")
}

func TestGivesEachVerificationCheckAtMostTheDefaultLimitAndNoMoreThanTheRunHasLeft(t *testing.T) {
	node := nodePath(t)
	input := baselineWork(t, map[string]any{"checks": []any{failingCheck(node)}})
	f := newVerificationHarness(t, input, hooks.Egress{}, 0)
	if _, err := f.runWith(nil, input); err != nil {
		t.Fatal(err)
	}
	check := f.callsOf("check")[0]
	if check.opts.Timeout > min(factoryverification.CheckTimeout, 60*time.Second) || factoryverification.CheckTimeout <= 60*time.Second {
		t.Fatalf("timeout = %v", check.opts.Timeout)
	}
}

func TestGivesAVerificationCheckTheTimeLimitItDeclares(t *testing.T) {
	node := nodePath(t)
	hangs := contract.Check{Name: "hangs", TimeoutMS: pointer(int64(1_000)), Command: []string{node, "-e", "setTimeout(()=>{},20000)"}}
	input := baselineWork(t, map[string]any{"checks": []any{hangs, failingCheck(node)}})
	f := newVerificationHarness(t, input, hooks.Egress{}, 0)
	result := f.verified(input)
	checks := f.callsOf("check")
	if len(checks) != 2 || checks[0].opts.Timeout != time.Second || checks[1].opts.Timeout <= time.Second || !checks[0].opts.Loopback {
		t.Fatalf("checks = %+v", checks)
	}
	matches(t, "checks", result.FactoryVerification.Checks, []any{
		map[string]any{"name": "hangs", "status": "excluded", "reason": "timed_out", "step": "check"},
		map[string]any{"name": "lint", "status": "excluded", "reason": "failed"},
	})
}

func TestStopsWithTheRunWhenACheckOutlastsTheRunsAllowanceBeforeTheImport(t *testing.T) {
	node := nodePath(t)
	hangs := []any{contract.Check{Name: "hangs", Command: []string{node, "-e", "setTimeout(()=>{},20000)"}}}
	input := baselineWork(t, map[string]any{"checks": hangs})
	input.RemainingMS = 500
	f := newVerificationHarness(t, input, hooks.Egress{}, 0)
	// The allowance's end stops the task's processes as a cancellation does; the control service judges which.
	_, err := f.runWith(nil, input)
	if code := codeOfError(t, err); code != contract.RuntimeErrorBudgetExhausted && code != contract.RuntimeErrorCancelled {
		t.Fatalf("code = %s", code)
	}
	if len(f.iso.codexes()) != 0 {
		t.Fatal("the import ran")
	}
	// A cancelled run stops the same way, and never reaches the import.
	cancelledInput := baselineWork(t, map[string]any{"checks": hangs})
	cancelled := newVerificationHarness(t, cancelledInput, hooks.Egress{}, 0)
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	done := make(chan error, 1)
	go func() {
		_, err := cancelled.runWith(ctx, cancelledInput)
		done <- err
	}()
	deadline := time.Now().Add(10 * time.Second)
	for !slices.Contains(cancelled.iso.recorded(), "check:hangs") {
		if time.Now().After(deadline) {
			t.Fatal("the check never started")
		}
		time.Sleep(10 * time.Millisecond)
	}
	cancel()
	if code := codeOfError(t, <-done); code != contract.RuntimeErrorCancelled {
		t.Fatalf("code = %s", code)
	}
	if len(cancelled.iso.codexes()) != 0 {
		t.Fatal("the import ran")
	}
}

func TestLeavesABaselineWithoutADefinitionToVerifyAsItWas(t *testing.T) {
	input := baselineWork(t, map[string]any{"checks": []any{unitCheck()}})
	input.FactoryVerification = nil
	f := newVerificationHarness(t, input, hooks.Egress{}, 0)
	result := f.verified(input)
	equal(t, "events", f.iso.recorded(), []string{"started", "model"})
	absent(t, result, "factoryVerification")
	if verifiedChecksOf(t, f.prompts[0]) != "absent" {
		t.Fatal("the import was told of verified checks")
	}
}

func TestReachesTheRunnerThroughTheRuntimeContractWhichRefusesAVerificationOfAnotherShape(t *testing.T) {
	input := tree(t, baselineWork(t, map[string]any{
		"tools": map[string]any{"python": "3.13"}, "afterCreate": "pip install -r requirements.txt", "checks": []any{unitCheck()},
	})).(map[string]any)
	var parsedInput contract.RuntimeInput
	if err := contract.Decode("runtimeInput", []byte(text(t, map[string]any{"kind": "perform", "work": input})), &parsedInput); err != nil {
		t.Fatalf("the verification is refused: %v", err)
	}
	equal(t, "verification", parsedInput.Work.FactoryVerification, input["factoryVerification"])
	verification := input["factoryVerification"].(map[string]any)
	for _, refused := range []map[string]any{
		merge(verification, map[string]any{"tools": map[string]any{"asdf:python": "3.13"}}),
		merge(verification, map[string]any{"digest": "not-a-digest"}),
		merge(verification, map[string]any{"approvals": "skip"}),
	} {
		if contract.Validate("runtimeInput", []byte(text(t, map[string]any{"kind": "perform", "work": merge(input, map[string]any{"factoryVerification": refused})}))) == nil {
			t.Fatalf("a verification of another shape is accepted: %v", refused)
		}
	}
}
