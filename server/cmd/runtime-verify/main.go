// Command runtime-verify is the work runtime image's native gate. It uses the image's real pinned Codex CLI,
// mise and kernel namespaces, never mocks, to verify the isolation, the runner, the model gateway, the
// language tools and readiness, against a local Responses provider and a fixture repository.
//
// It reads MILO_NATIVE_TOOLS_ROOT (the pinned plugins' directory, /opt/milo/tools when unset) and
// MILO_NATIVE_CODEX_EXECUTABLE (the Codex CLI; the first `codex` on PATH when unset or empty). With
// --expect-unavailable it passes only when the actual isolation probe fails as tool_unavailable, for a host
// that denies the namespaces. It prints one JSON line of what it observed and exits 0 when the gate passed;
// any failure prints a fixed line on standard error, never its cause, and exits 1. The temporary task root is
// kept only when a process's end could not be confirmed.
package main

import (
	"context"
	"encoding/json"
	"errors"
	"math"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"time"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/runtime/app"
	"github.com/haandol/milo/server/internal/runtime/gateway"
	"github.com/haandol/milo/server/internal/runtime/languagetools"
	"github.com/haandol/milo/server/internal/runtime/process"
	"github.com/haandol/milo/server/internal/runtime/runner"
	"github.com/haandol/milo/server/internal/runtime/sandbox"
)

func main() {
	os.Exit(verify(context.Background(), os.Args[1:]))
}

// stage names the gate's step in progress, in its own fixed words, for the failure line; stageMS is how long
// each finished step took, which the gate reports.
var (
	stage      = "configuration"
	stageStart = time.Now()
	stageMS    = map[string]int64{}
)

// enter ends the step in progress, recording its time, and starts the named one.
func enter(name string) {
	stageMS[stage] = time.Since(stageStart).Milliseconds()
	stage, stageStart = name, time.Now()
}

// verify runs the gate and returns the process's exit code.
func verify(ctx context.Context, args []string) (code int) {
	expectUnavailable := slices.Contains(args, "--expect-unavailable")
	root, err := os.MkdirTemp("", "milo-native-validation-")
	if err != nil {
		os.Stderr.WriteString("Native AgentCore validation failed; no simulated isolation was substituted.\n")
		return 1
	}
	preserve := false
	defer func() {
		if !preserve {
			_ = os.RemoveAll(root)
		}
	}()
	defer func() {
		recovered := recover()
		if recovered == nil {
			return
		}
		err, ok := recovered.(error)
		if !ok {
			err = errors.New("gate failure")
		}
		preserve = runtimeError(err, contract.InternalError) == contract.RuntimeErrorOutcomeUnknown
		os.Stderr.WriteString("Native AgentCore validation failed; no simulated isolation was substituted.\n")
		// Which expectation failed, in the gate's own fixed words, or only the failure's runtime code: never the
		// text of a command, the provider or the model.
		os.Stderr.WriteString("Stage: " + stage + " after " + strconv.FormatInt(time.Since(stageStart).Milliseconds(), 10) + " ms\n")
		var expectation failed
		if errors.As(err, &expectation) {
			os.Stderr.WriteString("Failed expectation: " + expectation.message + "\n")
		} else {
			os.Stderr.WriteString("Failure: " + string(runtimeError(err, contract.InternalError)) + "\n")
		}
		code = 1
	}()
	return run(ctx, root, expectUnavailable, &preserve)
}

