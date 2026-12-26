package main

import (
	"bufio"
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/url"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/runtime/evaluationfiles"
	"github.com/haandol/milo/server/internal/runtime/process"
	"github.com/haandol/milo/server/internal/runtime/runner"
	"github.com/haandol/milo/server/internal/runtime/sandbox"
)

const node = "/usr/local/bin/node"

// strictly decodes a fixture as the runtime contract type, refusing any member the type does not have, so a
// fixture field the Go runner would silently drop fails here.
func strictly[T any](t *testing.T, fixture any) T {
	t.Helper()
	decoder := json.NewDecoder(bytes.NewReader(encode(fixture)))
	decoder.DisallowUnknownFields()
	var out T
	if err := decoder.Decode(&out); err != nil {
		t.Fatalf("decode: %v", err)
	}
	return out
}

func valid(t *testing.T, name string, fixture any) {
	t.Helper()
	if err := contract.Validate(name, encode(fixture)); err != nil {
		t.Fatalf("%s: %v", name, err)
	}
}

// fixtures are every work input the gate runs, built as the gate builds them, with stand-ins for what earlier
// rounds return.
func fixtures(t *testing.T) map[string]map[string]any {
	t.Helper()
	input := workInput(1, node, fixtureFiles("/tmp/milo-native-validation-x/signed-grant-private", 4321))
	out := map[string]map[string]any{"complete": input}
	staged := clone(input)
	at(staged, "request")["title"] = "native-workflow"
	profile := at(staged, "run", "profile")
	checks := decode[[]contract.Check](profile["checks"])
	workflow := domain.DefaultWorkflow([]domain.Stage{"change"}, checks)
	workflow.Steps[0].ID = "native-write"
	workflow.Steps[0].RequiredChecks = []contract.Check{}
	workflow.Steps[0].Outputs = []string{"change_candidate", "change_scope"}
	workflow.Entries = []contract.WorkflowEntry{{Stage: "change", StepID: "native-write"}}
	checker := decode[contract.WorkflowStep](workflow.Steps[0])
	checker.ID = "native-check"
	checker.Inputs = append(append([]string{}, workflow.Steps[0].Inputs...), workflow.Steps[0].Outputs...)
	checker.Outputs = []string{"development_check_results"}
	checker.RequiredChecks = checks
	workflow.Steps = append(workflow.Steps, checker)
	workflow.Handoffs = []contract.WorkflowHandoff{{From: "native-write", To: "native-check", Artifacts: checker.Inputs}}
	profile["workflow"] = tree(workflow)
	out["workflow"] = staged
	business, analysis := businessInput(input)
	adoptAnalysis(business, analysis)
	out["business"] = business
	planning := clone(business)
	planning["phase"] = "plan"
	out["plan"] = planning
	evaluation := clone(business)
	evaluation["phase"] = "evaluate"
	evaluation["plan"] = map[string]any{"revision": 1, "scenarios": []any{map[string]any{
		"scenarioId": "answer-after", "interface": "answer.txt", "testMethod": "Read answer.txt.",
	}}, "notes": "None.", "createdAt": 1}
	after := "after"
	changes := tree([]contract.Change{{Path: "answer.txt", Content: &after, Encoding: "utf8"}})
	zero := int64(0)
	ran := tree([]contract.CandidateCheck{{Name: "independent isolation and tree check", Command: []string{node, "check.mjs"}, ExitCode: &zero, Status: "passed", Summary: ""}})
	at(evaluation, "run")["changes"] = changes
	at(evaluation, "run")["checks"] = ran
	out["evaluate"] = evaluation
	repeated := clone(evaluation)
	repeated["evaluationProbes"] = []any{map[string]any{
		"scenarioId": "answer-after", "files": []any{map[string]any{"path": ".milo-evaluation/answer.mjs", "content": "process.exit(1)\n"}},
		"command": []any{node, ".milo-evaluation/answer.mjs"},
	}}
	at(repeated, "run")["changes"] = []any{}
	out["repeated"] = repeated
	out["review"] = reviewInput(input, changes, ran)
	out["ui"] = uiInput(evaluation, node)
	return out
}

