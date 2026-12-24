package main

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"math"
	"os"
	"slices"
	"strings"
	"sync"
	"time"

	reviewdomain "github.com/haandol/milo/server/internal/api/features/review/domain"
	"github.com/haandol/milo/server/internal/api/platform"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

func evidencePayload(value any) string { return reviewdomain.EvidencePayload(value) }

// improvedDefinition is the factory definition an improvement point writes: a prompt template and a hook.
const improvedDefinition = "---\nhooks:\n  before_run: npm ci\n---\nRun the registered checks before returning.\n"

// screenPNG is a one-pixel PNG, the image a captured preview screen carries.
const screenPNG = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=="

// hold is the work a test holds until it releases it: one project's executions, or only a change run's phase
// of a plan revision (planRevision -1 before the first plan).
type hold struct {
	projectID    string
	phase        string
	planRevision float64
	released     chan struct{}
}

// runner is a controlled Code Runtime substitute: it answers every kind of work with the fixture's candidates,
// which a project's name prefix varies (see perform), and never runs a model or a check. Every input is first
// checked against the runtime contract, as the AgentCore runner's input is.
type runner struct {
	store      platform.StateStore
	candidates *candidates
	mu         sync.Mutex
	held       *hold
	executions map[string]bool
	// recorded is set once the fixture runtime's readiness was recorded.
	recorded bool
	// verification is how a baseline's factory-definition verification answers: "" passes every check;
	// "lint-excluded" passes every check but lint, which needs the network; "other-digest" does so for another
	// definition than the one it was given.
	verification string
}

var (
	_ runtimeplatform.Runner           = (*runner)(nil)
	_ runtimeplatform.ReadinessRecords = (*runner)(nil)
)

func newID() string {
	b := make([]byte, 16)
	_, _ = rand.Read(b)
	b[6] = b[6]&0x0f | 0x40
	b[8] = b[8]&0x3f | 0x80
	h := hex.EncodeToString(b)
	return h[0:8] + "-" + h[8:12] + "-" + h[12:16] + "-" + h[16:20] + "-" + h[20:]
}

// fixtureImage is the image revision the fixture's runtime reports.
var fixtureImage = strings.Repeat("f", 40)

func fixtureReadiness() runtimeplatform.ToolReadiness {
	return runtimeplatform.ToolReadiness{Codex: text("fixture"), AdrWriter: text("fixture"), OntologyWriter: text("fixture"),
		Runtime: true, ModelConfigured: true}
}

// Readiness is the fixture runtime's probe, which it records as the AgentCore runner records its probes.
func (r *runner) Readiness(ctx context.Context) (runtimeplatform.ToolReadiness, error) {
	r.probed(ctx)
	return fixtureReadiness(), nil
}

// guarded is the probe that guards new work; work that follows an execution an earlier step started skips it.
func (r *runner) guarded(ctx context.Context, lifecycle *runtimeplatform.Lifecycle) {
	if lifecycle == nil || lifecycle.Attach == "" {
		r.probed(ctx)
	}
}

// probed records the fixture runtime's readiness as each probe of the AgentCore runner does, but once: that
// runner writes an unchanged report again only after its refresh time. A failed write is dropped.
func (r *runner) probed(ctx context.Context) {
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.recorded {
		return
	}
	err := runtimeplatform.RecordReadiness(context.WithoutCancel(ctx), r.store, runtimeplatform.CheckedReadiness{
		Readiness: fixtureReadiness(), ImageRevision: fixtureImage, ObservedAt: time.Now().UnixMilli()})
	r.recorded = err == nil
}

// RecordedReadiness is the fixture runtime's recorded readiness: none until a probe ran.
func (r *runner) RecordedReadiness(ctx context.Context) (*runtimeplatform.CheckedReadiness, error) {
	return runtimeplatform.RecordedReadiness(ctx, r.store, fixtureImage)
}

// Recover leaves the named executions that still run to their runs; the fixture's executions collect no output.
func (r *runner) Recover(_ context.Context, followed map[string]bool, _ runtimeplatform.CollectedRounds) (runtimeplatform.Recovery, error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	recovery := runtimeplatform.Recovery{Terminated: true}
	if followed != nil {
		recovery.Followed = []string{}
		for id := range followed {
			if r.executions[id] {
				recovery.Followed = append(recovery.Followed, id)
			}
		}
		slices.Sort(recovery.Followed)
	}
	return recovery, nil
}

