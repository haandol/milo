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

// runner is a controlled Code Runtime substitute: it answers every kind of work with the fixture's candidates and
// never runs a model or a check. Every input is first checked against the runtime contract, as the AgentCore runner's input is.
type runner struct {
	store      platform.StateStore
	candidates *candidates
	mu         sync.Mutex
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
		fmt.Fprintln(os.Stderr, "fixture: a runner input outside the runtime contract:", err)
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
	id, err := r.started(lifecycle, ctx)
	if err != nil {
		return nil, err
	}
	result := r.work(work)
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

// Assess answers a controlled review: every perspective low with cited guide evidence, claiming the rubric's
// first fast lane.
func (r *runner) Assess(ctx context.Context, input *jsjson.Object, lifecycle *runtimeplatform.Lifecycle) (*rt.RuntimeReviewResult, error) {
	checked := deep(input).(*jsjson.Object)
	checked.Delete("scope")
	checked = spread(jsjson.Obj("kind", "assess"), flatten(checked)...)
	checked.Set("remainingMs", allowance(numberOr(input, "remainingMs")))
	if err := contractual(checked, lifecycle); err != nil {
		return nil, err
	}
	r.guarded(ctx, lifecycle)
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
