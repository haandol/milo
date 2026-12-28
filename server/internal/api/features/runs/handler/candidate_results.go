package runshandler

import (
	"context"
	"encoding/json"
	"math"
	"slices"

	runsdomain "github.com/haandol/milo/server/internal/api/features/runs/domain"
	"github.com/haandol/milo/server/internal/api/platform"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/budget"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// The texts the candidate results record on a run.
const (
	workflowIncompleteReason = "필수 입력·결과·인계의 실행 근거를 확인해야 합니다."
	partialResultReason      = "부분 결과를 보존했습니다."
)

// CandidateResults accepts the candidates and evidence workers return for a run. Each kind of result is
// accepted inside one canonical transaction that also records the run's accounting: its model, tool version,
// usage, rate-limit windows and workflow observations.
//
// The candidate and the work result are JSON objects as the caller parsed them: what a record keeps of them it
// keeps in their key order, as the TypeScript server keeps the values it parsed.
type CandidateResults struct {
	ctx          *platform.Context
	approvals    DecisionApprovals
	acceptReview ReviewAcceptance
}

// DecisionApprovals are the approval rules an analysis and a decision result are checked against: the projects
// feature's approvals (projectshandler.Approvals). Requests and decisions come with their records as stored.
type DecisionApprovals interface {
	// RequestDecisionsReady reports whether the request's decisions are approved for its current analysis.
	RequestDecisionsReady(ctx context.Context, request *cstore.WorkRequest, record *jsjson.Object) (bool, error)
	// AssertAcyclicDecision fails when giving the decision these prerequisites would make it its own.
	AssertAcyclicDecision(ctx context.Context, projectID, id string, prerequisites []string) error
	// InvalidateDependents fences the work of a changed decision, inside the caller's transaction.
	InvalidateDependents(ctx context.Context, projectID, id, producingRunID string) error
}

// ReviewAcceptance records a review run's assessment inside the caller's transaction and answers the review's
// id: the review feature's rule (reviewhandler.AcceptReview). run is the run's record as stored.
type ReviewAcceptance func(ctx context.Context, c *platform.Context, run, assessment *jsjson.Object, partial bool) (string, error)

// NewCandidateResults is the candidate results of the context, with the approval rules the analysis and
// decision results check decisions against and the review feature's acceptance of a review's assessment.
func NewCandidateResults(c *platform.Context, approvals DecisionApprovals, acceptReview ReviewAcceptance) *CandidateResults {
	return &CandidateResults{ctx: c, approvals: approvals, acceptReview: acceptReview}
}

// entry is a record as read: its contract value, which the rules read, and its JSON object in the stored key
// order, which a write starts from, so a record keeps the key order the TypeScript server gives it (an
// existing key keeps its place, a new one is appended).
type entry[T any] struct {
	value  *T
	object *jsjson.Object
}

func parseEntry[T any](kind store.Kind, raw json.RawMessage) (*entry[T], error) {
	value, err := decode[T](kind, raw)
	if err != nil {
		return nil, err
	}
	object, err := record(raw)
	if err != nil {
		return nil, err
	}
	return &entry[T]{value: value, object: object}, nil
}

func requireEntry[T any](ctx context.Context, c *platform.Context, kind store.Kind, id string) (*entry[T], error) {
	raw, err := c.Store.Require(ctx, kind, id)
	if err != nil {
		return nil, err
	}
	return parseEntry[T](kind, raw)
}

// getEntry is the record of kind with the id, nil when there is none.
func getEntry[T any](ctx context.Context, c *platform.Context, kind store.Kind, id string) (*entry[T], error) {
	raw, err := c.Store.Get(ctx, kind, id)
	if err != nil || raw == nil {
		return nil, err
	}
	return parseEntry[T](kind, raw)
}

// putEntry writes the record at the expected revision and answers it as stored.
func putEntry[T any](ctx context.Context, c *platform.Context, kind store.Kind, object *jsjson.Object, expected float64) (*entry[T], error) {
	raw, err := c.Store.Put(ctx, kind, jsjson.MustStringify(object), int64(expected))
	if err != nil {
		return nil, err
	}
	return parseEntry[T](kind, raw)
}

func fail(code domain.Code) error { return domain.NewError(code) }

// check fails with the category unless the condition holds, as core's invariant does.
func check(condition bool, code domain.Code) error {
	if condition {
		return nil
	}
	return fail(code)
}

// field is the member at the path of a JSON value, jsjson.Undefined when there is none.
func field(value any, path ...string) any {
	for _, key := range path {
		object, ok := value.(*jsjson.Object)
		if !ok || object == nil {
			return jsjson.Undefined{}
		}
		value = member(object, key)
	}
	return value
}

// nullish reports whether a JSON value is null or absent.
func nullish(value any) bool {
	switch value.(type) {
	case nil, jsjson.Undefined:
		return true
	}
	return false
}

// orNull is a value with absence as null.
func orNull(value any) any {
	if nullish(value) {
		return nil
	}
	return value
}

// items is a JSON array's elements; none for any other value.
func items(value any) []any {
	list, _ := value.([]any)
	return list
}

// textOf is a JSON string's text; empty for any other value.
func textOf(value any) string {
	s, _ := value.(string)
	return s
}

// stringList is a list of texts as a JSON array.
func stringList(values []string) []any {
	list := make([]any, len(values))
	for i, value := range values {
		list[i] = value
	}
	return list
}

// jsonValue is a Go value as a JSON value, its keys in the Go type's field order.
func jsonValue(value any) any {
	raw, err := json.Marshal(value)
	if err != nil {
		return nil
	}
	parsed, err := jsjson.ParseBytes(raw)
	if err != nil {
		return nil
	}
	return parsed
}

// typed reads a JSON value as a Go value; false when it does not decode.
func typed[T any](value any) (T, bool) {
	var out T
	if nullish(value) {
		return out, false
	}
	raw, err := jsjson.Stringify(value)
	if err != nil || json.Unmarshal(raw, &out) != nil {
		return out, false
	}
	return out, true
}

// number is a JSON number, nil for any other value.
func number(value any) *float64 {
	if n, ok := value.(float64); ok {
		return &n
	}
	return nil
}

// usage is what the runs sharing the run's allowance used of it by now: active time, live time included, and
// rounds (see budget.Usage).
func (r *CandidateResults) usage(ctx context.Context, run *cstore.RunsClass) (activeMS, rounds float64, err error) {
	runs, err := list[cstore.RunsClass](ctx, r.ctx, "runs", &run.ProjectID)
	if err != nil {
		return 0, 0, err
	}
	return budget.Usage(runs, run, float64(r.ctx.Now()))
}

// reportedUsage reads a work result's reported usage: its numbers, each nil unless it is a number; nil
// without input and output token counts.
func reportedUsage(value any) *cstore.Usage {
	input, output := number(field(value, "inputTokens")), number(field(value, "outputTokens"))
	if input == nil || output == nil {
		return nil
	}
	return &cstore.Usage{InputTokens: *input, OutputTokens: *output, TotalTokens: number(field(value, "totalTokens")),
		Turns: number(field(value, "turns")), CachedInputTokens: number(field(value, "cachedInputTokens"))}
}

// usageRecord is a usage as a run keeps it: inputTokens, outputTokens, then totalTokens, turns and
// cachedInputTokens when known; null for none.
func usageRecord(usage *cstore.Usage) any {
	if usage == nil {
		return nil
	}
	object := jsjson.Obj("inputTokens", usage.InputTokens, "outputTokens", usage.OutputTokens)
	if usage.TotalTokens != nil {
		object.Set("totalTokens", *usage.TotalTokens)
	}
	if usage.Turns != nil {
		object.Set("turns", *usage.Turns)
	}
	if usage.CachedInputTokens != nil {
		object.Set("cachedInputTokens", *usage.CachedInputTokens)
	}
	return object
}

// addedUsage is the run's usage record after a round that reported value (see runsdomain.AddedUsage).
func addedUsage(run *cstore.RunsClass, value any) any {
	return usageRecord(runsdomain.AddedUsage(run, reportedUsage(value)))
}

// roundUsage is the run's usage record after a change round whose result is result. A round that stalled or was
// interrupted before it reported any usage ended without a model result, which no token limit can count: the run
// keeps the usage it recorded, rather than losing every earlier round's tokens and leaving the request's usage
// unknown, which would let it start no more model work. Every other round adds what it reported (see
// addedUsage).
func roundUsage(run *runRecord, result *jsjson.Object) any {
	usage := member(result, "usage")
	ended := jsjson.Truthy(member(result, "stalled")) || jsjson.Truthy(member(result, "interrupted"))
	if ended && reportedUsage(usage) == nil {
		return orNull(member(run.object, "usage"))
	}
	return addedUsage(run.value, usage)
}

// latestRateLimits is the newer of the run's recorded rate-limit windows and the round's (see
// runsdomain.LatestRateLimits), as the run keeps them: the run's own record when it keeps its own, otherwise the
// round's observedAt and windows with each window's name, usedPercent, windowMinutes and resetsAt. A round's
// windows count only when their members are of the types the runner reports; null for none.
func latestRateLimits(run *entry[cstore.RunsClass], value any) any {
	current := orNull(member(run.object, "rateLimits"))
	snapshot, ok := rateLimitsOf(value)
	if !ok {
		return current
	}
	latest := runsdomain.LatestRateLimits(&cstore.RunsClass{}, snapshot)
	if latest == nil {
		return current
	}
	if stored, ok := run.value.RateLimits.Get(); ok && stored.ObservedAt > latest.ObservedAt {
		return current
	}
	windows := make([]any, len(latest.Windows))
	for i, window := range latest.Windows {
		windows[i] = jsjson.Obj("name", window.Name, "usedPercent", orNumber(window.UsedPercent),
			"windowMinutes", orNumber(window.WindowMinutes), "resetsAt", orNumber(window.ResetsAt))
	}
	return jsjson.Obj("observedAt", latest.ObservedAt, "windows", windows)
}

func orNumber(value *float64) any {
	if value == nil {
		return nil
	}
	return *value
}

// rateLimitsOf reads a round's rate-limit windows when their members have the reported types: a number
// observedAt, a list of windows, each with a string name and usedPercent, windowMinutes and resetsAt that are
// numbers or null.
func rateLimitsOf(value any) (*cstore.RateLimitSnapshot, bool) {
	observedAt := number(field(value, "observedAt"))
	windows, ok := field(value, "windows").([]any)
	if observedAt == nil || !ok {
		return nil, false
	}
	snapshot := &cstore.RateLimitSnapshot{ObservedAt: *observedAt, Windows: []cstore.RateLimitSnapshotWindow{}}
	for _, window := range windows {
		name, ok := field(window, "name").(string)
		if !ok {
			return nil, false
		}
		numbers := make([]*float64, 3)
		for i, key := range []string{"usedPercent", "windowMinutes", "resetsAt"} {
			member := field(window, key)
			if member != nil && number(member) == nil {
				return nil, false
			}
			numbers[i] = number(member)
		}
		snapshot.Windows = append(snapshot.Windows, cstore.RateLimitSnapshotWindow{Name: name, UsedPercent: numbers[0],
			WindowMinutes: numbers[1], ResetsAt: numbers[2]})
	}
	return snapshot, true
}

// workflowCompleted reports whether the observations complete the profile's workflow for the stage (see
// domain.ValidateWorkflowExecution); observations or a profile that do not read as the contract's do not.
func workflowCompleted(profile any, stage string, observations any) bool {
	workflow, ok := typed[struct {
		Stages []domain.Stage            `json:"stages"`
		Checks []domain.DevelopmentCheck `json:"checks"`
		Limits rt.Limits                 `json:"limits"`
	}](profile)
	if !ok {
		return false
	}
	var observed []domain.WorkflowObservation
	if !nullish(observations) {
		if observed, ok = typed[[]domain.WorkflowObservation](observations); !ok {
			return false
		}
	}
	return domain.ValidateWorkflowExecution(domain.WorkflowProfile{Stages: workflow.Stages, Checks: workflow.Checks,
		Limits: workflow.Limits, Workflow: jsjson.MustStringify(field(profile, "workflow"))}, domain.Stage(stage), observed) == nil
}

// roundHooks are the workspace hooks a round reported, as its attempt keeps them (see RoundHooks): at most
// twice as many as there are hooks are read, and a hook whose members are not of the reported types — a
// string hook, status and output and a finite duration, rounded to whole milliseconds — is not kept. Nil when
// none is kept.
func roundHooks(ctx context.Context, c *platform.Context, projectID string, reported any) ([]cstore.HookResult, error) {
	list := items(reported)
	if len(list) > len(hooks)*2 {
		list = list[:len(hooks)*2]
	}
	var kept []cstore.HookResult
	for _, item := range list {
		hook, ok := reportedHookOf(item)
		if !ok {
			continue
		}
		stored, err := StoredHook(ctx, c.Store, projectID, &hook)
		if err != nil {
			return nil, err
		}
		if stored != nil {
			kept = append(kept, *stored)
		}
	}
	return kept, nil
}

func reportedHookOf(value any) (rt.HookResult, bool) {
	name, okHook := field(value, "hook").(string)
	status, okStatus := field(value, "status").(string)
	output, okOutput := field(value, "output").(string)
	duration := number(field(value, "durationMs"))
	if !okHook || !okStatus || !okOutput || duration == nil || math.IsNaN(*duration) || math.IsInf(*duration, 0) || *duration < 0 {
		return rt.HookResult{}, false
	}
	hook := rt.HookResult{Hook: rt.HookResultHook(name), Status: rt.HookResultStatus(status),
		DurationMS: int64(math.Floor(*duration + 0.5)), Output: output}
	if notRun, ok := field(value, "notRun").(bool); ok {
		hook.NotRun = &notRun
	}
	return hook, true
}

// Accept records a run's candidate and result, inside one transaction, as the module of its kind accepts it:
// a baseline, an ontology, an analysis, a decision, a review or a change round (see the accept methods). The
// candidate must be of the run's kind (invalacceptedinput), its actor must still read the project, and no
// generation result, not even a partial one, is stored once the project's ontology is off (not_ready).
//
// A result whose workflow did not complete, other than a change round's and a partial one, fails the run
// with workflow_incomplete, still recording a baseline or ontology candidate as incomplete. A partial result
// keeps the run's status in partial_result with its active time running; a complete one completes it in
// candidate_ready with the result's id and revision, ends its active time and audits run.result_recorded. A
// change round is recorded by acceptChange instead.
func (r *CandidateResults) Accept(ctx context.Context, id string, candidate, result *jsjson.Object, snapshot rt.RuntimeSnapshot, partial bool) error {
	c := r.ctx
	return c.Store.Atomic(ctx, func(ctx context.Context) error {
		run, err := requireEntry[cstore.RunsClass](ctx, c, "runs", id)
		if err != nil {
			return err
		}
		kind := textOf(member(candidate, "kind"))
		if err := check(kind == string(run.value.Kind), domain.InvalidInput); err != nil {
			return err
		}
		actor, err := c.User(ctx, run.value.ActorID)
		if err != nil {
			return err
		}
		project, err := c.Project(ctx, actor.ID, run.value.ProjectID, cstore.Viewer)
		if err != nil {
			return err
		}
		if run.value.Kind == cstore.RunKindOntology {
			if err := check(project.OntologyEnabled, domain.NotReady); err != nil {
				return err
			}
		}
		now := float64(c.Now())
		observations := member(result, "workflowObservations")
		if nullish(observations) {
			observations = []any{}
		}
		common := run.object.Clone().Set("model", member(result, "model")).Set("toolVersion", member(result, "toolVersion")).
			Set("usage", addedUsage(run.value, member(result, "usage"))).Set("rateLimits", latestRateLimits(run, member(result, "rateLimits"))).
			Set("workflowObservations", observations).Set("updatedAt", now)
		profile := member(run.object, "profile")
		workflowComplete := run.value.Kind == cstore.RunKindReview || !jsjson.Truthy(field(profile, "workflow"))
		if !workflowComplete {
			workflowComplete = workflowCompleted(profile, string(run.value.Kind), member(result, "workflowObservations"))
		}
		var resultID any
		if !partial && kind != string(cstore.RunKindChange) && !workflowComplete {
			var incomplete string
			switch kind {
			case string(cstore.RunKindBaseline):
				incomplete, err = r.acceptBaseline(ctx, id, run, candidate, result, snapshot, true)
			case string(cstore.RunKindOntology):
				incomplete, err = r.acceptOntology(ctx, run, candidate, snapshot, true)
			}
			if err != nil {
				return err
			}
			if kind == string(cstore.RunKindBaseline) || kind == string(cstore.RunKindOntology) {
				resultID = incomplete
			}
			failed := budget.EndedActiveTime(common.Clone(), run.value, now).Set("resultId", resultID).Set("status", string(cstore.RunStatusFailed)).
				Set("stage", "workflow_incomplete").Set("reason", workflowIncompleteReason)
			_, err := c.Store.Put(ctx, "runs", jsjson.MustStringify(failed), int64(run.value.Revision))
			return err
		}
		var accepted string
		switch kind {
		case string(cstore.RunKindBaseline):
			accepted, err = r.acceptBaseline(ctx, id, run, candidate, result, snapshot, partial)
		case string(cstore.RunKindOntology):
			accepted, err = r.acceptOntology(ctx, run, candidate, snapshot, partial)
		case string(cstore.RunKindAnalysis):
			accepted, err = r.acceptAnalysis(ctx, run, candidate, snapshot)
		case string(cstore.RunKindDecision):
			accepted, err = r.acceptDecision(ctx, run, candidate, project)
		case string(cstore.RunKindReview):
			assessment, _ := member(candidate, "assessment").(*jsjson.Object)
			accepted, err = r.acceptReview(ctx, c, run.object, assessment, partial)
		default:
			stalled := ""
			if member(result, "stalled") == true {
				if stalled = textOf(member(result, "stalledProcess")); nullish(member(result, "stalledProcess")) {
					stalled = "modifying"
				}
			}
			reported, err := roundHooks(ctx, c, run.value.ProjectID, member(result, "hooks"))
			if err != nil {
				return err
			}
			return r.acceptChange(ctx, id, run, common, candidate, actor, workflowComplete, snapshot, stalled,
				items(member(result, "screens")), reported, member(result, "workspace"), textOf(member(result, "workId")))
		}
		if err != nil {
			return err
		}
		resultID = accepted
		if kind == string(cstore.RunKindAnalysis) {
			request, err := requireEntry[cstore.WorkRequest](ctx, c, "requests", *run.value.RequestID)
			if err != nil {
				return err
			}
			analysis := member(request.object, "analysis")
			if analysis == nil {
				analysis = jsjson.Undefined{}
			}
			common.Set("analysisResult", analysis)
		}
		if resultKind, ok := resultKinds[kind]; ok && accepted != "" {
			stored, err := c.Store.Require(ctx, resultKind, accepted)
			if err != nil {
				return err
			}
			object, err := record(stored)
			if err != nil {
				return err
			}
			common.Set("resultRevision", member(object, "revision"))
		}
		if !partial {
			budget.EndedActiveTime(common, run.value, now)
		}
		status, stage, reason := any(string(cstore.RunStatusCompleted)), "candidate_ready", any(nil)
		if partial {
			status, stage, reason = member(run.object, "status"), "partial_result", partialResultReason
		}
		common.Set("resultId", resultID).Set("status", status).Set("stage", stage).Set("reason", reason)
		if _, err := c.Store.Put(ctx, "runs", jsjson.MustStringify(common), int64(run.value.Revision)); err != nil {
			return err
		}
		return c.Store.Audit(ctx, run.value.ProjectID, actor.ID, "run.result_recorded", id, c.Now())
	})
}

// resultKinds are the records whose revision a completed result's run records, by the run's kind.
var resultKinds = map[string]store.Kind{"baseline": "baselines", "ontology": "ontologies", "decision": "decisions"}

// unique are the distinct values in first order.
func unique(values []string) []string {
	var out []string
	for _, value := range values {
		if !slices.Contains(out, value) {
			out = append(out, value)
		}
	}
	return out
}