// allowance is a remaining time as the AgentCore runner sends it.
func allowance(ms float64) float64 {
	if ms > 0 && !math.IsInf(ms, 0) && !math.IsNaN(ms) {
		return math.Min(ms, runtimeplatform.MaxActiveMS)
	}
	return 1
}

// contractual refuses an input the strict runtime contract refuses, as the AgentCore runner does; a call that
// follows an execution an earlier step started sends nothing and is not checked.
func contractual(input *jsjson.Object, lifecycle *runtimeplatform.Lifecycle) error {
	if lifecycle != nil && lifecycle.Attach != "" {
		return nil
	}
	if err := rt.Validate("runtimeInput", jsjson.MustStringify(input)); err != nil {
		fmt.Fprintln(os.Stderr, "browser fixture: a runner input outside the runtime contract:", err)
		return domain.NewError(domain.InvalidInput)
	}
	return nil
}

func (r *runner) started(lifecycle *runtimeplatform.Lifecycle, ctx context.Context) (string, error) {
	id := newID()
	if lifecycle == nil || (lifecycle.Detach == nil && lifecycle.Attach == "") {
		return id, nil
	}
	if lifecycle.Attach != "" {
		r.mu.Lock()
		known := r.executions[lifecycle.Attach]
		r.mu.Unlock()
		if !known {
			return "", &runtimeplatform.InfrastructureFailure{Code: domain.NotReady}
		}
		return lifecycle.Attach, nil
	}
	if lifecycle.Waiting != nil {
		if err := lifecycle.Waiting(ctx); err != nil {
			return "", err
		}
	}
	if lifecycle.Started != nil {
		if _, err := lifecycle.Started(ctx, id); err != nil {
			return "", err
		}
	}
	r.mu.Lock()
	r.executions[id] = true
	r.mu.Unlock()
	return id, nil
}

// holds reports whether the test's hold applies to the input.
func (h *hold) holds(input *jsjson.Object) bool {
	if str(input, "run", "projectId") != h.projectID {
		return false
	}
	if h.phase == "" {
		return true
	}
	phase := str(input, "phase")
	if phase == "" {
		phase = "build"
	}
	revision, ok := num(input, "plan", "revision")
	if !ok {
		revision = -1
	}
	return str(input, "run", "kind") == "change" && phase == h.phase && revision == h.planRevision
}

func (r *runner) Perform(ctx context.Context, input any, lifecycle *runtimeplatform.Lifecycle) (*runtimeplatform.WorkResult, error) {
	work, _ := input.(*jsjson.Object)
	if work == nil {
		return nil, domain.NewError(domain.InvalidInput)
	}
	checked := spread(work, "remainingMs", allowance(numberOr(work, "remainingMs")))
	if err := contractual(jsjson.Obj("kind", "perform", "work", checked), lifecycle); err != nil {
		return nil, err
	}
	r.guarded(ctx, lifecycle)
	r.mu.Lock()
	held := r.held
	r.mu.Unlock()
	if held != nil && held.holds(work) {
		select {
		case <-held.released:
		case <-ctx.Done():
			return nil, domain.NewError(domain.Cancelled)
		}
	}
	id, err := r.started(lifecycle, ctx)
	if err != nil {
		return nil, err
	}
	result := r.perform(work)
	encoded := jsjson.MustStringify(result)
	var typed rt.RuntimeWorkResult
	if err := json.Unmarshal(encoded, &typed); err != nil {
		return nil, err
	}
	return &runtimeplatform.WorkResult{RuntimeWorkResult: typed, WorkID: id}, nil
}

func numberOr(value any, key string) float64 {
	number, _ := num(value, key)
	return number
}

