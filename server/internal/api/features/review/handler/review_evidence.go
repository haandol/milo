package reviewhandler

import (
	"context"
	"encoding/json"
	"math"
	"slices"
	"strings"

	deliveryhandler "github.com/haandol/milo/server/internal/api/features/delivery/handler"
	reviewdomain "github.com/haandol/milo/server/internal/api/features/review/domain"
	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/budget"
	"github.com/haandol/milo/server/internal/domain/improvement"
	"github.com/haandol/milo/server/internal/domain/reviewtier"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// What a review's record and evidence say a person still has to establish.
const (
	// reviewIncomplete is why a queued review ended when its run ended without saying why.
	reviewIncomplete = "리뷰 도구 또는 근거를 확인해야 합니다."
	ontologyOff      = "온톨로지 꺼짐: 온톨로지에 의존하는 판단은 미확인입니다."
)

// The reasons a reflection gives for its verdict.
const (
	reflectionUnpreserved = "원래 시나리오와 같은 기준의 비교가 필요합니다."
	reflectionInexact     = "채택한 조합과 고정 입력이 다릅니다."
	reflectionConfirmed   = "채택 개정을 사용한 실제 변경과 필수 시나리오를 확인했습니다."
	reflectionUnconfirmed = "실제 변경·필수 검사 또는 완료 근거가 미확인입니다."
)

// ReviewEvidenceDigest is the digest of review evidence (as its record keeps it) without each session's run
// revision: a repeated receipt may advance storage metadata without creating new review evidence.
func ReviewEvidenceDigest(evidence *jsjson.Object) string {
	digested := evidence.Clone()
	sessions := items(member(evidence, "sessions"))
	without := make([]any, len(sessions))
	for i, session := range sessions {
		if object, ok := session.(*jsjson.Object); ok {
			copied := object.Clone()
			copied.Delete("revision")
			without[i] = copied
		} else {
			without[i] = session
		}
	}
	digested.Set("sessions", without)
	return platform.Hash(digested)
}

// reviewTerminal are the run statuses after which a run's work is reviewed.
var reviewTerminal = []cstore.RunStatus{cstore.RunStatusCompleted, cstore.RunStatusFailed, cstore.RunStatusCancelled,
	cstore.RunStatusUnknown, cstore.AwaitingUser, cstore.AwaitingExternal}

// TerminalForReview reports whether a run with the status is done enough to review: ended, of an unconfirmed
// end, or waiting for a person or an external result.
func TerminalForReview(status cstore.RunStatus) bool { return slices.Contains(reviewTerminal, status) }

// IterationID is the processing iteration of a run (as stored): the request revision and the selected
// business and workflow combination its phases share — logical request, request source revision, source
// version, baseline, ontology, profile and revision, evolution, review and its generation.
func IterationID(run *jsjson.Object) string {
	return platform.Hash(jsjson.Obj(
		"request", member(run, "logicalKey"),
		"revision", member(run, "requestSnapshot", "source", "revision"),
		"source", member(run, "sourceSha"),
		"baseline", member(run, "baselineId"),
		"ontology", member(run, "ontologyId"),
		"profile", []any{member(run, "profile", "id"), member(run, "profile", "revision")},
		"evolution", member(run, "evolutionId"),
		"review", member(run, "reviewId"),
		"generation", member(run, "reviewGeneration"),
	))
}

// iteration is the run's recorded iteration, or its IterationID when it records none.
func iteration(run *run) any {
	return coalesce(member(run.object, "iterationId"), IterationID(run.object))
}

// TargetKinds are the record kinds a proposal target of each kind is.
var TargetKinds = map[cstore.EvolutionTargetKind]store.Kind{
	cstore.EvolutionTargetKindBaseline: "baselines",
	cstore.EvolutionTargetKindOntology: "ontologies",
	cstore.EvolutionTargetKindProfile:  "profiles",
	cstore.EvolutionTargetKindDecision: "decisions",
}

// ExactTarget is the record a proposal target names, as stored: one of the project (not_found otherwise) at
// exactly the target's revision whose digest, lifecycle metadata included, is the target's (conflict
// otherwise). Proposal references bind content as well as revision until activation.
func ExactTarget(ctx context.Context, c *platform.Context, projectID string, ref cstore.EvolutionTarget) (*jsjson.Object, error) {
	kind, ok := TargetKinds[ref.Kind]
	if !ok {
		return nil, fail(domain.InvalidInput)
	}
	raw, err := c.Store.Require(ctx, kind, ref.ID)
	if err != nil {
		return nil, err
	}
	object, err := record(raw)
	if err != nil {
		return nil, err
	}
	if err := check(member(object, "projectId") == projectID, domain.NotFound); err != nil {
		return nil, err
	}
	if err := check(member(object, "revision") == ref.Revision && platform.Hash(object) == ref.Digest, domain.Conflict); err != nil {
		return nil, err
	}
	return object, nil
}

// AssertIndependentAdoption refuses (not_ready) a separate adoption of a record that is a target of a pending
// coordinated change: separate adoption entry points cannot activate one member of it.
func AssertIndependentAdoption(ctx context.Context, c *platform.Context, projectID, id string) error {
	evolutions, err := listObjects(ctx, c.Store, "evolutions", &projectID)
	if err != nil {
		return err
	}
	for _, bundle := range evolutions {
		if member(bundle, "status") != string(cstore.EvolutionStatusProposed) {
			continue
		}
		for _, target := range items(member(bundle, "targets")) {
			if member(target, "id") == id {
				return fail(domain.NotReady)
			}
		}
	}
	return nil
}

// ReviewOwner is the project of a review whose work the actor has authority over: a request's review belongs to
// whoever owns the request's work (see platform.Context.OwnRequest), a project's to its administrators.
func ReviewOwner(ctx context.Context, c *platform.Context, actorID string, review *cstore.Review) (*cstore.Project, error) {
	if review.RequestID != nil && *review.RequestID != "" {
		request, err := decodeRecord[cstore.WorkRequest](ctx, c.Store, "requests", *review.RequestID)
		if err != nil {
			return nil, err
		}
		return c.OwnRequest(ctx, actorID, request)
	}
	return c.Project(ctx, actorID, review.ProjectID, cstore.Admin)
}

// AssertReviewAdmission refuses a review before any source read or model dispatch, historical reviews
// included: the actor must own the review's work (see ReviewOwner) on an active project; a request's review
// stops once the request is cancelled; every session must be a workflow run of the project (not_found) that
// was neither stopped nor left without a confirmed end (cancelled). A pattern review uses only the finite
// allowance an administrator gave it (invalid_input without one); any other review uses the allowance its last
// session shares, which must have active time, rounds and tokens left (budget_exhausted).
func AssertReviewAdmission(ctx context.Context, c *platform.Context, actorID string, review *cstore.Review) error {
	project, err := ReviewOwner(ctx, c, actorID, review)
	if err != nil {
		return err
	}
	if err := c.Active(project); err != nil {
		return err
	}
	if review.RequestID != nil && *review.RequestID != "" {
		request, err := decodeRecord[cstore.WorkRequest](ctx, c.Store, "requests", *review.RequestID)
		if err != nil {
			return err
		}
		if err := check(request.State != cstore.WorkRequestStateCancelled, domain.Cancelled); err != nil {
			return err
		}
	}
	for _, session := range review.Evidence.Sessions {
		run, err := decodeRecord[cstore.RunsClass](ctx, c.Store, "runs", session.RunID)
		if err != nil {
			return err
		}
		if err := check(run.ProjectID == review.ProjectID && run.Kind != cstore.RunKindReview && !reviewtier.IsPullTask(run.Kind), domain.NotFound); err != nil {
			return err
		}
		if err := check(!deliveryhandler.StoppedOrUnconfirmed(run), domain.Cancelled); err != nil {
			return err
		}
	}
	if review.Kind == cstore.Pattern {
		if review.Budget == nil {
			return fail(domain.InvalidInput)
		}
		runs, err := listRuns(ctx, c.Store, &project.ID)
		if err != nil {
			return err
		}
		spent := 0.0
		for _, run := range runs {
			if run.value.Budget != nil && run.value.Budget.ID == review.Budget.ID {
				spent += run.value.ActiveMS
			}
		}
		return check(spent < review.Budget.Limits.ActiveMS, domain.BudgetExhausted)
	}
	sessions := review.Evidence.Sessions
	if len(sessions) == 0 {
		return fail(domain.InternalError)
	}
	origin, err := decodeRecord[cstore.RunsClass](ctx, c.Store, "runs", sessions[len(sessions)-1].RunID)
	if err != nil {
		return err
	}
	runs, err := listRuns(ctx, c.Store, &project.ID)
	if err != nil {
		return err
	}
	values := make([]*cstore.RunsClass, len(runs))
	for i, run := range runs {
		values[i] = run.value
	}
	activeMS, rounds, err := budget.Usage(values, origin, float64(c.Now()))
	if err != nil {
		return err
	}
	limits := budget.RunBudget(origin).Limits
	return check(activeMS < limits.ActiveMS && rounds < limits.Rounds && budget.TokensLeft(values, origin), domain.BudgetExhausted)
}

// ReviewSignals are the observations about runs a review reads besides the runs themselves: direct feedback
// and pull requests, whose ended outcomes and human comments are indirect feedback. Open pull request
// refreshes are not observations.
type ReviewSignals struct {
	Feedback []*jsjson.Object
	Pulls    []*jsjson.Object
}

// signals are what ReviewSignals contribute to one review target.
type signals struct {
	feedback []*jsjson.Object
	outcomes []*jsjson.Object
	comments []*jsjson.Object
	digest   string
	pulls    []*jsjson.Object
}

func signalsFor(kind cstore.ReviewKind, runs []*run, all ReviewSignals) signals {
	runIDs, requestIDs := map[string]bool{}, map[string]bool{}
	for _, run := range runs {
		runIDs[key(member(run.object, "id"))] = true
		if requestID := member(run.object, "requestId"); jsjson.Truthy(requestID) {
			requestIDs[key(requestID)] = true
		}
	}
	var result signals
	for _, pull := range all.Pulls {
		if runIDs[key(member(pull, "runId"))] {
			result.pulls = append(result.pulls, pull)
		}
	}
	slices.SortStableFunc(result.pulls, byCreation)
	pullIDs := map[string]bool{}
	for _, pull := range result.pulls {
		pullIDs[key(member(pull, "id"))] = true
	}
	for _, item := range all.Feedback {
		target := key(member(item, "targetId"))
		switch member(item, "targetType") {
		case "run":
			if !runIDs[target] {
				continue
			}
		case "pull":
			if !pullIDs[target] {
				continue
			}
		case "request":
			if kind != cstore.ReviewKindWorkflow || !requestIDs[target] {
				continue
			}
		default:
			continue
		}
		result.feedback = append(result.feedback, item)
	}
	slices.SortStableFunc(result.feedback, byCreation)
	for _, pull := range result.pulls {
		if member(pull, "remote", "state") != "open" {
			result.outcomes = append(result.outcomes, jsjson.Obj(
				"pullId", member(pull, "id"),
				"runId", member(pull, "runId"),
				"state", member(pull, "remote", "state"),
				"mergeState", member(pull, "mergeState"),
				"headSha", member(pull, "remote", "headSha"),
				"url", member(pull, "remote", "url"),
			))
		}
	}
	for _, pull := range result.pulls {
		for _, comment := range items(member(pull, "remote", "comments")) {
			object, ok := comment.(*jsjson.Object)
			if !ok {
				continue
			}
			result.comments = append(result.comments, object.Clone().Set("pullId", member(pull, "id")).Set("runId", member(pull, "runId")))
		}
	}
	if len(result.feedback) > 0 || len(result.outcomes) > 0 || len(result.comments) > 0 {
		feedback := make([]any, len(result.feedback))
		for i, item := range result.feedback {
			feedback[i] = []any{member(item, "id"), member(item, "revision")}
		}
		outcomes := make([]any, len(result.outcomes))
		for i, outcome := range result.outcomes {
			outcomes[i] = outcome
		}
		digested := jsjson.Obj("feedback", feedback, "outcomes", outcomes)
		if len(result.comments) > 0 {
			comments := make([]any, len(result.comments))
			for i, item := range result.comments {
				comments[i] = []any{member(item, "pullId"), member(item, "id"), platform.Hash(member(item, "body"))}
			}
			digested.Set("comments", comments)
		}
		result.digest = platform.Hash(digested)
	}
	return result
}

// digestValue is a signal digest as a record keeps it: null for none.
func digestValue(digest string) any {
	if digest == "" {
		return nil
	}
	return digest
}

// workflowComplete reports whether a run (as stored) of a profile with an explicit workflow reached a terminal
// step of its stage's workflow with its actual checks (see domain.ValidateWorkflowExecution).
func workflowComplete(run *run) bool {
	if !reviewtier.IsWorkflowRun(run.value.Kind) {
		return false
	}
	profile := member(run.object, "profile")
	var fields struct {
		Stages []domain.Stage            `json:"stages"`
		Checks []domain.DevelopmentCheck `json:"checks"`
		Limits runtime.Limits            `json:"limits"`
	}
	if err := json.Unmarshal(jsjson.MustStringify(profile), &fields); err != nil {
		return false
	}
	var observations []domain.WorkflowObservation
	if value := member(run.object, "workflowObservations"); !nullish(value) {
		if err := json.Unmarshal(jsjson.MustStringify(value), &observations); err != nil {
			return false
		}
	}
	return domain.ValidateWorkflowExecution(domain.WorkflowProfile{
		Stages:   fields.Stages,
		Checks:   fields.Checks,
		Limits:   fields.Limits,
		Workflow: jsjson.MustStringify(member(profile, "workflow")),
	}, domain.Stage(run.value.Kind), observations) == nil
}

var artifactKinds = map[cstore.RunKind]store.Kind{
	cstore.RunKindBaseline: "baselines",
	cstore.RunKindOntology: "ontologies",
	cstore.RunKindDecision: "decisions",
}

// evidenceFor is the review evidence of a target's runs, oldest first: each run's session as it was frozen,
// observations of its outcome, artifact, scope, changes, checks, rounds, workflow steps and decisions, the
// business scenarios its scope fixed, what a reviewer still has to establish, and the target's signals. The
// evidence is redacted against the project's secrets as its JSON text.
func evidenceFor(ctx context.Context, c *platform.Context, id string, kind cstore.ReviewKind, runs []*run, all ReviewSignals) (*jsjson.Object, error) {
	last := runs[len(runs)-1]
	project, err := decodeRecord[cstore.Project](ctx, c.Store, "projects", last.value.ProjectID)
	if err != nil {
		return nil, err
	}
	var sessions, observations, scenarios []any
	var missing []string
	observe := func(runID any, kind string, key, value any) {
		text := string(jsjson.MustStringify(value))
		observations = append(observations, jsjson.Obj(
			"id", platform.Hash([]any{runID, kind, key}),
			"runId", runID,
			"kind", kind,
			"value", text,
			"digest", platform.Hash(text),
		))
	}
	for _, run := range runs {
		object, value := run.object, run.value
		runID := member(object, "id")
		session := jsjson.Obj(
			"runId", runID,
			"revision", member(object, "revision"),
			"kind", member(object, "kind"),
			"sourceSha", member(object, "sourceSha"),
			"baselineId", member(object, "baselineId"),
			"ontologyId", member(object, "ontologyId"),
			"profile", member(object, "profile"),
			"decisions", member(object, "decisionRevisions"),
			"analysis", coalesce(member(object, "analysisSnapshot"), member(object, "analysisResult"), nil),
			"request", coalesce(member(object, "requestSnapshot"), nil),
			"status", member(object, "status"),
			"stage", member(object, "stage"),
			"reason", member(object, "reason"),
			"cancelRequested", member(object, "cancelRequested"),
			"changes", member(object, "changes"),
			"checks", member(object, "checks"),
			"attempts", member(object, "attempts"),
			"workflowObservations", coalesce(member(object, "workflowObservations"), []any{}),
			"businessVerification", member(object, "businessVerification"),
		)
		if len(items(member(object, "plans"))) > 0 {
			session.Set("plans", member(object, "plans"))
		}
		if jsjson.Truthy(member(object, "evaluation")) {
			session.Set("evaluation", member(object, "evaluation"))
		}
		session.Set("resultId", member(object, "resultId")).
			Set("rounds", member(object, "rounds")).
			Set("activeMs", member(object, "activeMs")).
			Set("budgetId", budget.RunBudget(value).ID)
		sessions = append(sessions, session)
		observe(runID, "outcome", "result", jsjson.Obj(
			"status", member(object, "status"),
			"stage", member(object, "stage"),
			"reason", member(object, "reason"),
			"resultId", member(object, "resultId"),
			"rounds", member(object, "rounds"),
			"activeMs", member(object, "activeMs"),
		))
		resultID, resultRevision := member(object, "resultId"), member(object, "resultRevision")
		if artifact, ok := artifactKinds[value.Kind]; ok && jsjson.Truthy(resultID) && jsjson.Truthy(resultRevision) &&
			(value.Kind != cstore.RunKindOntology || project.OntologyEnabled) {
			revisionNumber, _ := resultRevision.(float64)
			result, err := revision(ctx, c.Store, artifact, textOf(resultID), value.ProjectID, revisionNumber-1)
			if err != nil {
				return nil, err
			}
			if result != nil && member(result, "revision") == resultRevision {
				observe(runID, "outcome", "artifact", result)
			} else {
				missing = append(missing, "원래 결과 개정을 확인해야 합니다: "+textOf(runID))
			}
		}
		if scope := member(session, "analysis", "workScope"); jsjson.Truthy(scope) {
			ids := func(list string) []any {
				out := []any{}
				for _, item := range items(member(scope, list)) {
					out = append(out, member(item, "id"))
				}
				return out
			}
			observe(runID, "scope", "scope", jsjson.Obj(
				"contextIds", ids("contexts"),
				"ruleIds", ids("rules"),
				"handoffIds", ids("handoffs"),
				"digest", platform.Hash(scope),
			))
			for _, scenario := range items(member(scope, "scenarios")) {
				index := slices.IndexFunc(scenarios, func(item any) bool {
					return js.StrictEqual(member(item, "id"), member(scenario, "id"))
				})
				if index >= 0 && platform.Hash(scenarios[index]) != platform.Hash(scenario) {
					missing = append(missing, "같은 시나리오의 기준이 달라졌습니다: "+textOf(member(scenario, "id")))
				} else if index < 0 {
					scenarios = append(scenarios, scenario)
				}
			}
		} else if slices.Contains([]cstore.RunKind{cstore.RunKindAnalysis, cstore.RunKindDecision, cstore.RunKindChange}, value.Kind) {
			missing = append(missing, "고정 업무 범위를 확인해야 합니다: "+textOf(runID))
		}
		if jsjson.Truthy(member(object, "requestId")) && !jsjson.Truthy(member(session, "request")) {
			missing = append(missing, "원래 요청 개정을 확인해야 합니다: "+textOf(runID))
		}
		for _, change := range items(member(object, "changes")) {
			observe(runID, "change", member(change, "path"), jsjson.Obj("path", member(change, "path"), "digest", platform.Hash(change)))
		}
		for i, check := range items(member(object, "checks")) {
			observe(runID, "check", jsjson.FormatNumber(float64(i)), check)
		}
		for _, attempt := range items(member(object, "attempts")) {
			round := member(attempt, "round")
			observe(runID, "outcome", "round-"+textOf(round), attempt)
			for i, check := range items(member(attempt, "checks")) {
				numbered := jsjson.Obj("round", round)
				if object, ok := check.(*jsjson.Object); ok {
					for _, k := range object.Keys() {
						v, _ := object.Get(k)
						numbered.Set(k, v)
					}
				}
				observe(runID, "check", "round-"+textOf(round)+"-"+jsjson.FormatNumber(float64(i)), numbered)
			}
		}
		for _, observation := range items(coalesce(member(object, "workflowObservations"), []any{})) {
			observe(runID, "workflow", member(observation, "stepId"), observation)
		}
		if jsjson.Truthy(member(object, "profile", "workflow")) && !workflowComplete(run) {
			missing = append(missing, "필수 인계·검사 또는 작업 결과가 미완료입니다: "+textOf(runID))
		}
		for _, ref := range value.DecisionRevisions {
			decision, err := revision(ctx, c.Store, "decisions", ref.ID, value.ProjectID, ref.Revision-1)
			if err != nil {
				return nil, err
			}
			if decision == nil || member(decision, "revision") != ref.Revision {
				missing = append(missing, "결정의 고정 개정이 없습니다: "+ref.ID)
				continue
			}
			observe(runID, "decision", ref.ID, jsjson.Obj(
				"title", member(decision, "title"),
				"body", member(decision, "body"),
				"verification", member(decision, "verification"),
				"scope", member(decision, "scope"),
				"requiredScenarios", member(decision, "requiredScenarios"),
				"revision", member(decision, "revision"),
			))
		}
	}
	attached := signalsFor(kind, runs, all)
	for _, outcome := range attached.outcomes {
		observe(member(outcome, "runId"), "outcome", "pull-"+textOf(member(outcome, "pullId")), outcome)
	}
	for _, item := range attached.feedback {
		runID := member(last.object, "id")
		switch member(item, "targetType") {
		case "run":
			runID = member(item, "targetId")
		case "pull":
			for _, pull := range attached.pulls {
				if js.StrictEqual(member(pull, "id"), member(item, "targetId")) {
					runID = member(pull, "runId")
					break
				}
			}
		}
		observe(runID, "feedback", member(item, "id"), jsjson.Obj(
			"targetType", member(item, "targetType"),
			"targetId", member(item, "targetId"),
			"authorId", member(item, "authorId"),
			"at", member(item, "createdAt"),
			"body", member(item, "body"),
		))
	}
	for _, comment := range attached.comments {
		observe(member(comment, "runId"), "feedback", "pull-"+textOf(member(comment, "pullId"))+"-"+textOf(member(comment, "id")), jsjson.Obj(
			"targetType", "pull_comment",
			"targetId", member(comment, "pullId"),
			"authorId", member(comment, "author"),
			"kind", member(comment, "kind"),
			"state", member(comment, "state"),
			"at", member(comment, "at"),
			"body", member(comment, "body"),
		))
	}
	if !project.OntologyEnabled {
		missing = append(missing, ontologyOff)
	}
	missingValues := make([]any, len(missing))
	for i, item := range missing {
		missingValues[i] = item
	}
	evidence := jsjson.Obj(
		"reviewId", id,
		"kind", string(kind),
		"iterationId", iteration(last),
		"requestId", member(last.object, "requestId"),
		"ontologyEnabled", project.OntologyEnabled,
		"sessions", orEmpty(sessions),
		"observations", orEmpty(observations),
		"scenarios", orEmpty(scenarios),
		"missing", missingValues,
	)
	if attached.digest != "" {
		evidence.Set("signalDigest", attached.digest)
	}
	redacted, err := c.Store.Redact(ctx, project.ID, string(jsjson.MustStringify(evidence)))
	if err != nil {
		return nil, err
	}
	parsed, err := jsjson.Parse(redacted)
	object, ok := parsed.(*jsjson.Object)
	if err != nil || !ok {
		return nil, fail(domain.InternalError)
	}
	return object, nil
}

func orEmpty(values []any) []any {
	if values == nil {
		return []any{}
	}
	return values
}

// target is a review target: a review of one session, or of the sessions of one processing iteration.
type target struct {
	id   string
	kind cstore.ReviewKind
	runs []*run
}

// SyncReviewTargets keeps the review targets of finished work current, for the project or, with projectID
// nil, every project. A queued review whose run ended is incomplete with that run's reason. Every finished
// workflow run — not a review, a pull request task, a benchmark replay or an improvement request, which are
// not request work to review — is a session target, and the sessions of one processing iteration of a request
// are a workflow target once it holds a change or an unsuccessful session or its request asks a question,
// changed nothing or was cancelled. A target whose sessions, ontology setting and signals are unchanged, or
// whose evidence digest is unchanged, keeps its review; otherwise its review becomes pending with the new
// evidence, its generation moving on past an assessed one. An adopted evolution records what each later change
// under its exact combination showed of its scenarios (a reflection). Scans are read-only until a target
// changes, and each change is a short transaction that checks the revisions it rests on again, so inventory
// reads never hold the installation write fence against login, approvals or run completion. Review completion
// never creates another review.
func SyncReviewTargets(ctx context.Context, c *platform.Context, projectID *string) error {
	if err := c.CheckControl(ctx); err != nil {
		return err
	}
	runs, err := listRuns(ctx, c.Store, projectID)
	if err != nil {
		return err
	}
	for _, run := range runs {
		if run.value.Kind != cstore.RunKindReview || !TerminalForReview(run.value.Status) || run.value.ReviewID == nil || *run.value.ReviewID == "" {
			continue
		}
		if err := endQueuedReview(ctx, c, run, *run.value.ReviewID); err != nil {
			return err
		}
	}
	var work []*run
	for _, run := range runs {
		value := run.value
		if value.Kind != cstore.RunKindReview && !reviewtier.IsPullTask(value.Kind) && value.Benchmark == nil &&
			value.Improvement == nil && TerminalForReview(value.Status) {
			work = append(work, run)
		}
	}
	feedback, err := listObjects(ctx, c.Store, "feedback", projectID)
	if err != nil {
		return err
	}
	pulls, err := listObjects(ctx, c.Store, "pulls", projectID)
	if err != nil {
		return err
	}
	all := ReviewSignals{Feedback: feedback, Pulls: pulls}
	var targets []target
	for _, item := range work {
		targets = append(targets, target{id: platform.Hash("session:" + item.value.ID), kind: cstore.Session, runs: []*run{item}})
	}
	var groups ordered
	for _, run := range work {
		if run.value.RequestID != nil && *run.value.RequestID != "" {
			groups.add(textOf(iteration(run)), run)
		}
	}
	for _, group := range groups.keys {
		sessions := groups.groups[group]
		request, err := decodeRecord[cstore.WorkRequest](ctx, c.Store, "requests", *sessions[len(sessions)-1].value.RequestID)
		if err != nil {
			return err
		}
		due := slices.Contains([]cstore.WorkRequestState{cstore.NeedsClarification, cstore.WorkRequestStateNoChange, cstore.WorkRequestStateCancelled}, request.State)
		for _, run := range sessions {
			due = due || run.value.Kind == cstore.RunKindChange ||
				slices.Contains([]cstore.RunStatus{cstore.RunStatusFailed, cstore.RunStatusCancelled, cstore.RunStatusUnknown}, run.value.Status)
		}
		if due {
			targets = append(targets, target{id: platform.Hash("workflow:" + group), kind: cstore.ReviewKindWorkflow, runs: sessions})
		}
	}
	for _, target := range targets {
		if err := syncTarget(ctx, c, target, all); err != nil {
			return err
		}
	}
	for _, run := range work {
		if run.value.Kind != cstore.RunKindChange || run.value.EvolutionID == nil || *run.value.EvolutionID == "" {
			continue
		}
		if err := reflect(ctx, c, run); err != nil {
			return err
		}
	}
	return nil
}

// endQueuedReview records a queued review whose run ended as incomplete, with the run's reason.
func endQueuedReview(ctx context.Context, c *platform.Context, run *run, reviewID string) error {
	review, err := getObject(ctx, c.Store, "reviews", reviewID)
	if err != nil || review == nil || member(review, "runId") != run.value.ID || member(review, "status") != string(cstore.ReviewStatusQueued) {
		return err
	}
	return c.Store.Atomic(ctx, func(ctx context.Context) error {
		current, err := requireRun(ctx, c.Store, run.value.ID)
		if err != nil {
			return err
		}
		raw, err := c.Store.Require(ctx, "reviews", textOf(member(review, "id")))
		if err != nil {
			return err
		}
		latest, err := record(raw)
		if err != nil {
			return err
		}
		if member(latest, "runId") != current.value.ID || member(latest, "status") != string(cstore.ReviewStatusQueued) ||
			!TerminalForReview(current.value.Status) {
			return nil
		}
		revisionNumber, _ := latest.Number("revision")
		return put(ctx, c.Store, "reviews", latest.Clone().
			Set("status", string(cstore.ReviewStatusIncomplete)).
			Set("reason", coalesce(member(current.object, "reason"), reviewIncomplete)).
			Set("updatedAt", c.Now()), revisionNumber)
	})
}

// syncTarget brings one target's review up to date.
func syncTarget(ctx context.Context, c *platform.Context, target target, all ReviewSignals) error {
	before, err := getObject(ctx, c.Store, "reviews", target.id)
	if err != nil {
		return err
	}
	if before != nil && member(before, "status") == string(cstore.ReviewStatusQueued) {
		return nil
	}
	if before != nil {
		unchanged, err := sameSessions(ctx, c, before, target, all)
		if err != nil || unchanged {
			return err
		}
	}
	ordered := target.runs
	slices.SortStableFunc(ordered, func(a, b *run) int { return byCreation(a.object, b.object) })
	evidence, err := evidenceFor(ctx, c, target.id, target.kind, ordered, all)
	if err != nil {
		return err
	}
	digest := ReviewEvidenceDigest(evidence)
	if before != nil && member(before, "evidenceDigest") == digest {
		return nil
	}
	return c.Store.Atomic(ctx, func(ctx context.Context) error {
		current, err := getObject(ctx, c.Store, "reviews", target.id)
		if err != nil {
			return err
		}
		if current != nil && (member(current, "status") == string(cstore.ReviewStatusQueued) || member(current, "evidenceDigest") == digest) {
			return nil
		}
		for _, source := range ordered {
			latest, err := requireRun(ctx, c.Store, source.value.ID)
			if err != nil {
				return err
			}
			if latest.value.Revision != source.value.Revision {
				return nil
			}
		}
		project, err := decodeRecord[cstore.Project](ctx, c.Store, "projects", ordered[0].value.ProjectID)
		if err != nil {
			return err
		}
		if member(evidence, "ontologyEnabled") != project.OntologyEnabled {
			return nil
		}
		next, generation, previous, expected := current, 1.0, any(nil), 0.0
		if current == nil {
			entity, err := c.Entity(ordered[0].value.ProjectID, target.id)
			if err != nil {
				return err
			}
			next = entity.Object()
		} else {
			generation, _ = current.Number("generation")
			if jsjson.Truthy(member(current, "assessment")) {
				generation++
			}
			expected, _ = current.Number("revision")
			previous = expected
			next = current.Clone()
		}
		var reason any
		if parts := missingTexts(evidence); parts != "" {
			reason = parts
		}
		next.Set("kind", string(target.kind)).
			Set("iterationId", member(evidence, "iterationId")).
			Set("requestId", member(evidence, "requestId")).
			Set("generation", generation).
			Set("evidence", evidence).
			Set("evidenceDigest", digest).
			Set("status", string(cstore.ReviewStatusPending)).
			Set("reason", reason).
			Set("runId", nil).
			Set("requestedFromRevision", nil).
			Set("assessment", nil).
			Set("previousRevision", previous).
			Set("updatedAt", c.Now())
		return put(ctx, c.Store, "reviews", next, expected)
	})
}

// missingTexts are the evidence's missing items joined by spaces.
func missingTexts(evidence *jsjson.Object) string {
	var parts []string
	for _, item := range items(member(evidence, "missing")) {
		parts = append(parts, textOf(item))
	}
	return strings.Join(parts, " ")
}

// sameSessions reports whether a review's evidence already holds exactly the target's sessions at their
// revisions, under the project's current ontology setting, with the target's current signals.
func sameSessions(ctx context.Context, c *platform.Context, before *jsjson.Object, target target, all ReviewSignals) (bool, error) {
	sessions := items(member(before, "evidence", "sessions"))
	if len(sessions) != len(target.runs) {
		return false, nil
	}
	for _, session := range sessions {
		if !slices.ContainsFunc(target.runs, func(run *run) bool {
			return member(session, "runId") == run.value.ID && member(session, "revision") == run.value.Revision
		}) {
			return false, nil
		}
	}
	project, err := decodeRecord[cstore.Project](ctx, c.Store, "projects", textOf(member(before, "projectId")))
	if err != nil {
		return false, err
	}
	if member(before, "evidence", "ontologyEnabled") != project.OntologyEnabled {
		return false, nil
	}
	return js.StrictEqual(coalesce(member(before, "evidence", "signalDigest"), nil), digestValue(signalsFor(target.kind, target.runs, all).digest)), nil
}

// reflect records on the adopted evolution a change ran under what the change showed: confirmed when it kept
// the evolution's scenarios under exactly the adopted combination with verified business evidence, violated
// when its verification was violated, unknown otherwise; with each scenario's status before (in the reviewed
// evidence) and after, the change's digest and its paths.
func reflect(ctx context.Context, c *platform.Context, run *run) error {
	bundle, err := getObject(ctx, c.Store, "evolutions", *run.value.EvolutionID)
	if err != nil || bundle == nil {
		return err
	}
	activation := member(bundle, "activation")
	if member(bundle, "status") != string(cstore.EvolutionStatusAdopted) || !jsjson.Truthy(activation) {
		return nil
	}
	if requestID := member(bundle, "requestId"); jsjson.Truthy(requestID) {
		if run.value.RequestID == nil || *run.value.RequestID == "" {
			return nil
		}
		request, err := decodeRecord[cstore.WorkRequest](ctx, c.Store, "requests", textOf(requestID))
		if err != nil {
			return err
		}
		if request.LogicalKey != run.value.LogicalKey {
			return nil
		}
	}
	var required, actual []cstore.BusinessScenario
	if err := json.Unmarshal(jsjson.MustStringify(member(bundle, "scenarios")), &required); err != nil {
		return fail(domain.InternalError)
	}
	if analysis, ok := run.value.AnalysisSnapshot.Get(); ok && analysis.WorkScope != nil {
		actual = analysis.WorkScope.Scenarios
	}
	preserved := len(required) > 0 && improvement.ScenariosPreserved(required, actual)
	object := run.object
	exact := js.StrictEqual(member(object, "baselineId"), member(activation, "baselineId")) &&
		js.StrictEqual(member(object, "ontologyId"), member(activation, "ontologyId")) &&
		js.StrictEqual(member(object, "profile", "id"), member(activation, "profileId")) &&
		js.StrictEqual(member(object, "sourceSha"), member(activation, "sourceSha"))
	proof := run.value.BusinessVerification
	passed := reviewdomain.BusinessVerificationPassed(run.raw)
	verdict := "unknown"
	switch {
	case proof != nil && proof.Verdict == cstore.BusinessVerificationVerdictViolated:
		verdict = "violated"
	case preserved && exact && passed:
		verdict = "confirmed"
	}
	reason := reflectionUnconfirmed
	switch {
	case !preserved:
		reason = reflectionUnpreserved
	case !exact:
		reason = reflectionInexact
	case passed:
		reason = reflectionConfirmed
	}
	review, err := revision(ctx, c.Store, "reviews", textOf(member(bundle, "reviewId")), textOf(member(bundle, "projectId")),
		numberOf(member(bundle, "reviewRevision"))-1)
	if err != nil {
		return err
	}
	scenarios := make([]any, len(required))
	for i, scenario := range required {
		after := any("unknown")
		if proof != nil {
			for _, item := range proof.Scenarios {
				if item.ID == scenario.ID {
					after = string(item.Status)
					break
				}
			}
		}
		before := any("unknown")
	sessions:
		for _, session := range items(member(review, "evidence", "sessions")) {
			for _, item := range items(member(session, "businessVerification", "scenarios")) {
				if member(item, "id") == scenario.ID {
					if status := member(item, "status"); jsjson.Truthy(status) {
						before = status
					}
					break sessions
				}
			}
		}
		scenarios[i] = jsjson.Obj("id", scenario.ID, "before", before, "after", after)
	}
	paths := []any{}
	for _, change := range items(member(object, "changes")) {
		paths = append(paths, member(change, "path"))
	}
	reflection := jsjson.Obj(
		"runId", run.value.ID,
		"verdict", verdict,
		"reason", reason,
		"scenarios", scenarios,
		"changeDigest", platform.Hash(member(object, "changes")),
		"paths", paths,
	)
	digest := platform.Hash(reflection)
	if platform.Hash(priorReflection(bundle, run.value.ID)) == digest {
		return nil
	}
	return c.Store.Atomic(ctx, func(ctx context.Context) error {
		latest, err := requireRun(ctx, c.Store, run.value.ID)
		if err != nil {
			return err
		}
		if latest.value.Revision != run.value.Revision {
			return nil
		}
		raw, err := c.Store.Require(ctx, "evolutions", textOf(member(bundle, "id")))
		if err != nil {
			return err
		}
		current, err := record(raw)
		if err != nil {
			return err
		}
		if member(current, "status") != string(cstore.EvolutionStatusAdopted) || platform.Hash(priorReflection(current, run.value.ID)) == digest {
			return nil
		}
		reflections := []any{}
		for _, item := range items(member(current, "reflections")) {
			if member(item, "runId") != run.value.ID {
				reflections = append(reflections, item)
			}
		}
		revisionNumber, _ := current.Number("revision")
		return put(ctx, c.Store, "evolutions", current.Clone().
			Set("reflections", append(reflections, reflection)).
			Set("updatedAt", c.Now()), revisionNumber)
	})
}

// priorReflection is the evolution's reflection of the run, null for none.
func priorReflection(bundle *jsjson.Object, runID string) any {
	for _, item := range items(member(bundle, "reflections")) {
		if member(item, "runId") == runID {
			return item
		}
	}
	return nil
}

func numberOf(value any) float64 {
	number, ok := value.(float64)
	if !ok {
		return math.NaN()
	}
	return number
}