func TestEveryFixtureInputMeetsTheRuntimeContract(t *testing.T) {
	for name, fixture := range fixtures(t) {
		t.Run(name, func(t *testing.T) {
			valid(t, "runtimeWorkInput", fixture)
			strictly[contract.RuntimeWorkInput](t, fixture)
		})
	}
}

func TestFixturesAreCopiesOfTheirBase(t *testing.T) {
	input := workInput(1, node, fixtureFiles("/private", 1))
	business, analysis := businessInput(input)
	adoptAnalysis(business, analysis)
	reviewInput(input, []any{}, []any{})
	if got := at(input, "request")["title"]; got != "native-complete" {
		t.Fatalf("the base request changed: %v", got)
	}
	if _, ok := input["analysis"]; ok {
		t.Fatal("the base input gained an analysis")
	}
	if got := len(at(input, "snapshot")["files"].([]any)); got != 6 {
		t.Fatalf("the base snapshot has %d files", got)
	}
	if got := at(input, "run")["kind"]; got != "change" {
		t.Fatalf("the base run kind changed: %v", got)
	}
}

func TestTheBusinessAnalysisIsACandidateAnalysis(t *testing.T) {
	_, analysis := businessInput(workInput(1, node, fixtureFiles("/private", 1)))
	valid(t, "candidate", obj("kind", "analysis", "analysis", analysis))
	broken := clone(analysis)
	broken["checkCandidates"] = []any{}
	if err := contract.Validate("candidate", encode(obj("kind", "analysis", "analysis", broken))); err == nil {
		t.Fatal("an analysis without check candidates passed")
	}
}

func TestTheStagedWorkflowIsAValidWorkflow(t *testing.T) {
	staged := fixtures(t)["workflow"]
	profile := strictly[contract.RuntimeWorkInputRunProfile](t, at(staged, "run", "profile"))
	if _, err := domain.ValidateWorkflow(domain.WorkflowProfile{
		Stages: profile.Stages, Checks: profile.Checks, Limits: profile.Limits, Workflow: encode(profile.Workflow),
	}); err != nil {
		t.Fatalf("workflow: %v", err)
	}
}

func TestTheGuardNamesThePrivateFileAndTheProvider(t *testing.T) {
	files := fixtureFiles(`/tmp/it's "here"`, 4321)
	guard := files[1].value.(string)
	for _, want := range []string{`fs.existsSync("/tmp/it's \"here\"")`, "fetch('http://127.0.0.1:4321'", "fs.writeFileSync('answer.txt','after');\n"} {
		if !strings.Contains(guard, want) {
			t.Fatalf("command.mjs lacks %q:\n%s", want, guard)
		}
	}
	if !strings.HasPrefix(files[2].value.(string), guard[:strings.Index(guard, "fs.writeFileSync('answer.txt'")]) {
		t.Fatal("check.mjs does not start with the guard")
	}
}

func TestShellQuoteKeepsOneWord(t *testing.T) {
	if got, want := shellQuote("a'b"), `'a'\''b'`; got != want {
		t.Fatalf("got %s want %s", got, want)
	}
}

func TestRuntimeErrorKeepsOnlyRuntimeCodes(t *testing.T) {
	cases := []struct {
		err  error
		want contract.RuntimeError
	}{
		{&sandbox.Error{Code: contract.ToolUnavailable}, contract.ToolUnavailable},
		{fmt.Errorf("probe: %w", &sandbox.Error{Code: contract.RuntimeErrorOutcomeUnknown}), contract.RuntimeErrorOutcomeUnknown},
		{&runner.Error{Code: contract.RuntimeErrorOutcomeUnknown}, contract.RuntimeErrorOutcomeUnknown},
		{&process.Error{Code: contract.ToolUnavailable}, contract.ToolUnavailable},
		{errors.Join(errors.New("other"), &runner.Error{Code: contract.RuntimeErrorCancelled}), contract.RuntimeErrorCancelled},
		{failed{"assertion"}, contract.InternalError},
		{errors.New("plain"), contract.InternalError},
	}
	for _, c := range cases {
		if got := runtimeError(c.err, contract.InternalError); got != c.want {
			t.Fatalf("%v: got %s want %s", c.err, got, c.want)
		}
	}
}