// work is the fixture runner's answer: a plan or an evaluation for those phases of a change run, otherwise the
// controlled candidate with the workflow observation of a built-in step.
func (r *runner) work(input *jsjson.Object) *jsjson.Object {
	kind, phase := str(input, "run", "kind"), str(input, "phase")
	usage := jsjson.Obj("inputTokens", 1, "outputTokens", 1)
	if kind == "change" && phase == "plan" {
		scenarios := list(input, "analysis", "workScope", "scenarios")
		return jsjson.Obj("candidate", spread(evaluated(input), "summary", "Planned every required scenario."),
			"plan", jsjson.Obj("scenarios", mapped(scenarios, func(scenario any) any {
				id := str(scenario, "id")
				return jsjson.Obj("scenarioId", id,
					"interface", "The order lookup guide states the corrected wording for "+id+".",
					"testMethod", fmt.Sprintf("Read the guide with the input %q and expect %q.", str(scenario, "input"), str(scenario, "expectedOutcome")))
			}), "notes", "Controlled fixture plan.", "scenarioProblems", []any{}),
			"workflowObservations", []any{}, "model", "fixture-only", "toolVersion", "fixture", "usage", usage)
	}
	if kind == "change" && phase == "evaluate" {
		candidate := evaluated(input)
		result := jsjson.Obj("candidate", candidate)
		if value := assessment(input, candidate, &outcome{base: "failed", candidate: "passed"}); value != nil {
			result.Set("businessAssessment", value)
		}
		result.Set("workflowObservations", []any{})
		result.Set("model", "fixture-only")
		result.Set("toolVersion", "fixture")
		result.Set("usage", usage)
		return result
	}
	var ticketReview any
	if review := obj(input, "ticketReview"); review != nil && at(review, "fixed") != true {
		ticketReview = jsjson.Obj(
			"intent", jsjson.Obj("present", true, "text", "Customers stop abandoning checkout."),
			"goal", jsjson.Obj("present", true, "text", "Checkout completes in one step."),
			"kpi", jsjson.Obj("source", "supplemented", "text", "Checkout completion rate rises by 5 points."),
			"tension", jsjson.Obj("source", "supplemented", "text", "Refund requests must not rise."))
	}
	candidate := r.candidates.candidate(input, "feature", ticketReview)
	result := jsjson.Obj("candidate", candidate, "workflowObservations", r.observations(input, candidate),
		"model", "fixture-only", "toolVersion", "fixture", "usage", usage)
	if verification := obj(input, "factoryVerification"); verification != nil {
		preparation := []any{}
		if at(verification, "tools") != nil {
			preparation = append(preparation, jsjson.Obj("hook", "installTools", "status", "passed", "durationMs", 1, "output", ""))
		}
		if at(verification, "afterCreate") != nil {
			preparation = append(preparation, jsjson.Obj("hook", "afterCreate", "status", "passed", "durationMs", 1, "output", ""))
		}
		r.mu.Lock()
		mode := r.verification
		r.mu.Unlock()
		checks := mapped(list(verification, "checks"), func(check any) any {
			return spread(check.(*jsjson.Object), "status", "passed", "reason", nil, "step", "check", "exitCode", 0, "durationMs", 1)
		})
		answered := str(verification, "digest")
		if mode != "" {
			preparation = []any{}
			checks = mapped(list(verification, "checks"), func(check any) any {
				if str(check, "name") == "lint" {
					return spread(check.(*jsjson.Object), "status", "excluded", "reason", "network", "step", "check", "exitCode", 1, "durationMs", 5)
				}
				return spread(check.(*jsjson.Object), "status", "passed", "reason", nil, "step", "check", "exitCode", 0, "durationMs", 5)
			})
		}
		if mode == "other-digest" {
			answered = "another definition"
		}
		result.Set("factoryVerification", jsjson.Obj("digest", answered, "preparation", preparation, "checks", checks))
	}
	return result
}

// observations are the workflow observation of the run's one built-in step, none for a custom graph.
func (r *runner) observations(input *jsjson.Object, candidate *jsjson.Object) []any {
	kind := str(input, "run", "kind")
	profile := obj(input, "run", "profile")
	var parsed struct {
		Stages []domain.Stage            `json:"stages"`
		Checks []domain.DevelopmentCheck `json:"checks"`
		Limits rt.Limits                 `json:"limits"`
	}
	if err := json.Unmarshal(jsjson.MustStringify(profile), &parsed); err != nil {
		return []any{}
	}
	var raw json.RawMessage
	if workflow := at(profile, "workflow"); workflow != nil {
		raw = jsjson.MustStringify(workflow)
	}
	workflow, err := domain.ValidateWorkflow(domain.WorkflowProfile{Stages: parsed.Stages, Checks: parsed.Checks, Limits: parsed.Limits, Workflow: raw})
	if err != nil {
		return []any{}
	}
	var steps []rt.WorkflowStep
	for _, step := range workflow.Steps {
		if string(step.Stage) == kind {
			steps = append(steps, step)
		}
	}
	if len(steps) != 1 || str(candidate, "kind") != kind {
		return []any{}
	}
	step := steps[0]
	builtIn := domain.DefaultWorkflow([]domain.Stage{domain.Stage(kind)}, parsed.Checks).Steps[0]
	entered := slices.ContainsFunc(workflow.Entries, func(entry rt.WorkflowEntry) bool {
		return string(entry.Stage) == kind && entry.StepID == step.ID
	})
	handed := slices.ContainsFunc(workflow.Handoffs, func(handoff rt.WorkflowHandoff) bool {
		return handoff.From == step.ID || handoff.To == step.ID
	})
	same := func(a, b []string) bool {
		for _, id := range a {
			if !slices.Contains(b, id) {
				return false
			}
		}
		for _, id := range b {
			if !slices.Contains(a, id) {
				return false
			}
		}
		return true
	}
	if !entered || handed || !same(step.Inputs, builtIn.Inputs) || !same(step.Outputs, builtIn.Outputs) {
		return []any{}
	}
	checks := []any{}
	if kind == "change" {
		checks = deep(at(candidate, "checks")).([]any)
	}
	toAny := func(items []string) []any {
		values := make([]any, len(items))
		for i, item := range items {
			values[i] = item
		}
		return values
	}
	return []any{jsjson.Obj("stepId", step.ID, "inputs", toAny(builtIn.Inputs), "outputs", toAny(builtIn.Outputs), "checks", checks)}
}