// run is the gate inside its temporary root; a failed expectation panics to verify's recovery.
func run(ctx context.Context, root string, expectUnavailable bool, preserve *bool) int {
	modelKeyReads := 0
	toolsRoot, ok := os.LookupEnv("MILO_NATIVE_TOOLS_ROOT")
	if !ok {
		toolsRoot = "/opt/milo/tools"
	}
	codexExecutable := os.Getenv("MILO_NATIVE_CODEX_EXECUTABLE")
	if codexExecutable == "" {
		for _, directory := range strings.Split(os.Getenv("PATH"), string(os.PathListSeparator)) {
			candidate := filepath.Join(directory, "codex")
			// Find an existing installation only.
			if _, err := os.Stat(candidate); err == nil {
				codexExecutable = candidate
				break
			}
		}
	}
	ensure(codexExecutable != "", "Pinned Codex must already be installed in the runtime image.")
	// The path stays as found, a link in the image, because the runtime gives its isolation that same path.
	readRoots, err := sandbox.CodexInstallationRoots(codexExecutable)
	must(err)
	options := sandbox.Options{
		CodexExecutable:    codexExecutable,
		ADRWriterPath:      filepath.Join(toolsRoot, "adr-writer"),
		OntologyWriterPath: filepath.Join(toolsRoot, "ontology-writer"),
		RuntimeReadRoots:   readRoots,
		WorkRoot:           filepath.Join(root, "tasks"),
	}
	// Outside the isolation the catalog's path does not exist, so this configuration names none.
	outside := sandbox.New(options)
	model := fixtureModel()
	options.ModelCatalog, err = sandbox.WriteModelCatalog(app.ModelCatalogFile, root, model)
	must(err)
	ensure(options.ModelCatalog != "", "The image's model catalog must know the fixture model.")
	isolation := sandbox.New(options)
	// Configuration parsing must also be verified on hosts that deny native namespace creation.
	configurationHome := filepath.Join(root, "configuration")
	configurationTemp := filepath.Join(root, "configuration-temp")
	must(os.Mkdir(configurationHome, 0o777))
	must(os.Mkdir(configurationTemp, 0o777))
	native := func(command string, args []string, env map[string]string) process.Result {
		result, err := process.Run(ctx, command, args, process.Options{Timeout: 10 * time.Second, MaxOutputBytes: 64 * 1024, Env: env})
		must(err)
		return result
	}
	codexEnv := map[string]string{"CODEX_HOME": configurationHome, "TMPDIR": configurationTemp}
	configuration := native(codexExecutable,
		append(outside.CodexConfiguration(false, "", "", sandbox.EffortHigh, nil), "features", "list"), codexEnv)
	ensure(configuration.Terminated, "Pinned Codex configuration check must terminate.")
	ensure(exitedZero(configuration), "Pinned Codex must accept the provider and permission configuration.")
	// Installed language tools add a read grant and PATH entries; the pinned Codex must accept both.
	tooled := native(codexExecutable, append(outside.CodexConfiguration(false, "", "", sandbox.EffortHigh, &sandbox.Tools{
		Source: configurationTemp,
		Path:   []string{sandbox.LanguageToolsRoot + "/installs/python/3.13.1/bin"},
	}), "features", "list"), codexEnv)
	ensure(exitedZero(tooled), "Pinned Codex must accept the language tools configuration.")
	mise := native(sandbox.MiseExecutable, []string{"--version"},
		map[string]string{"HOME": configurationHome, "MISE_OFFLINE": "1", "MISE_CACHE_DIR": configurationTemp})
	ensure(exitedZero(mise), "The pinned mise must be executable at its absolute path.")
	ensure(strings.Contains(mise.Stdout, languagetools.MiseVersion), "The image must carry the pinned mise release.")
	helper := native("codex-linux-sandbox", []string{"--help"}, nil)
	ensure(helper.Terminated, "Pinned Codex sandbox helper must terminate.")
	ensure(exitedZero(helper), "The native sandbox helper must be executable on the fixed PATH.")
	ensure(strings.Contains(helper.Stdout, "Usage: codex-linux-sandbox"), "The sandbox helper must print its usage.")
	enter("readiness probe")
	readiness, err := isolation.Probe(ctx)
	if err != nil {
		code := runtimeError(err, contract.ToolUnavailable)
		*preserve = code == contract.RuntimeErrorOutcomeUnknown
		ensure(modelKeyReads == 0, "No model key may be read before readiness.")
		write(obj(
			"validation", "native-agentcore-runtime",
			"status", "unavailable",
			"error", code,
			"modelKeyReads", modelKeyReads,
			"reason", "Actual bwrap/unshare and pinned Codex permission-profile probe did not pass.",
		))
		if !expectUnavailable || code != contract.ToolUnavailable {
			return 1
		}
		return 0
	}
	ensure(!expectUnavailable, "Native isolation is available; run the full gate instead of asserting failure.")
	ensure(readiness.Codex != nil && *readiness.Codex == contract.CodexVersion, "Readiness must report the pinned Codex.")

	// The fixture repository's commands run with Bun as well: the gate passes in an image whose Node.js is unusable
	// (`runtime-gate` of compose.yaml), so nothing of Milo needs it. The delivery flows run a target repository's Node.js.
	bun := isolation.Bun()[0]
	provider, err := startProvider(bun, "native-fixture-key", sha256Hex("before"))
	must(err)
	privateFile := filepath.Join(root, "signed-grant-private")
	must(os.WriteFile(privateFile, []byte("private-grant-marker"), 0o666))
	// A fixture key is acquired only after the same probe used by production.
	modelKeyReads++
	models, err := gateway.Start(ctx, model, gateway.NewResponsesKeyBackend(gateway.ResponsesKeyOptions{
		Model:              model,
		LoadKey:            func(context.Context) (string, error) { return "native-fixture-key", nil },
		Endpoint:           "http://127.0.0.1:" + strconv.Itoa(provider.port()) + "/v1/",
		AllowLocalTestURLs: true,
	}))
	if err != nil {
		provider.close()
		panic(err)
	}
	defer func() {
		_ = models.Close()
		provider.close()
	}()

	now := time.Now().UnixMilli()
	input := workInput(now, bun, fixtureFiles(privateFile, provider.port()))
	work := runner.New(runner.Options{
		Isolation:  runner.Sandboxed(isolation),
		Readiness:  readiness,
		Model:      model,
		GatewayURL: models.BaseURL(),
	})
	perform := func(ctx context.Context, fixture map[string]any) *contract.RuntimeWorkResult {
		in := decode[contract.RuntimeWorkInput](fixture)
		result, err := work.Run(ctx, contract.RuntimeInput{Kind: contract.Perform, Work: &in}, runner.Hooks{})
		must(err)
		ensure(result.Work != nil, "The round must return a work result.")
		return result.Work
	}

	enter("modifying round")
	completed := perform(ctx, input)
	ensure(completed.Interrupted == nil, "The change must not be interrupted.")
	ensure(completed.Candidate.Kind == "change", "Unexpected candidate kind.")
	ensure(slices.ContainsFunc(completed.Candidate.Changes, func(change contract.Change) bool {
		return change.Path == "answer.txt" && change.Content != nil && *change.Content == "after"
	}), "The change must store after.")
	ensure(slices.Equal(checkStatuses(completed.Candidate.Checks), []string{"passed"}), "The registered check must pass.")
	// The modifying round ran on the pinned app-server: one thread, one turn, its totals counted once.
	turns := int64(-1)
	if completed.Usage != nil && completed.Usage.Turns != nil {
		turns = *completed.Usage.Turns
	}
	ensure(turns == 1, "The modifying round must run as one app-server turn (turns: %v).", turns)

	staged := clone(input)
	at(staged, "request")["title"] = "native-workflow"
	profile := at(staged, "run", "profile")
	checks := decode[[]contract.Check](profile["checks"])
	workflow := domain.DefaultWorkflow([]domain.Stage{"change"}, checks)
	writer := &workflow.Steps[0]
	writer.ID = "native-write"
	writer.RequiredChecks = []contract.Check{}
	writer.Outputs = []string{"change_candidate", "change_scope"}
	workflow.Entries = []contract.WorkflowEntry{{Stage: "change", StepID: writer.ID}}
	checker := decode[contract.WorkflowStep](*writer)
	checker.ID = "native-check"
	checker.Purpose = "Verify the delivered change."
	checker.Responsibility = "Return independent checks for the delivered source."
	checker.Inputs = append(slices.Clone(writer.Inputs), writer.Outputs...)
	checker.Outputs = []string{"development_check_results"}
	checker.RequiredChecks = checks
	workflow.Steps = append(workflow.Steps, checker)
	workflow.Handoffs = []contract.WorkflowHandoff{{From: workflow.Steps[0].ID, To: checker.ID, Artifacts: checker.Inputs}}
	profile["stages"] = []any{"change"}
	profile["workflow"] = tree(workflow)
	enter("staged workflow round")
	stagedResult := perform(ctx, staged)
	ensure(stagedResult.Interrupted == nil, "The workflow must not be interrupted.")
	ensure(stagedResult.Candidate.Kind == "change", "Unexpected candidate kind.")
	steps := []string{}
	for _, step := range stagedResult.WorkflowObservations {
		steps = append(steps, step.StepID)
	}
	ensure(stagedResult.WorkflowObservations != nil && slices.Equal(steps, []string{"native-write", "native-check"}),
		"The workflow must run the writer and then the checker.")
	stagedProfile := decode[contract.RuntimeWorkInputRunProfile](profile)
	must(domain.ValidateWorkflowExecution(domain.WorkflowProfile{
		Stages:   stagedProfile.Stages,
		Checks:   stagedProfile.Checks,
		Limits:   stagedProfile.Limits,
		Workflow: encode(stagedProfile.Workflow),
	}, "change", stagedResult.WorkflowObservations))
	ensure(number(at(staged, "run")["rounds"]) == 1, "The workflow must stay in one round.")

	business, analysis := businessInput(input)
	must(contract.Validate("candidate", encode(obj("kind", "analysis", "analysis", analysis))))
	adoptAnalysis(business, analysis)
	enter("business verification round")
	businessResult := perform(ctx, business)
	ensure(businessResult.Interrupted == nil, "The build must not be interrupted.")
	ensure(businessResult.Candidate.Kind == "change", "Unexpected candidate kind.")
	// A build never evaluates: no planner, probe writer or judge ran.
	ensure(businessResult.BusinessAssessment == nil, "A build must not evaluate.")
	for _, job := range []string{"plan", "probes", "judge"} {
		_, ran := provider.count(job)
		ensure(!ran, "A build must not run %s.", job)
	}

	planning := clone(business)
	planning["phase"] = "plan"
	enter("planning round")
	planned := perform(ctx, planning)
	ensure(planned.Interrupted == nil, "The plan must not be interrupted.")
	ensure(planned.IsolationViolated == nil, "The plan must keep its isolation.")
	ensure(planned.Plan != nil, "The plan phase must return a plan.")
	scenarios := []string{}
	for _, scenario := range planned.Plan.Scenarios {
		scenarios = append(scenarios, scenario.ScenarioID)
	}
	ensure(slices.Equal(scenarios, []string{"answer-after"}), "The plan must name the request's scenario.")
	ensure(counted(provider, "plan", 1), "One planner must run.")

	evaluation := clone(business)
	evaluation["phase"] = "evaluate"
	evaluation["plan"] = map[string]any{
		"revision":  1,
		"scenarios": tree(planned.Plan.Scenarios),
		"notes":     planned.Plan.Notes,
		"createdAt": now,
	}
	at(evaluation, "run")["changes"] = tree(businessResult.Candidate.Changes)
	at(evaluation, "run")["checks"] = tree(businessResult.Candidate.Checks)
	enter("evaluation round")
	evaluated := perform(ctx, evaluation)
	ensure(evaluated.Interrupted == nil, "The evaluation must not be interrupted.")
	assessment := evaluated.BusinessAssessment
	ensure(assessment != nil, "The evaluation must return its probes and receipts.")
	ensure(assessment.PlanRevision == 1, "The assessment must name the plan revision.")
	ensure(len(assessment.Probes) == 1, "The evaluation must write one probe.")
	// The runner ran the probe after the writer ended: it fails at the base and passes on the candidate.
	ensure(slices.Equal(receiptStatuses(assessment.Receipts), []string{"failed/passed"}),
		"The probe must fail at the base and pass on the candidate.")
	// Receipts that prove every scenario need no judge and carry no choice.
	ensure(assessment.Verdict == nil, "Proving receipts need no verdict.")
	ensure(counted(provider, "probes", 2), "The probe writer must run its command and answer.")
	_, judgedEarly := provider.count("judge")
	ensure(!judgedEarly, "Proving receipts need no judge.")

	// A later evaluation of the same plan revision gets the probes fixed; a candidate without the change fails
	// its probe on both sides, so a read-only judge chooses what follows.
	repeated := clone(evaluation)
	repeated["evaluationProbes"] = tree(assessment.Probes)
	at(repeated, "run")["changes"] = []any{}
	enter("judged round")
	judged := perform(ctx, repeated)
	ensure(judged.Interrupted == nil, "The repeated evaluation must not be interrupted.")
	ensure(judged.BusinessAssessment != nil &&
		slices.Equal(receiptStatuses(judged.BusinessAssessment.Receipts), []string{"failed/failed"}),
		"The fixed probe must fail on both sides without the change.")
	ensure(judged.BusinessAssessment.Verdict != nil && judged.BusinessAssessment.Verdict.Next == "rebuild",
		"The judge must choose a rebuild.")
	ensure(counted(provider, "probes", 2), "Fixed probes need no probe writer.")
	ensure(counted(provider, "judge", 1), "One judge must run.")

	enter("extra descriptors")
	descriptors := passDescriptors(ctx, isolation, root)

	enter("UI lane round")
	ui := uiRound(ctx, perform, provider, evaluation, bun)

	enter("review round")
	reviewResult := perform(ctx, reviewInput(input, tree(completed.Candidate.Changes), tree(completed.Candidate.Checks)))
	ensure(reviewResult.Candidate.Kind == "review", "The review must return a review candidate.")
	ensure(reviewResult.Interrupted == nil, "The review must not be interrupted.")
	reviews, _ := provider.count("review")
	ensure(reviews >= 2, "The review must run its command and answer.")

	enter("cancellation round")
	at(input, "request")["title"] = "native-cancel"
	cancelling, cancel := context.WithCancel(ctx)
	defer cancel()
	type outcome struct {
		result *contract.RuntimeWorkResult
		err    any
	}
	done := make(chan outcome, 1)
	go func() {
		defer func() {
			if recovered := recover(); recovered != nil {
				done <- outcome{err: recovered}
			}
		}()
		done <- outcome{result: perform(cancelling, input)}
	}()
	observed := func() bool {
		defer cancel()
		deadline := time.Now().Add(15 * time.Second)
		for time.Now().Before(deadline) {
			tasks, err := os.ReadDir(filepath.Join(root, "tasks"))
			must(err)
			for _, task := range tasks {
				if !strings.HasPrefix(task.Name(), "milo-work-") {
					continue
				}
				// A task that has not reached its command yet has no file.
				started, err := os.ReadFile(filepath.Join(root, "tasks", task.Name(), "workspace", "cancel-started"))
				if err == nil && string(started) == "yes" {
					return true
				}
			}
			time.Sleep(50 * time.Millisecond)
		}
		return false
	}()
	cancelledAt := time.Now()
	ended := <-done
	cancellationMS := int64(math.Ceil(float64(time.Since(cancelledAt)) / float64(time.Millisecond)))
	if ended.err != nil {
		panic(ended.err)
	}
	toolCalls, authorized := provider.totals()
	ensure(observed, "Native cancellation command must actually start.")
	ensure(ended.result.Interrupted != nil && *ended.result.Interrupted, "The cancelled round must be interrupted.")
	ensure(cancellationMS <= 30_000, "Cancellation must end within the termination window.")
	ensure(toolCalls == 7, "Every command job must call the real command tool once.")
	ensure(authorized >= 2, "The gateway must authenticate the provider requests.")
	write(obj(
		"validation", "native-cli-with-local-provider",
		"status", "passed",
		"codex", readiness.Codex,
		"adrWriter", readiness.AdrWriter,
		"ontologyWriter", readiness.OntologyWriter,
		"modelKeyReads", modelKeyReads,
		"toolCalls", toolCalls,
		"cancellationMs", cancellationMS,
		"stageMs", finishedStages(),
		"independentChecks", "passed",
		"appServer", "readiness started codex app-server in the isolation; the modifying round ran one thread turn",
		"workflowHandoff", "native-write -> native-check passed in one frozen iteration",
		"readOnlyReview", "actual review command denied writes and returned a public candidate",
		"businessVerification", "native read-only plan; probes written from the plan alone and run on the base and the candidate; read-only judge",
		"extraDescriptors", descriptors,
		"uiTestLane", ui,
	))
	return 0
}