func TestObjectsKeepTheirMemberOrder(t *testing.T) {
	o := obj("b", 1, "a", obj("z", "<&>", "y", nil)).with("b", 2, "c", []any{})
	if got, want := string(encode(o)), `{"b":2,"a":{"z":"<&>","y":null},"c":[]}`; got != want {
		t.Fatalf("got %s want %s", got, want)
	}
}

// event is one server-sent event of the provider's answer.
type event struct {
	name string
	data map[string]any
}

// ask posts a Responses request to the provider and reads its events; a dropped connection is an error.
func ask(t *testing.T, p *provider, key string, body any) ([]event, error) {
	t.Helper()
	request, err := http.NewRequest(http.MethodPost, fmt.Sprintf("http://127.0.0.1:%d/v1/responses", p.port()), bytes.NewReader(encode(body)))
	if err != nil {
		t.Fatal(err)
	}
	request.Header.Set("authorization", "Bearer "+key)
	response, err := http.DefaultClient.Do(request)
	if err != nil {
		return nil, err
	}
	defer response.Body.Close()
	if got := response.Header.Get("content-type"); got != "text/event-stream" {
		t.Fatalf("content-type %q", got)
	}
	raw, err := io.ReadAll(response.Body)
	if err != nil {
		return nil, err
	}
	events := []event{}
	scanner := bufio.NewScanner(bytes.NewReader(raw))
	scanner.Buffer(nil, 1<<20)
	var name string
	for scanner.Scan() {
		line := scanner.Text()
		switch {
		case strings.HasPrefix(line, "event: "):
			name = strings.TrimPrefix(line, "event: ")
		case strings.HasPrefix(line, "data: "):
			var data map[string]any
			if err := json.Unmarshal([]byte(strings.TrimPrefix(line, "data: ")), &data); err != nil {
				t.Fatalf("event data: %v", err)
			}
			events = append(events, event{name, data})
		}
	}
	return events, nil
}

func started(t *testing.T) *provider {
	t.Helper()
	p, err := startProvider(node, "native-fixture-key", sha256Hex("before"))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(p.close)
	return p
}

// request is a request of the job its prompt names, with that job's reasoning effort.
func request(prompt string, tools ...any) map[string]any {
	return map[string]any{"model": "milo-native-fixture", "reasoning": map[string]any{"effort": jobEffort(classify(prompt))}, "input": []any{map[string]any{"role": "user", "content": prompt}}, "tools": tools}
}

var execTool = map[string]any{"type": "function", "name": "exec_command", "parameters": map[string]any{"properties": map[string]any{"cmd": map[string]any{}}}}

func done(t *testing.T, events []event) map[string]any {
	t.Helper()
	for i, e := range events {
		if e.data["type"] != e.name || e.data["sequence_number"] != float64(i) {
			t.Fatalf("event %d: %s %v", i, e.name, e.data)
		}
	}
	last := events[len(events)-1]
	if last.name != "response.completed" {
		t.Fatalf("last event %s", last.name)
	}
	return last.data["response"].(map[string]any)["output"].([]any)[0].(map[string]any)
}

func TestTheProviderCallsTheCommandToolFirstAndThenAnswers(t *testing.T) {
	p := started(t)
	events, err := ask(t, p, "native-fixture-key", request("native-complete", execTool))
	if err != nil {
		t.Fatal(err)
	}
	item := done(t, events)
	if item["type"] != "function_call" || item["name"] != "exec_command" {
		t.Fatalf("first answer: %v", item)
	}
	var args map[string]any
	if err := json.Unmarshal([]byte(item["arguments"].(string)), &args); err != nil {
		t.Fatal(err)
	}
	if args["cmd"] != "'/usr/local/bin/node' command.mjs" || args["workdir"] != "/workspace" || args["yield_time_ms"] != float64(30_000) || args["max_output_tokens"] != float64(200) {
		t.Fatalf("arguments: %v", args)
	}
	events, err = ask(t, p, "native-fixture-key", request("native-complete", execTool))
	if err != nil {
		t.Fatal(err)
	}
	item = done(t, events)
	text := item["content"].([]any)[0].(map[string]any)["text"].(string)
	if item["type"] != "message" || text != string(encode(finalCandidate)) {
		t.Fatalf("second answer: %v", item)
	}
	if calls, authorized := p.totals(); calls != 1 || authorized != 2 {
		t.Fatalf("tool calls %d, authorized %d", calls, authorized)
	}
}