// perform is the fixture runner's answer as the browser fixture varies it by the project's name prefix.
func (r *runner) perform(input *jsjson.Object) *jsjson.Object {
	result := r.work(input)
	candidate := obj(result, "candidate")
	kind := str(candidate, "kind")
	name := str(input, "project", "name")
	phase := str(input, "phase")
	// An improvement batch's point rewrites the factory definition's prompt template and hooks.
	if kind == "change" && strings.HasPrefix(str(input, "request", "title"), "팩토리 개선") {
		candidate.Set("changes", []any{fileChange("MILO.md", improvedDefinition)})
	}
	analysis := obj(candidate, "analysis")
	scope := obj(analysis, "workScope")
	// In projects named clarify-* analysis asks one business question until the request carries an answer.
	if kind == "analysis" && strings.HasPrefix(name, "clarify-") && !strings.Contains(str(input, "request", "body"), "### 추가 확인 답변") {
		analysis.Set("kind", "clarification")
		analysis.Set("uncertainties", []any{"환불을 허용하는 배송 후 기간을 확인해 주세요."})
	}
	// In projects named conflict-* analysis reports that code and approved documents state its first rule
	// differently.
	if kind == "analysis" && strings.HasPrefix(name, "conflict-") {
		list(scope, "rules")[0].(*jsjson.Object).Set("sourceVerdict", "conflicting")
	}
	// In projects named rounds-* the scope also covers an FAQ and a change takes two rounds. The first, in a new
	// workspace, corrects the guide but its probe still fails; the second continues from that accepted result in
	// the request's reused workspace and adds the FAQ.
	if strings.HasPrefix(name, "rounds-") {
		const faq = "docs/faq.md"
		if kind == "analysis" {
			analysis.Set("affectedPaths", append(list(analysis, "affectedPaths"), faq))
			for _, key := range []string{"workUnits", "sharedScope"} {
				for _, unit := range list(scope, key) {
					unit.(*jsjson.Object).Set("allowedPaths", append(list(unit, "allowedPaths"), faq))
				}
			}
		}
		if kind == "change" {
			first := len(list(input, "run", "changes")) == 0
			guide := fileChange("docs/guide.md", "Order lookup guide has a spelling error.\n")
			changes := []any{guide}
			probe, state := &outcome{base: "failed", candidate: "failed"}, "created"
			if !first {
				changes = []any{guide, fileChange(faq, "Order lookup returns only the orders the customer may read.\n")}
				probe, state = &outcome{base: "failed", candidate: "passed"}, "reused"
			}
			candidate.Set("changes", changes)
			if value := assessment(input, candidate, probe); value != nil {
				result.Set("businessAssessment", value)
			}
			result.Set("workspace", jsjson.Obj("state", state))
		}
	}
	// In projects named evidence-* the request has three scenarios. The guide wording's probe fails on the base and
	// passes on the change, so it is executed evidence. The FAQ's probe already passes on the base, so it has no
	// execution evidence. The preserved authorization's probe passes on the base and fails on the change, so that
	// scenario fails every round and the run ends at its round limit with a draft.
	if strings.HasPrefix(name, "evidence-") {
		if kind == "analysis" {
			first := list(scope, "scenarios")[0].(*jsjson.Object)
			scope.Set("scenarios", append(list(scope, "scenarios"),
				spread(first, "id", "lookup-guide-reading", "criterion", "The guide reads as the lookup FAQ does."),
				spread(first, "id", "lookup-authorization-kept", "criterion", "Only authorized users may still read orders.",
					"behavior", "preserved")))
		}
		if kind == "change" {
			value := assessment(input, candidate, &outcome{base: "failed", candidate: "passed"})
			outcomes := map[string][2]string{"lookup-guide-wording": {"failed", "passed"}, "lookup-guide-reading": {"passed", "passed"},
				"lookup-authorization-kept": {"passed", "failed"}}
			for _, receipt := range list(value, "receipts") {
				id := str(receipt, "scenarioId")
				sides, ok := outcomes[id]
				if !ok {
					sides = [2]string{"failed", "passed"}
				}
				receipt.(*jsjson.Object).Set("base", receiptRun(sides[0], id, "base", ""))
				receipt.(*jsjson.Object).Set("candidate", receiptRun(sides[1], id, "change", ""))
			}
			if value != nil {
				result.Set("businessAssessment", value)
			}
		}
	}
	// In projects named phases-* the request also has a tone scenario whose probe passes on the base, so it never
	// has execution evidence. Each plan revision names its own interface and test method. The first revision's
	// evaluation fails the wording on both sides and asks for a re-plan; the second revision's proves the wording
	// and accepts the tone without execution evidence.
	if strings.HasPrefix(name, "phases-") {
		if kind == "analysis" {
			first := list(scope, "scenarios")[0].(*jsjson.Object)
			scope.Set("scenarios", append(list(scope, "scenarios"),
				spread(first, "id", "lookup-guide-tone", "criterion", "The guide reads in a polite tone.")))
		}
		if plan := obj(result, "plan"); phase == "plan" && plan != nil {
			previous, _ := num(input, "plan", "revision")
			revision := fmt.Sprint(previous + 1)
			plan.Set("scenarios", mapped(list(plan, "scenarios"), func(planned any) any {
				id := str(planned, "scenarioId")
				return spread(planned.(*jsjson.Object), "interface", "PHASES-INTERFACE-"+revision+" "+id+": docs/guide.md",
					"testMethod", "PHASES-METHOD-"+revision+" read docs/guide.md for "+id)
			}))
			plan.Set("notes", "PHASES-NOTES-"+revision)
		}
		if phase == "evaluate" && kind == "change" {
			revision, _ := num(input, "plan", "revision")
			outcomes := map[float64]map[string][2]string{
				1: {"lookup-guide-wording": {"failed", "failed"}, "lookup-guide-tone": {"passed", "passed"}},
				2: {"lookup-guide-wording": {"failed", "passed"}, "lookup-guide-tone": {"passed", "passed"}},
			}
			value := assessment(input, candidate, &outcome{base: "failed", candidate: "passed"})
			for _, receipt := range list(value, "receipts") {
				id := str(receipt, "scenarioId")
				sides, ok := outcomes[revision][id]
				if !ok {
					sides = [2]string{"failed", "passed"}
				}
				receipt.(*jsjson.Object).Set("base", receiptRun(sides[0], id, "base", "PHASES-ROUND-OUTPUT "))
				receipt.(*jsjson.Object).Set("candidate", receiptRun(sides[1], id, "change", "PHASES-ROUND-OUTPUT "))
			}
			result.Delete("businessAssessment")
			if value != nil {
				verdict := jsjson.Obj("next", "accept", "feedback", "PHASES-ACCEPT-FEEDBACK the tone cannot be observed offline")
				if revision == 1 {
					verdict = jsjson.Obj("next", "replan", "feedback", "PHASES-REPLAN-FEEDBACK read the guide through its lookup command")
				}
				value.Set("verdict", verdict)
				result.Set("businessAssessment", value)
			}
		}
	}
	// In projects named screens-* the runner captures the declared preview routes of the base and the change: both
	// sides of /, and only the base of /orders, whose change side could not be captured.
	if strings.HasPrefix(name, "screens-") && kind == "change" {
		result.Set("screens", []any{
			jsjson.Obj("route", "/", "side", "base", "status", "captured", "png", screenPNG, "digest", strings.Repeat("a", 64)),
			jsjson.Obj("route", "/", "side", "candidate", "status", "captured", "png", screenPNG, "digest", strings.Repeat("b", 64)),
			jsjson.Obj("route", "/orders", "side", "base", "status", "captured", "png", screenPNG, "digest", strings.Repeat("c", 64)),
			jsjson.Obj("route", "/orders", "side", "candidate", "status", "failed", "reason", "미리보기가 이 경로에 응답하지 않았습니다."),
		})
	}
	// In projects named uitests-* the request also has an order history scenario, and the evaluation returns a UI
	// test report beside its passing assessment (see uiTestReport).
	if strings.HasPrefix(name, "uitests-") {
		if kind == "analysis" {
			first := list(scope, "scenarios")[0].(*jsjson.Object)
			scope.Set("scenarios", append(list(scope, "scenarios"),
				spread(first, "id", uiHistoryScenario, "criterion", "The order history lists the customer's orders.")))
		}
		if kind == "change" && phase == "evaluate" {
			result.Set("uiReport", uiTestReport(input))
		}
	}
	// In projects named reinterpret-* every later model restates the order rule, so a new adoption departs from
	// what earlier requests were analysed and approved under.
	if kind == "ontology" && strings.HasPrefix(name, "reinterpret-") && at(input, "previousOntology") != nil {
		list(candidate, "businessModel", "rules")[0].(*jsjson.Object).Set("meaning", "Any signed-in user may read every order.")
	}
	// In projects named nochecks-* every check of the verified factory definition needs a database server.
	if verification := obj(result, "factoryVerification"); verification != nil && strings.HasPrefix(name, "nochecks-") {
		verification.Set("checks", mapped(list(verification, "checks"), func(check any) any {
			return spread(check.(*jsjson.Object), "status", "excluded", "reason", "network", "exitCode", 1)
		}))
	}
	// Projects named harness-* receive a harness proposal so the console shows reviewed artifact kinds.
	if kind == "baseline" && strings.HasPrefix(name, "harness-") {
		candidate.Set("changes", []any{
			fileChange("AGENTS.md", "Use node --test. Read docs/development.md before changing code.\n"),
			fileChange("docs/development.md", "Run `node --test` before review.\n"),
		})
	}
	if kind == "review" {
		// Request reviews name the same execution cause; a pattern review of two requests proposes the workflow.
		findings := list(candidate, "assessment", "findings")
		for _, finding := range findings {
			finding.(*jsjson.Object).Set("cause", "instruction_ignored")
		}
		finding := findings[0]
		sessions := list(input, "review", "sessions")
		workflow := deep(at(sessions[len(sessions)-1], "profile", "workflow")).(*jsjson.Object)
		for _, step := range list(workflow, "steps") {
			if str(step, "stage") == "change" {
				step.(*jsjson.Object).Set("responsibility", str(step, "responsibility")+" Verify the original scenario before returning.")
				break
			}
		}
		obj(candidate, "assessment", "impacts").Set("workflow", jsjson.Obj("status", "needed", "reason", "원래 시나리오를 다음 작업의 책임에 명시합니다."))
		obj(candidate, "assessment").Set("proposals", []any{jsjson.Obj(
			"id", "review-workflow", "target", "profile", "findingIds", []any{str(finding, "id")},
			"contextIds", deep(at(finding, "contextIds")), "ruleIds", deep(at(finding, "ruleIds")), "adrPaths", []any{},
			"scenarioIds", idsOf(list(input, "review", "scenarios")),
			"before", "시나리오를 명시하지 않은 작업 책임", "after", "같은 시나리오를 확인하고 결과를 반환하는 작업 책임",
			"reason", "원래 검증 기준을 다음 작업에서도 유지합니다.", "workflowJson", string(jsjson.MustStringify(workflow)),
			"registeredCheck", nil,
			"noCheckReason", "작업이 결과를 반환하기 전에 시나리오를 확인했는지는 등록 검사로 관찰할 수 없습니다.",
			"verification", []any{"비교한 사례가 같은 프로브를 계속 통과합니다."})})
	}
	return result
}

