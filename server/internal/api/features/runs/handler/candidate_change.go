package runshandler

import (
	"context"
	"math"
	"slices"

	factoryloopdomain "github.com/haandol/milo/server/internal/api/features/factory-loop/domain"
	profiledomain "github.com/haandol/milo/server/internal/api/features/profile/domain"
	reviewdomain "github.com/haandol/milo/server/internal/api/features/review/domain"
	runsdomain "github.com/haandol/milo/server/internal/api/features/runs/domain"
	"github.com/haandol/milo/server/internal/api/platform"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/budget"
	factorysettings "github.com/haandol/milo/server/internal/domain/factory"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The reasons the plan and build results record on a run.
const (
	planProblemsBenchmarkReason = "계획이 승인된 업무 시나리오를 그대로 실행할 수 없다고 보고했습니다. 벤치마크 재실행은 사람을 기다리지 않으므로 이 재실행을 실패로 끝냈습니다."
	planProblemsReason          = "계획이 승인된 업무 시나리오를 그대로 실행할 수 없다고 보고했습니다. 시나리오를 다시 확인해야 합니다."
	planMalformedReason         = "계획 출력이 계획 형식에 맞지 않았습니다."
	planIncompleteReason        = "계획이 필수 업무 시나리오마다 인터페이스와 테스트 방법을 하나씩 정하지 않았습니다."
	checksFailedReason          = "등록 개발 검사가 통과하지 않았습니다."
	screenFailedReason          = "The route could not be captured."
)

// screensMax is how many captured preview screens a round keeps.
const screensMax = 10

// runStallLimit is the stall time a run's executions were given (see factorysettings.StallLimitMS).
func runStallLimit(run *cstore.RunsClass) float64 {
	if run.Execution == nil {
		return factorysettings.StallLimitMS(nil)
	}
	return factorysettings.StallLimitMS(&run.Execution.StallMS)
}

// verificationRecord is a business verification as a run keeps it, in the key order the TypeScript server writes
// it: sourceSha, scopeDigest, changeDigest, checkDigest, profileDigest, verdict, reasons, workUnits, sharedScope,
// scenarios, then the assessment it judged (absent without one). A scenario keeps the results of its checks as
// checks lists them and the receipt of its probe as the assessment lists it.
func verificationRecord(v cstore.BusinessVerification, checks []any, assessment any) *jsjson.Object {
	units := make([]any, len(v.WorkUnits))
	for i, unit := range v.WorkUnits {
		units[i] = jsjson.Obj("id", unit.ID, "contextId", unit.ContextID, "paths", stringList(unit.Paths), "ruleIds", stringList(unit.RuleIDS),
			"handoffIds", stringList(unit.HandoffIDS))
	}
	shared := make([]any, len(v.SharedScope))
	for i, scope := range v.SharedScope {
		shared[i] = jsjson.Obj("id", scope.ID, "contextIds", stringList(scope.ContextIDS), "responsibility", scope.Responsibility,
			"paths", stringList(scope.Paths), "ruleIds", stringList(scope.RuleIDS))
	}
	receipts := items(field(assessment, "receipts"))
	scenarios := make([]any, len(v.Scenarios))
	for i, scenario := range v.Scenarios {
		object := jsjson.Obj("id", scenario.ID, "criterion", scenario.Criterion, "input", scenario.Input, "expectedOutcome", scenario.ExpectedOutcome)
		if scenario.Behavior != nil && *scenario.Behavior != "" {
			object.Set("behavior", string(*scenario.Behavior))
		}
		actual := []any{}
		for _, check := range checks {
			if slices.Contains(scenario.CheckRefs, textOf(field(check, "name"))) {
				actual = append(actual, check)
			}
		}
		object.Set("ruleIds", stringList(scenario.RuleIDS)).Set("handoffIds", stringList(scenario.HandoffIDS)).
			Set("checkRefs", stringList(scenario.CheckRefs)).Set("status", string(scenario.Status)).Set("checks", actual)
		if scenario.Evidence != nil {
			object.Set("evidence", string(*scenario.Evidence))
		}
		if scenario.Probe != nil {
			index := slices.IndexFunc(receipts, func(receipt any) bool {
				return field(receipt, "scenarioId") == scenario.Probe.ScenarioID && field(receipt, "digest") == scenario.Probe.Digest
			})
			if index >= 0 {
				object.Set("probe", receipts[index])
			} else {
				object.Set("probe", jsonValue(scenario.Probe))
			}
		}
		scenarios[i] = object
	}
	object := jsjson.Obj("sourceSha", v.SourceSHA, "scopeDigest", v.ScopeDigest, "changeDigest", v.ChangeDigest, "checkDigest", v.CheckDigest,
		"profileDigest", v.ProfileDigest, "verdict", string(v.Verdict), "reasons", stringList(v.Reasons), "workUnits", units,
		"sharedScope", shared, "scenarios", scenarios)
	if jsjson.Truthy(assessment) {
		object.Set("assessment", assessment)
	}
	return object
}

// scopeOf is the work scope of an analysis JSON value, nil without one.
func scopeOf(analysis any) *cstore.WorkScope {
	scope, _ := typed[*cstore.WorkScope](field(analysis, "workScope"))
	return scope
}

// fixedAnalysis is the analysis a change run is judged against: its frozen snapshot, or its request's
// (undefined without either).
func fixedAnalysis(run *entry[cstore.RunsClass], request *entry[cstore.WorkRequest]) any {
	if analysis := member(run.object, "analysisSnapshot"); !nullish(analysis) {
		return analysis
	}
	if request == nil {
		return jsjson.Undefined{}
	}
	return member(request.object, "analysis")
}

func rawJSON(value any) []byte {
	if _, ok := value.(jsjson.Undefined); ok {
		return nil
	}
	return jsjson.MustStringify(value)
}

// consumed sets the run's record of the plan or evaluation execution whose result it accepts now (see
// runsdomain.Consumed); without a work id the record does not change.
func consumed(object *jsjson.Object, run *cstore.RunsClass, workID string) *jsjson.Object {
	if ids, ok := runsdomain.Consumed(run.PhaseWorkIDS, workID); ok {
		object.Set("phaseWorkIds", stringList(ids))
	}
	return object
}

// AcceptPlan adopts a plan phase's plan without a person, when it plans every required scenario of the fixed
// scope exactly once, each with an interface and a test method that are not blank; the approved wording stays
// the scenario's own. The run must be a change run and the result a change result (invalid_input) with a fixed
// scope (not_ready). A plan that reports an approved scenario as not executable as approved, or as having to
// change, is kept as evidence and returns the request to its decision; a benchmark replay or an improvement
// request waits for no person, so such a plan ends it failed. A plan that does not cover the scope, or a stalled
// planner, is planned again while re-plans are left (domain.ReplanLimit across the request's runs) and a round
// and active time remain, and the run fails otherwise. A new plan revision fixes no probes: its first evaluation
// writes them, except for a benchmark replay, whose case fixed them. The result is JSON as the caller parsed it.
func (r *CandidateResults) AcceptPlan(ctx context.Context, id string, result *jsjson.Object) error {
	c := r.ctx
	return c.Store.Atomic(ctx, func(ctx context.Context) error {
		run, err := requireEntry[cstore.RunsClass](ctx, c, "runs", id)
		if err != nil {
			return err
		}
		if err := check(run.value.Kind == cstore.RunKindChange && field(result, "candidate", "kind") == "change", domain.InvalidInput); err != nil {
			return err
		}
		actor, err := c.User(ctx, run.value.ActorID)
		if err != nil {
			return err
		}
		var request *entry[cstore.WorkRequest]
		if run.value.RequestID != nil && *run.value.RequestID != "" {
			if request, err = requireEntry[cstore.WorkRequest](ctx, c, "requests", *run.value.RequestID); err != nil {
				return err
			}
		}
		scope := field(fixedAnalysis(run, request), "workScope")
		if err := check(jsjson.Truthy(scope), domain.NotReady); err != nil {
			return err
		}
		now := float64(c.Now())
		attempts := 1.0
		if run.value.PlanAttempts != nil {
			attempts += *run.value.PlanAttempts
		}
		common := run.object.Clone().Set("model", member(result, "model")).Set("toolVersion", member(result, "toolVersion")).
			Set("usage", roundUsage(run, result)).Set("rateLimits", latestRateLimits(run, member(result, "rateLimits"))).
			Set("planAttempts", attempts)
		consumed(common, run.value, textOf(member(result, "workId"))).Set("updatedAt", now)
		stalled := jsjson.Truthy(member(result, "stalled"))
		var output any = jsjson.Undefined{}
		if !stalled {
			output = member(result, "plan")
		}
		problems := items(field(output, "scenarioProblems"))
		if jsjson.Truthy(output) && len(problems) > 0 {
			// The ticket shows its requester these reasons, so a secret in one never reaches the record.
			redact, err := c.Store.Redactor(ctx, run.value.ProjectID)
			if err != nil {
				return err
			}
			reported := make([]any, len(problems))
			for i, problem := range problems {
				object, _ := problem.(*jsjson.Object)
				reported[i] = object.Clone().Set("reason", redact(textOf(field(problem, "reason"))))
			}
			review := jsjson.Obj("problems", reported, "at", now)
			ended := budget.EndedActiveTime(common, run.value, now).Set("planReview", review).Set("phase", string(cstore.RunPhasePlanning))
			unattended := run.value.Benchmark != nil || run.value.Improvement != nil
			if unattended {
				ended.Set("status", string(cstore.RunStatusFailed)).Set("stage", "plan_invalid").Set("reason", planProblemsBenchmarkReason)
			} else {
				// Once the scenarios are confirmed again, the run plans anew.
				ended.Set("status", string(cstore.AwaitingUser)).Set("stage", "scope_review").Set("reason", planProblemsReason)
			}
			if _, err := c.Store.Put(ctx, "runs", jsjson.MustStringify(ended), int64(run.value.Revision)); err != nil {
				return err
			}
			if !unattended && request != nil {
				if _, err := c.Store.Put(ctx, "requests", jsjson.MustStringify(request.object.Clone().Set("state", string(cstore.NeedsDecision)).
					Set("updatedAt", c.Now())), int64(request.value.Revision)); err != nil {
					return err
				}
			}
			return c.Store.Audit(ctx, run.value.ProjectID, actor.ID, "run.plan_review", id, c.Now())
		}
		var ids []string
		for _, scenario := range items(field(scope, "scenarios")) {
			ids = append(ids, textOf(field(scenario, "id")))
		}
		planned := items(field(output, "scenarios"))
		// Every required scenario once, each with an interface and a test method that say something.
		plannedIDs := map[string]bool{}
		for _, item := range planned {
			plannedIDs[textOf(field(item, "scenarioId"))] = true
		}
		complete := jsjson.Truthy(output) && len(planned) == len(ids) && len(plannedIDs) == len(ids) &&
			!slices.ContainsFunc(planned, func(item any) bool {
				return !slices.Contains(ids, textOf(field(item, "scenarioId"))) || jsjson.Trim(textOf(field(item, "interface"))) == "" ||
					jsjson.Trim(textOf(field(item, "testMethod"))) == ""
			})
		if !complete {
			// Planning again is a re-plan of the request, which allows domain.ReplanLimit of them across its runs
			// and only while a round is left to build the plan in.
			activeMS, rounds, err := r.usage(ctx, run.value)
			if err != nil {
				return err
			}
			limits := budget.RunBudget(run.value).Limits
			used, err := r.ReplansUsed(ctx, run.value, attempts)
			if err != nil {
				return err
			}
			again := used < domain.ReplanLimit && rounds < limits.Rounds && activeMS < limits.ActiveMS
			reason := planIncompleteReason
			switch {
			case stalled:
				reason = domain.StallReason(textOf(member(result, "stalledProcess")), runStallLimit(run.value), true)
			case !jsjson.Truthy(output):
				reason = planMalformedReason
			}
			if !again {
				budget.EndedActiveTime(common, run.value, now)
			}
			common.Set("phase", string(cstore.RunPhasePlanning))
			if again {
				common.Set("status", string(cstore.RunStatusRunning)).Set("stage", "replanning").Set("reason", nil)
			} else {
				common.Set("status", string(cstore.RunStatusFailed)).Set("stage", "plan_invalid").Set("reason", reason)
			}
			// What the next plan phase is told: the control service's own finding, kept apart from the
			// evaluator's feedback, which stays for the plan that follows it.
			_, err = c.Store.Put(ctx, "runs", jsjson.MustStringify(common.Set("planRejection", reason)), int64(run.value.Revision))
			return err
		}
		previous := items(member(run.object, "plans"))
		// In the fixed scope's order, so every revision lists the scenarios alike.
		ordered := make([]any, len(ids))
		for i, scenarioID := range ids {
			ordered[i] = planned[slices.IndexFunc(planned, func(item any) bool { return field(item, "scenarioId") == scenarioID })]
		}
		plan := jsjson.Obj("revision", float64(len(previous)+1), "scenarios", ordered, "notes", field(output, "notes"))
		if evaluation := member(run.object, "evaluation"); len(previous) > 0 && field(evaluation, "followed") == "replan" {
			plan.Set("replanOf", jsjson.Obj("round", field(evaluation, "round"), "feedback", field(evaluation, "verdict", "feedback")))
		}
		common.Set("plans", append(slices.Clone(previous), plan.Set("createdAt", c.Now())))
		if run.value.Benchmark == nil {
			common.Set("evaluationProbes", []any{})
			// A new plan revision's first evaluation fixes its own UI tests.
			common.Delete("evaluationUiTests")
		}
		adopted := common.Set("planRejection", nil).Set("phase", string(cstore.Building)).Set("stage", "building").Set("reason", nil)
		if _, err := c.Store.Put(ctx, "runs", jsjson.MustStringify(adopted), int64(run.value.Revision)); err != nil {
			return err
		}
		return c.Store.Audit(ctx, run.value.ProjectID, actor.ID, "run.plan_adopted", id, c.Now())
	})
}

// ReplansUsed is how many re-plans the run's request made across its runs: every plan phase after each run's
// first, attempts counting this run's own plan phases.
func (r *CandidateResults) ReplansUsed(ctx context.Context, run *cstore.RunsClass, attempts float64) (float64, error) {
	runs, err := list[cstore.RunsClass](ctx, r.ctx, "runs", &run.ProjectID)
	if err != nil {
		return 0, err
	}
	allowance := budget.RunBudget(run).ID
	used := 0.0
	for _, other := range runs {
		if other.ID != run.ID && other.Kind == cstore.RunKindChange && budget.RunBudget(other).ID == allowance {
			planAttempts := 0.0
			if other.PlanAttempts != nil {
				planAttempts = *other.PlanAttempts
			}
			used += math.Max(0, planAttempts-1)
		}
	}
	return used + math.Max(0, attempts-1), nil
}

// planAttemptsOf is the run's recorded plan attempts, 0 without any.
func planAttemptsOf(run *cstore.RunsClass) float64 {
	if run.PlanAttempts == nil {
		return 0
	}
	return *run.PlanAttempts
}

// acceptChange records one completed build of a change run. A build outside the approved scope — stalled or
// not — keeps its changes as evidence on its attempt, leaves the checkpoint where it was and returns the
// request to decision confirmation. Any other build becomes the checkpoint: one whose registered checks all
// passed with changes goes on to its evaluation, one without changes is done, and one that failed its checks or
// stalled is built again within the allowance, unless it failed as the rounds just before it did. A stalled
// build never passes and its reason names the process that stalled. A build that changes behavior adds a test
// of it; an improvement request's build stays inside the files an improvement may change, and records what it
// weakens. Captured preview screens are kept as their own records, and the earlier build's UI test report leaves
// the run. The writes are the caller's transaction's.
func (r *CandidateResults) acceptChange(ctx context.Context, id string, run *entry[cstore.RunsClass], common, candidate *jsjson.Object,
	actor *cstore.User, workflowComplete bool, snapshot rt.RuntimeSnapshot, stalled string, captures []any,
	reportedHooks []cstore.HookResult, workspace any, workID string) error {
	c := r.ctx
	now := float64(c.Now())
	// A benchmark replay belongs to no request; its frozen analysis is the only scope it is judged against.
	var request *entry[cstore.WorkRequest]
	var err error
	if run.value.RequestID != nil && *run.value.RequestID != "" {
		if request, err = requireEntry[cstore.WorkRequest](ctx, c, "requests", *run.value.RequestID); err != nil {
			return err
		}
	}
	analysis := fixedAnalysis(run, request)
	changes := member(candidate, "changes")
	checks := member(candidate, "checks")
	changeValues, _ := typed[[]cstore.FileChange](changes)
	results, _ := typed[[]domain.CheckResult](checks)
	registered := make([]domain.DevelopmentCheck, len(run.value.Profile.Checks))
	for i, check := range run.value.Profile.Checks {
		registered[i] = domain.RegisteredCheck(check)
	}
	// A bootstrap change has no registered check to pass: its build goes on to its evaluation on its own.
	checksPassed := domain.ChangeChecksHeld(registered, results)
	// The build ran to its end: not stalled, its checks passed and its workflow completed.
	complete := stalled == "" && checksPassed && workflowComplete
	// The build's own conditions: its scope, its checks and the workflow it ran. Its evaluation comes next.
	verification := reviewdomain.VerifyBusinessChange(reviewdomain.BusinessChange{Analysis: rawJSON(analysis),
		Profile: rawJSON(member(run.object, "profile")), Snapshot: &snapshot, Changes: rawJSON(changes), Checks: rawJSON(checks),
		WorkflowComplete: workflowComplete})
	// An improvement request's scope is the files an improvement may change: a build outside it is built again,
	// as one whose checks failed, since no person reviews an improvement's scope.
	var forbidden []string
	var enforced factoryloopdomain.ChangeEnforcement
	if run.value.Improvement != nil {
		forbidden, enforced = factoryloopdomain.ImprovementChanges(snapshot, changeValues, run.value.Profile.Checks, profiledomain.ParseDefinition)
		// A point whose cause recurred after a guidance fix is built again until a check enforces it.
		forbidden = append(forbidden, factoryloopdomain.UnenforcedPoints(run.value.Improvement.Points, enforced)...)
	}
	verification.Reasons = append(verification.Reasons, forbidden...)
	// A stalled build becomes the next build's start point, so it is judged by the scope conditions its changes
	// decide on their own, as an interrupted round is. Only what the stall left unestablished (no completed
	// workflow) does not take it out of the scope.
	outside := run.value.Benchmark == nil && run.value.Improvement == nil &&
		(jsjson.Truthy(member(candidate, "scopeChanged")) || verification.Verdict == cstore.BusinessVerificationVerdictViolated ||
			slices.ContainsFunc(changeValues, func(change cstore.FileChange) bool {
				return domain.IsProtectedPath(change.Path) && len(run.value.DecisionIDS) == 0
			}) || (stalled == "" && checksPassed && !workflowComplete))
	// A build that changes the behavior of code leaves a test of it in the repository; a change of documentation
	// alone executes nothing a test could hold. An improvement is judged by its comparison instead.
	untested := complete && !outside && run.value.Improvement == nil && domain.RequiresNewTest(scopeOf(analysis), &snapshot, changeValues)
	if untested {
		verification.Reasons = append(verification.Reasons, runsdomain.MissingTestReason)
	}
	built := complete && !untested && len(forbidden) == 0
	// A build without changes has nothing to evaluate; one with changes is evaluated before it can pass.
	passed := built && len(changeValues) == 0
	evaluating := built && len(changeValues) > 0
	// Captured preview screens are kept as their own records; the run carries what was captured, per route.
	screens := []any{}
	round := float64(len(run.value.Attempts) + 1)
	for _, capture := range captures[:min(len(captures), screensMax)] {
		var screenID any
		if field(capture, "status") == "captured" && jsjson.Truthy(field(capture, "png")) && jsjson.Truthy(field(capture, "digest")) {
			screen := js.PrefixUTF16(platform.Hash(jsjson.Obj("screen", run.value.ID, "round", round, "side", field(capture, "side"),
				"route", field(capture, "route"))), 36)
			screenID = screen
			existing, err := getEntry[cstore.Screen](ctx, c, "screens", screen)
			if err != nil {
				return err
			}
			expected := int64(0)
			if existing != nil {
				expected = int64(existing.value.Revision)
			}
			entity, err := c.Entity(run.value.ProjectID, screen)
			if err != nil {
				return err
			}
			if _, err := c.Store.Put(ctx, "screens", jsjson.MustStringify(entity.Object().Set("runId", run.value.ID).Set("round", round).
				Set("route", field(capture, "route")).Set("side", field(capture, "side")).Set("digest", field(capture, "digest")).
				Set("png", field(capture, "png"))), expected); err != nil {
				return err
			}
		}
		status, reason := any("captured"), any(nil)
		if screenID == nil {
			text := screenFailedReason
			if reported := field(capture, "reason"); !nullish(reported) {
				text = textOf(reported)
			}
			status, reason = "failed", js.PrefixUTF16(text, 200)
		}
		screens = append(screens, jsjson.Obj("screenId", screenID, "route", field(capture, "route"), "side", field(capture, "side"),
			"status", status, "reason", reason))
	}
	activeMS, rounds, err := r.usage(ctx, run.value)
	if err != nil {
		return err
	}
	limits := budget.RunBudget(run.value).Limits
	// A build outside an improvement's allowed files is kept on its round only: the request's progress stays the
	// last accepted build, so nothing outside the allowed files is ever built on or published.
	var checkpoint *cstore.RunCheckpoint
	if stored, ok := run.value.Checkpoint.Get(); ok {
		checkpoint = &stored
	}
	advances := !outside && len(forbidden) == 0
	progress := runsdomain.RoundProgress(checkpoint, changeValues, rounds, advances)
	verified := verificationRecord(verification, items(checks), nil)
	start := jsjson.Obj("round", orNumber(progress.Start.Round), "digest", progress.Start.Digest)
	attempt := jsjson.Obj("round", rounds, "checks", checks, "summary", member(candidate, "summary"),
		"workflowObservations", member(common, "workflowObservations"), "businessVerification", verified)
	if stalled != "" {
		attempt.Set("stalled", true).Set("stalledProcess", stalled)
	}
	attempt.Set("start", start).Set("roundPaths", stringList(progress.RoundPaths))
	if jsjson.Truthy(workspace) {
		attempt.Set("workspace", workspace)
	}
	if workID != "" {
		attempt.Set("workId", workID)
	}
	if plans := run.value.Plans; len(plans) > 0 {
		attempt.Set("planRevision", plans[len(plans)-1].Revision)
	}
	// Changes outside the approved scope stay reviewable after a later round replaces the run's changes.
	if outside || len(forbidden) > 0 {
		attempt.Set("changes", changes)
	}
	// The workspace hooks the trusted runner executed for this round, with redacted, truncated output.
	if len(reportedHooks) > 0 {
		attempt.Set("hooks", HookRecords(reportedHooks))
	}
	// An evaluation needs no round of its own, only active time; another build needs both.
	allowed := !passed && !outside && activeMS < limits.ActiveMS && (evaluating || rounds < limits.Rounds)
	attempts := append(slices.Clone(items(member(run.object, "attempts"))), attempt)
	// A build that failed as the rounds just before it did is not built again: another round would repeat it.
	repeated := allowed && !built && domain.RepeatsFailure(attempts)
	retry := allowed && !repeated
	written := common.Clone()
	if !retry {
		budget.EndedActiveTime(written, run.value, now)
	}
	if len(forbidden) > 0 {
		written.Set("changes", member(run.object, "changes"))
	} else {
		written.Set("changes", changes)
	}
	var checkpointValue any
	if advances {
		checkpointValue = jsjson.Obj("round", rounds, "digest", progress.Checkpoint.Digest, "changes", changes)
	} else {
		checkpointValue = orNull(member(run.object, "checkpoint"))
	}
	written.Set("checkpoint", checkpointValue).Set("checks", checks).Set("businessVerification", verified)
	if len(captures) > 0 {
		written.Set("screens", screens)
	}
	// A UI test report showed an earlier build: the new one has none until its own evaluation reports it.
	written.Delete("uiTestReport")
	// A new attempt rendered its instructions; an earlier template error is no longer the run's.
	written.Set("attempts", attempts).Set("templateError", nil)
	// What an improvement's build weakens, or only a person can judge, against its base; and the definition the
	// request started from, which is never held as its change.
	if improvement, ok := member(run.object, "improvement").(*jsjson.Object); ok && run.value.Improvement != nil {
		weakening := factoryloopdomain.BatchWeakening(snapshot, changeValues, run.value.Profile.Checks, profiledomain.ParseDefinition)
		base := member(improvement, "baseDefinition")
		if _, absent := base.(jsjson.Undefined); absent {
			base = nil
			for _, file := range snapshot.Files {
				if file.Path == domain.FactoryPath {
					base = file.Digest
					break
				}
			}
		}
		// Each point is enforced as this build's changes show: a point records the kind once it reads otherwise.
		// The batch answers for the checks the changes enforce, none when it lists none.
		points := []any{}
		for i, item := range items(member(improvement, "points")) {
			point, ok := item.(*jsjson.Object)
			if ok && i < len(run.value.Improvement.Points) {
				recorded := run.value.Improvement.Points[i]
				if kind := factoryloopdomain.EnforcedPoint(recorded, enforced); kind != factoryloopdomain.EnforcementOf(recorded) {
					item = point.Clone().Set("enforcement", string(kind))
				}
			}
			points = append(points, item)
		}
		next := improvement.Clone().Set("weakening", stringList(weakening.Weakening)).
			Set("unconfirmed", stringList(weakening.Unconfirmed)).Set("baseDefinition", base).Set("points", points)
		if checks := enforced.Checks(); len(checks) > 0 {
			next.Set("enforcingChecks", stringList(checks))
		} else {
			next.Delete("enforcingChecks")
		}
		written.Set("improvement", next)
	}
	// The phase the run's next execution works: its evaluation, or another build when it is resumed.
	phase := cstore.Building
	if retry && evaluating {
		phase = cstore.RunPhaseEvaluating
	}
	status, stage := cstore.RunStatusFailed, "checks_failed"
	switch {
	case outside:
		status, stage = cstore.AwaitingUser, "scope_review"
	case passed:
		status, stage = cstore.RunStatusCompleted, "checks_passed"
	case retry && evaluating:
		status, stage = cstore.RunStatusRunning, "evaluating"
	case retry:
		status, stage = cstore.RunStatusRunning, "repairing"
	}
	var reason any
	switch {
	case outside:
		reason = ScopeReview
	case passed || evaluating:
		reason = nil
	case repeated:
		reason = runsdomain.RepeatedFailureReason
	case stalled != "":
		reason = domain.StallReason(stalled, runStallLimit(run.value), true)
	case untested:
		reason = runsdomain.MissingTestReason
	case len(forbidden) > 0:
		reason = joinedReasons(forbidden)
	default:
		reason = checksFailedReason
	}
	written.Set("phase", string(phase)).Set("status", string(status)).Set("stage", stage).Set("reason", reason)
	if _, err := c.Store.Put(ctx, "runs", jsjson.MustStringify(written), int64(run.value.Revision)); err != nil {
		return err
	}
	if outside && request != nil {
		if _, err := c.Store.Put(ctx, "requests", jsjson.MustStringify(request.object.Clone().Set("state", string(cstore.NeedsDecision)).
			Set("updatedAt", c.Now())), int64(request.value.Revision)); err != nil {
			return err
		}
	}
	return c.Store.Audit(ctx, run.value.ProjectID, actor.ID, "run.round_recorded", id, c.Now())
}

// joinedReasons are reasons in one text, separated by a space.
func joinedReasons(reasons []string) string {
	text := ""
	for i, reason := range reasons {
		if i > 0 {
			text += " "
		}
		text += reason
	}
	return text
}