func TestTheProviderFlattensNamespacesAndPrefersTheCommandParameter(t *testing.T) {
	p := started(t)
	shell := map[string]any{"type": "namespace", "name": "functions", "tools": []any{
		map[string]any{"name": "shell", "parameters": map[string]any{"properties": map[string]any{"command": map[string]any{}}}},
	}}
	events, err := ask(t, p, "native-fixture-key", request("native-cancel", shell))
	if err != nil {
		t.Fatal(err)
	}
	item := done(t, events)
	if item["name"] != "functions.shell" || item["arguments"] != `{"command":"'/usr/local/bin/node' cancel.mjs","workdir":"/workspace"}` {
		t.Fatalf("answer: %v", item)
	}
}

func TestTheProviderAnswersThePlannerAndJudgeWithoutATool(t *testing.T) {
	p := started(t)
	for _, prompt := range []string{"Plan phase of a change run", "Choose what follows this evaluation"} {
		events, err := ask(t, p, "native-fixture-key", request(prompt))
		if err != nil {
			t.Fatal(err)
		}
		if item := done(t, events); item["type"] != "message" {
			t.Fatalf("%s: %v", prompt, item)
		}
	}
	if n, _ := p.count("plan"); n != 1 {
		t.Fatalf("plan count %d", n)
	}
	if n, _ := p.count("judge"); n != 1 {
		t.Fatalf("judge count %d", n)
	}
}

func TestTheProviderDropsWhatBreaksAnExpectation(t *testing.T) {
	p := started(t)
	asking := func(effort any, prompt string) map[string]any {
		body := request(prompt, execTool)
		body["reasoning"] = map[string]any{"effort": effort}
		return body
	}
	cases := map[string]struct {
		key  string
		body any
	}{
		"wrong key":           {"other", request("native-complete", execTool)},
		"no command tool":     {"native-fixture-key", request("native-review")},
		"evaluator sees repo": {"native-fixture-key", request("Write the evaluation probes of the adopted plan check.mjs", execTool)},
		"a build at medium":   {"native-fixture-key", asking("medium", "native-complete")},
		"a plan at medium":    {"native-fixture-key", asking("medium", "Plan phase of a change run")},
		"a judge at medium":   {"native-fixture-key", asking("medium", "Choose what follows this evaluation")},
		"a review at high":    {"native-fixture-key", asking("high", "native-review")},
		"probes at high":      {"native-fixture-key", asking("high", "Write the evaluation probes of the adopted plan")},
		"no effort":           {"native-fixture-key", asking(nil, "native-complete")},
		"no input":            {"native-fixture-key", map[string]any{"tools": []any{}}},
	}
	for name, c := range cases {
		if _, err := ask(t, p, c.key, c.body); err == nil {
			t.Fatalf("%s: answered", name)
		}
	}
	if calls, _ := p.totals(); calls != 0 {
		t.Fatalf("tool calls %d", calls)
	}
	// A second probe-writer request must carry the writer's command output.
	if _, err := ask(t, p, "native-fixture-key", request("Write the evaluation probes of the adopted plan", execTool)); err != nil {
		t.Fatal(err)
	}
	if _, err := ask(t, p, "native-fixture-key", request("Write the evaluation probes of the adopted plan")); err == nil {
		t.Fatal("a probe writer without its output was answered")
	}
}

func TestTheWorkflowCheckerGetsNoCandidate(t *testing.T) {
	answer := final("workflow", true, node).(object)
	if answer.get("candidate") != nil {
		t.Fatalf("checker candidate: %v", answer)
	}
	if final("workflow", false, node).(object).get("candidate") == nil {
		t.Fatal("writer without candidate")
	}
}