// The UI test report fixture's scenarios and the seed account a uitests-* spec declares in its MILO.md. The
// report carries the account's values as a seed that echoed them would: the control service masks them.
const (
	uiWordingScenario = "lookup-guide-wording"
	uiHistoryScenario = "lookup-order-history"
	uiAccountUsername = "member@example.test"
	uiAccountPassword = "local-only-pass"
)

// uiTestReport is the UI test report of a uitests-* evaluation, as the runner returns it after the verdict. The
// wording test signs in as the member account and passes on both sides with a screenshot each; the order history
// test passes on the base and fails its expectation on the candidate, whose page shows markup the console must
// show as text, with the failure's own capture, and skips the step after it. One more test file was refused. The assessment it travels with passes, so the run's pull
// request is an ordinary one whatever the report says.
func uiTestReport(input *jsjson.Object) *jsjson.Object {
	revision := 1.0
	if value, ok := num(input, "plan", "revision"); ok {
		revision = value
	}
	byName := func(name string) *jsjson.Object { return jsjson.Obj("by", "name", "name", name) }
	tests := []any{
		jsjson.Obj("scenarioId", uiWordingScenario, "account", "member", "steps", []any{
			jsjson.Obj("action", "goto", "route", "/orders"),
			jsjson.Obj("action", "fill", "target", byName("Search"),
				"value", jsjson.Obj("from", "account", "account", "member", "field", "username")),
			jsjson.Obj("action", "expect", "assert", jsjson.Obj("kind", "visible",
				"target", jsjson.Obj("by", "role", "role", "heading", "name", "Order lookup guide"))),
			jsjson.Obj("action", "screenshot", "label", "guide"),
		}),
		jsjson.Obj("scenarioId", uiHistoryScenario, "steps", []any{
			jsjson.Obj("action", "goto", "route", "/orders/history"),
			jsjson.Obj("action", "expect", "assert", jsjson.Obj("kind", "text", "text", "Order history")),
			jsjson.Obj("action", "click", "target", jsjson.Obj("by", "role", "role", "link", "name", "Next page")),
		}),
	}
	step := func(phase, status string) *jsjson.Object {
		return jsjson.Obj("phase", phase, "status", status, "durationMs", 12, "failure", nil, "observed", nil, "screen", nil)
	}
	captured := func(digest, path string) *jsjson.Object {
		return jsjson.Obj("status", "captured", "digest", digest, "path", path)
	}
	signedIn := func(shot string) *jsjson.Object {
		steps := []any{}
		for range 5 {
			steps = append(steps, step("login", "passed"))
		}
		steps = append(steps, step("test", "passed"), step("test", "passed"), step("test", "passed"),
			step("test", "passed").Set("screen", captured(shot, "/orders")))
		return jsjson.Obj("status", "passed", "reason", nil, "steps", steps)
	}
	baseShot, candidateShot, failedShot := strings.Repeat("d", 64), strings.Repeat("e", 64), strings.Repeat("f", 64)
	history := jsjson.Obj("status", "passed", "reason", nil, "steps", []any{step("test", "passed"), step("test", "passed"),
		step("test", "passed")})
	failedHistory := jsjson.Obj("status", "failed", "reason", nil, "steps", []any{step("test", "passed"),
		step("test", "failed").Set("failure", "mismatch").Set("observed", "<b>x</b> Orders").
			Set("screen", captured(failedShot, "/orders/history")),
		step("test", "skipped")})
	side := func(log string) *jsjson.Object {
		return jsjson.Obj("ran", true, "reason", nil, "preparation", jsjson.Obj("status", "passed", "durationMs", 3),
			"log", log, "browser", "Chrome/156.0.0.0")
	}
	return jsjson.Obj("planRevision", revision, "status", "ran", "skipReason", nil,
		"sides", jsjson.Obj(
			"base", side("seeded "+uiAccountUsername+" with "+uiAccountPassword+"\n"),
			"candidate", side("seeded "+uiAccountUsername+" with "+uiAccountPassword+"\n")),
		"tests", tests,
		"refused", []any{jsjson.Obj("file", ".milo-evaluation/ui/extra.json", "scenarioId", nil, "reason", "malformed")},
		"results", []any{
			jsjson.Obj("scenarioId", uiWordingScenario, "digest", digest(evidencePayload(tests[0])),
				"base", signedIn(baseShot), "candidate", signedIn(candidateShot)),
			jsjson.Obj("scenarioId", uiHistoryScenario, "digest", digest(evidencePayload(tests[1])),
				"base", history, "candidate", failedHistory),
		},
		"screens", []any{
			jsjson.Obj("digest", baseShot, "png", screenPNG),
			jsjson.Obj("digest", candidateShot, "png", screenPNG),
			jsjson.Obj("digest", failedShot, "png", screenPNG),
		})
}