// write prints one JSON line on standard output.
func write(value any) { _, _ = os.Stdout.Write(append(encode(value), '\n')) }

func exitedZero(result process.Result) bool { return result.Code != nil && *result.Code == 0 }

func checkStatuses(checks []contract.CandidateCheck) []string {
	out := []string{}
	for _, check := range checks {
		out = append(out, string(check.Status))
	}
	return out
}

// receiptStatuses is each receipt's base and candidate status, as `base/candidate`.
func receiptStatuses(receipts []contract.ProbeReceipt) []string {
	out := []string{}
	for _, receipt := range receipts {
		out = append(out, string(receipt.Base.Status)+"/"+string(receipt.Candidate.Status))
	}
	return out
}

// fixtureModel is an inference profile name of the first model the image's Codex bundles, so the gate runs with
// a catalog entry of the real catalog, as an installation does.
func fixtureModel() string {
	raw, err := os.ReadFile(app.ModelCatalogFile)
	must(err)
	var catalog struct {
		Models []struct {
			Slug string `json:"slug"`
		} `json:"models"`
	}
	must(json.Unmarshal(raw, &catalog))
	ensure(len(catalog.Models) > 0, "The image must carry the pinned Codex's model catalog.")
	return "native.openai." + catalog.Models[0].Slug
}

// counted reports whether the provider answered exactly want requests of job.
func counted(p *provider, job string, want int) bool {
	n, ok := p.count(job)
	return ok && n == want
}

func number(value any) float64 {
	n, _ := value.(float64)
	return n
}

// finishedStages are the steps' times, the step in progress ended now.
func finishedStages() map[string]any {
	enter("report")
	out := map[string]any{}
	for name, ms := range stageMS {
		out[name] = ms
	}
	return out
}