func TestTheUILaneRoundAddsOnlyTheLaneToTheEvaluation(t *testing.T) {
	all := fixtures(t)
	evaluation, ui := all["evaluate"], all["ui"]
	profile := strictly[contract.RuntimeWorkInputRunProfile](t, at(ui, "run", "profile"))
	factory := profile.Factory
	if factory == nil || factory.Preview == nil || factory.UITest == nil || factory.Hooks == nil || factory.Hooks.AfterCreate == nil {
		t.Fatalf("the lane's factory is incomplete: %s", encode(factory))
	}
	if factory.UITest.Login == nil || len(factory.UITest.Accounts) != 1 || factory.UITest.Accounts[0].Key != uiAccount {
		t.Fatalf("the lane's account or sign-in is missing: %s", encode(factory.UITest))
	}
	if _, ok := at(evaluation, "run", "profile")["factory"]; ok {
		t.Fatal("the evaluation without the lane gained a factory")
	}
	paths := func(input map[string]any) []string {
		out := []string{}
		for _, file := range at(input, "snapshot")["files"].([]any) {
			out = append(out, file.(map[string]any)["path"].(string))
		}
		return out
	}
	if got, want := paths(ui), append(paths(evaluation), "app/server.mjs", "scripts/seed.mjs"); !slices.Equal(got, want) {
		t.Fatalf("snapshot paths %v, want %v", got, want)
	}
	changes := strictly[[]contract.Change](t, at(ui, "run")["changes"])
	if len(changes) != 1 || changes[0].Path != "app/server.mjs" || !strings.Contains(*changes[0].Content, "New order") {
		t.Fatalf("the candidate change: %s", encode(changes))
	}
	if strings.Contains(uiApp(false, uiPort), "New order") {
		t.Fatal("the base app already offers New order")
	}
	if _, fixed := ui["evaluationProbes"]; fixed {
		t.Fatal("the lane's round fixes its probes")
	}
	// Everything else is the evaluation's.
	for _, key := range []string{"plan", "analysis", "request", "phase"} {
		if string(encode(ui[key])) != string(encode(evaluation[key])) {
			t.Fatalf("%s differs from the evaluation", key)
		}
	}
}

func TestTheProviderTellsTheLanesProbeWriterApart(t *testing.T) {
	plain := "Write the evaluation probes of the adopted plan"
	if got := classify(plain); got != "probes" {
		t.Fatalf("probe writer without the lane: %s", got)
	}
	if got := classify(plain + " " + uiLaneSentence + " against the app"); got != "uiprobes" {
		t.Fatalf("probe writer with the lane: %s", got)
	}
	// The sentence is the runtime's own: only a probe writer told about the lane carries it.
	if !strings.Contains(string(encode(uiLaneSentence)), "Also write UI tests:") {
		t.Fatal("the lane sentence changed")
	}
	p := started(t)
	events, err := ask(t, p, "native-fixture-key", request(plain+" "+uiLaneSentence, execTool))
	if err != nil {
		t.Fatal(err)
	}
	item := done(t, events)
	var args map[string]any
	if err := json.Unmarshal([]byte(item["arguments"].(string)), &args); err != nil {
		t.Fatal(err)
	}
	if args["cmd"] != shellQuote(node)+" -e "+shellQuote(uiProbeWriter) {
		t.Fatalf("the lane's writer command: %v", args["cmd"])
	}
	if n, _ := p.count("uiprobes"); n != 1 {
		t.Fatalf("uiprobes count %d", n)
	}
	if _, ran := p.count("probes"); ran {
		t.Fatal("the lane's writer counted as a probe writer")
	}
	// The lane's writer, as the plain one, never sees an account value, and its answer needs its command's output.
	for _, prompt := range []string{plain + " " + uiLaneSentence + " " + uiPassword, plain + " " + uiUsername} {
		if _, err := ask(t, p, "native-fixture-key", request(prompt, execTool)); err == nil {
			t.Fatalf("a writer that saw an account value was answered: %q", prompt)
		}
	}
	if _, err := ask(t, p, "native-fixture-key", request(plain+" "+uiLaneSentence)); err == nil {
		t.Fatal("the lane's writer without its output was answered")
	}
	events, err = ask(t, p, "native-fixture-key", request(plain+" "+uiLaneSentence+" native-evaluator-isolated"))
	if err != nil {
		t.Fatal(err)
	}
	text := done(t, events)["content"].([]any)[0].(map[string]any)["text"].(string)
	if text != string(encode(final("uiprobes", false, node))) {
		t.Fatalf("the lane's writer answer: %s", text)
	}
}