// Assess answers a controlled review: every perspective low with cited guide evidence, claiming the rubric's
// first fast lane. Projects named defect-* get one defect to fix, preexisting-* one pre-existing defect the base
// holds and weaken-* a weakened test; the review of
// #106 always fails.
func (r *runner) Assess(ctx context.Context, input *jsjson.Object, lifecycle *runtimeplatform.Lifecycle) (*rt.RuntimeReviewResult, error) {
	checked := deep(input).(*jsjson.Object)
	checked.Delete("scope")
	checked = spread(jsjson.Obj("kind", "assess"), flatten(checked)...)
	checked.Set("remainingMs", allowance(numberOr(input, "remainingMs")))
	if err := contractual(checked, lifecycle); err != nil {
		return nil, err
	}
	r.guarded(ctx, lifecycle)
	if str(input, "pull", "remoteId") == "106" {
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	if _, err := r.started(lifecycle, ctx); err != nil {
		return nil, err
	}
	files := list(input, "snapshot", "files")
	var file any
	for _, entry := range files {
		if str(entry, "path") == "docs/guide.md" {
			file = entry
			break
		}
	}
	if file == nil && len(files) > 0 {
		file = files[0]
	}
	quote := strings.Split(jsjson.Trim(str(file, "content")), "\n")[0]
	evidence := []any{jsjson.Obj("path", str(file, "path"), "digest", str(file, "digest"), "quote", quote)}
	var lane any
	if lanes := list(input, "rubric", "fastLanes"); len(lanes) > 0 {
		lane = jsjson.Obj("name", str(lanes[0], "name"), "purposeMatches", true, "changeTypeMatches", true, "reason", "Fixture lane.")
	}
	review := jsjson.Obj(
		"perspectives", mapped([]any{"business", "complexity", "novelty", "verification"}, func(perspective any) any {
			return jsjson.Obj("perspective", perspective, "tier", "low", "reasons", []any{"Controlled fixture review."}, "evidence", deep(evidence))
		}),
		"similar", []any{}, "fixedCategories", []any{}, "newStructure", false, "newIntegration", false, "newDependency", false,
		"weakening", jsjson.Obj("weakens", false, "reasons", []any{"Controlled fixture review found no weakening."}, "evidence", deep(evidence)),
		"defects", []any{}, "importance", "low", "importanceEvidence", deep(evidence), "effects", []any{"documentation"},
		"fastLane", lane, "uncertainties", []any{})
	name := ""
	if raw, err := r.store.Get(ctx, "projects", str(input, "scope", "projectId")); err == nil && raw != nil {
		name = str(object(raw), "name")
	}
	if strings.HasPrefix(name, "defect-") {
		review.Set("defects", []any{jsjson.Obj("summary", "안내서가 조회 결과에 더 이상 없는 주문 필드를 설명합니다.",
			"path", "docs/guide.md", "evidence", []any{}, "title", "없는 주문 필드 설명", "preExisting", false)})
	}
	if strings.HasPrefix(name, "preexisting-") {
		// DESIGN.md is as the base holds it, so the control service confirms the claim.
		for _, entry := range files {
			if str(entry, "path") == "DESIGN.md" {
				review.Set("defects", []any{jsjson.Obj("summary", "주문 조회 화면의 검색 입력에 이름표가 없습니다.",
					"path", "DESIGN.md", "evidence", []any{jsjson.Obj("path", "DESIGN.md", "digest", str(entry, "digest"),
						"quote", "labelled keyboard controls")}, "title", "검색 입력의 이름표 누락", "preExisting", true)})
			}
		}
	}
	if strings.HasPrefix(name, "weaken-") {
		review.Set("weakening", jsjson.Obj("weakens", true, "reasons", []any{"주문 합계 테스트의 단언을 지웠습니다."}, "evidence", []any{}))
	}
	var typed rt.RuntimeReviewResult
	encoded := jsjson.MustStringify(jsjson.Obj("review", review, "model", "fixture-only", "toolVersion", "fixture",
		"usage", jsjson.Obj("inputTokens", 1, "outputTokens", 1)))
	if err := json.Unmarshal(encoded, &typed); err != nil {
		return nil, err
	}
	return &typed, nil
}

// flatten is an object's keys and values as pairs, in its order.
func flatten(object *jsjson.Object) []any {
	var pairs []any
	for _, key := range object.Keys() {
		value, _ := object.Get(key)
		pairs = append(pairs, key, value)
	}
	return pairs
}

// Check answers every registered check as passed.
func (r *runner) Check(ctx context.Context, input *jsjson.Object, lifecycle *runtimeplatform.Lifecycle) (*rt.RuntimeCheckResult, error) {
	checked := deep(input).(*jsjson.Object)
	checked.Delete("scope")
	checked = spread(jsjson.Obj("kind", "check"), flatten(checked)...)
	checked.Set("remainingMs", allowance(numberOr(input, "remainingMs")))
	if err := contractual(checked, lifecycle); err != nil {
		return nil, err
	}
	r.guarded(ctx, lifecycle)
	results := mapped(list(input, "checks"), func(check any) any {
		return spread(check.(*jsjson.Object), "status", "passed", "exitCode", 0, "durationMs", 1, "summary", "Passed controlled fixture.")
	})
	var typed rt.RuntimeCheckResult
	if err := json.Unmarshal(jsjson.MustStringify(jsjson.Obj("checks", results)), &typed); err != nil {
		return nil, err
	}
	return &typed, nil
}