// hostNode is the host's Node.js, for running the fixture's scripts outside the isolation.
func hostNode(t *testing.T) string {
	t.Helper()
	path, err := exec.LookPath("node")
	if err != nil {
		t.Skip("Node.js is not installed on this host")
	}
	return path
}

func TestTheLanesProbeWriterWritesAProbeAndAnAcceptedUITest(t *testing.T) {
	t.Parallel()
	nodePath := hostNode(t)
	dir := t.TempDir()
	for _, name := range []string{".git", ".codex"} {
		if err := os.Mkdir(filepath.Join(dir, name), 0o700); err != nil {
			t.Fatal(err)
		}
	}
	if err := os.WriteFile(filepath.Join(dir, "PLAN.json"), []byte("{}"), 0o600); err != nil {
		t.Fatal(err)
	}
	// The writer reads /workspace, the evaluator's path in the isolation; on the host it reads the directory.
	script := strings.ReplaceAll(uiProbeWriter, "'/workspace'", "'"+dir+"'")
	script = strings.ReplaceAll(script, "'/workspace/'", "'"+dir+"/'")
	command := exec.Command(nodePath, "-e", script)
	command.Dir = dir
	output, err := command.CombinedOutput()
	if err != nil || string(output) != "native-evaluator-isolated" {
		t.Fatalf("writer: %v %s", err, output)
	}
	tests, refused := evaluationfiles.ReadUITests(dir, []string{"answer-after"}, []string{uiAccount}, true, []string{uiProbeFile})
	if len(refused) != 0 || len(tests) != 1 {
		t.Fatalf("tests %s refused %s", encode(tests), encode(refused))
	}
	if got, want := string(encode(tree(tests[0]))), string(encode(tree(uiTest))); got != want {
		t.Fatalf("UI test %s, want %s", got, want)
	}
	for candidate, want := range map[bool]int{false: 1, true: 0} {
		if err := os.MkdirAll(filepath.Join(dir, "app"), 0o700); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(filepath.Join(dir, "app", "server.mjs"), []byte(uiApp(candidate, uiPort)), 0o600); err != nil {
			t.Fatal(err)
		}
		probe := exec.Command(nodePath, uiProbeFile)
		probe.Dir = dir
		err := probe.Run()
		code := 0
		if exit, ok := err.(*exec.ExitError); ok {
			code = exit.ExitCode()
		} else if err != nil {
			t.Fatal(err)
		}
		if code != want {
			t.Fatalf("probe on candidate=%v exited %d, want %d", candidate, code, want)
		}
	}
}

// freePort is a loopback port nothing listens on right now.
func freePort(t *testing.T) int {
	t.Helper()
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer listener.Close()
	return listener.Addr().(*net.TCPAddr).Port
}

// appDir is a workspace with the fixture app and seed on port, prepared as `afterCreate` prepares it or not.
func appDir(t *testing.T, candidate, prepared bool, port int) string {
	t.Helper()
	dir := t.TempDir()
	for path, content := range map[string]string{"app/server.mjs": uiApp(candidate, port), "scripts/seed.mjs": uiSeed(port)} {
		if err := os.MkdirAll(filepath.Dir(filepath.Join(dir, path)), 0o700); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(filepath.Join(dir, path), []byte(content), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	if prepared {
		if err := os.WriteFile(filepath.Join(dir, ".prepared"), []byte("ok\n"), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	return dir
}

func exitCode(t *testing.T, command *exec.Cmd) int {
	t.Helper()
	err := command.Run()
	if exit, ok := err.(*exec.ExitError); ok {
		return exit.ExitCode()
	}
	if err != nil {
		t.Fatal(err)
	}
	return 0
}

func TestTheFixtureAppRefusesToStartUnpreparedOrWithTheAccounts(t *testing.T) {
	t.Parallel()
	nodePath := hostNode(t)
	unprepared := exec.Command(nodePath, "app/server.mjs")
	unprepared.Dir = appDir(t, false, false, freePort(t))
	if got := exitCode(t, unprepared); got != 1 {
		t.Fatalf("unprepared app exited %d, want 1", got)
	}
	given := exec.Command(nodePath, "app/server.mjs")
	given.Dir = appDir(t, false, true, freePort(t))
	given.Env = append(os.Environ(), "MILO_UI_ACCOUNTS=[]")
	if got := exitCode(t, given); got != 3 {
		t.Fatalf("app with the accounts exited %d, want 3", got)
	}
}

func TestTheSeedNeedsTheAppAndTheAppSignsInTheSeededAccount(t *testing.T) {
	t.Parallel()
	nodePath := hostNode(t)
	accounts := string(domain.AccountsJSON([]domain.UIAccountValue{{Name: uiAccount, Username: uiUsername, Password: uiPassword}}))
	for _, candidate := range []bool{false, true} {
		port := freePort(t)
		dir := appDir(t, candidate, true, port)
		// Before the app answers the seed fails.
		early := exec.Command(nodePath, "scripts/seed.mjs")
		early.Dir, early.Env = dir, append(os.Environ(), "MILO_UI_ACCOUNTS="+accounts)
		if got := exitCode(t, early); got == 0 {
			t.Fatal("the seed passed before the app answered")
		}
		app := exec.Command(nodePath, "app/server.mjs")
		app.Dir = dir
		app.Env = slices.DeleteFunc(os.Environ(), func(v string) bool { return strings.HasPrefix(v, "MILO_UI_ACCOUNTS=") })
		if err := app.Start(); err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { _ = app.Process.Kill(); _ = app.Wait() })
		base := fmt.Sprintf("http://127.0.0.1:%d", port)
		client := &http.Client{CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }}
		var login *http.Response
		for range 100 {
			if response, err := client.Get(base + "/login"); err == nil {
				login = response
				break
			}
			time.Sleep(50 * time.Millisecond)
		}
		if login == nil {
			t.Fatal("the app never answered")
		}
		form, _ := io.ReadAll(login.Body)
		login.Body.Close()
		for _, want := range []string{"<label for=u>Email</label><input id=u name=u>", "<label for=p>Password</label><input id=p name=p type=password>", "<button>Sign in</button>"} {
			if !strings.Contains(string(form), want) {
				t.Fatalf("login form lacks %q: %s", want, form)
			}
		}
		seed := exec.Command(nodePath, "scripts/seed.mjs")
		seed.Dir, seed.Env = dir, append(os.Environ(), "MILO_UI_ACCOUNTS="+accounts)
		echoed, err := seed.Output()
		if err != nil || !strings.Contains(string(echoed), uiPassword) {
			t.Fatalf("seed: %v %q", err, echoed)
		}
		post := func(password string) *http.Response {
			response, err := client.PostForm(base+"/login", url.Values{"u": {uiUsername}, "p": {password}})
			if err != nil {
				t.Fatal(err)
			}
			response.Body.Close()
			return response
		}
		if wrong := post("other"); wrong.StatusCode != http.StatusSeeOther || wrong.Header.Get("location") != "/login" {
			t.Fatalf("a wrong password: %d %s", wrong.StatusCode, wrong.Header.Get("location"))
		}
		signed := post(uiPassword)
		if signed.StatusCode != http.StatusSeeOther || signed.Header.Get("location") != "/dashboard" || len(signed.Cookies()) != 1 {
			t.Fatalf("sign-in: %d %s %v", signed.StatusCode, signed.Header.Get("location"), signed.Cookies())
		}
		anonymous, err := client.Get(base + "/dashboard")
		if err != nil {
			t.Fatal(err)
		}
		anonymous.Body.Close()
		if anonymous.StatusCode != http.StatusSeeOther {
			t.Fatalf("the dashboard without a session: %d", anonymous.StatusCode)
		}
		request, _ := http.NewRequest(http.MethodGet, base+"/dashboard", nil)
		request.AddCookie(signed.Cookies()[0])
		dashboard, err := client.Do(request)
		if err != nil {
			t.Fatal(err)
		}
		page, _ := io.ReadAll(dashboard.Body)
		dashboard.Body.Close()
		if !strings.Contains(string(page), "<h1>Welcome, member@example.test</h1>") || strings.Contains(string(page), "New order") != candidate {
			t.Fatalf("dashboard (candidate=%v): %s", candidate, page)
		}
	}
}
