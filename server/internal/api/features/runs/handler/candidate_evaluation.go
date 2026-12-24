package runshandler

import (
	"context"
	"slices"
	"strings"

	reviewdomain "github.com/haandol/milo/server/internal/api/features/review/domain"
	runsdomain "github.com/haandol/milo/server/internal/api/features/runs/domain"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/budget"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The texts an evaluation result records on a run.
const (
	unboundEvaluation      = "같은 변경과 계획으로 실행한 평가 근거"
	unjudgedReplanFeedback = "평가가 판단을 남기지 않았고 실행 근거가 없는 시나리오가 있습니다. 시나리오를 실행할 시험 방법을 다시 찾습니다."
	unjudgedFeedback       = "평가가 판단을 남기지 않았습니다. 확정한 실패 근거로 구현을 고칩니다."
	evaluationFailedReason = "평가가 통과하지 않았고 남은 한도가 없습니다."
)

// What follows an evaluation.
const (
	nextPass    = "pass"
	nextRebuild = "rebuild"
	nextReplan  = "replan"
	nextAccept  = "accept"
	nextReview  = "review"
)

// AcceptEvaluation records an evaluation phase of a change run (invalid_input for another run) against its
// latest plan (not_ready without one). Only the receipts of the fixed probes and the registered checks decide
// that the build passed; the evaluator's choice decides only what follows a result that did not pass. A failed
// scenario is built again, or planned again when the evaluator chose a re-plan and re-plans and a round are
// left; scenarios no plan could execute are planned again or accepted as unexecuted, which does not keep the
// change from passing. An evaluation that did not conclude (it stalled or gave no bound assessment) is followed
// by a build. A rebuild needs a round left and is not made when the build failed as the rounds just before it
// did; without one the run fails and its changes stay for a draft. A result whose other conditions keep it from
// passing although its scenarios hold goes to scope review; a benchmark replay, which no person reviews, is
// built again instead.
//
// The first evaluation of a plan revision fixes its probes and its UI tests; probe output is redacted before it is
// stored, and whatever the evaluator's feedback quotes of the probes is withheld (see domain.WithoutProbeText). The
// evaluation's UI test report, of its plan revision, is kept as review evidence (see recordUITestReport) and never
// reaches the verification, what follows or the round's attempts. The result is JSON as the caller parsed it.
func (r *CandidateResults) AcceptEvaluation(ctx context.Context, id string, result *jsjson.Object, snapshot rt.RuntimeSnapshot) error {
	c := r.ctx
	return c.Store.Atomic(ctx, func(ctx context.Context) error {
		run, err := requireEntry[cstore.RunsClass](ctx, c, "runs", id)
		if err != nil {
			return err
		}
		if err := check(run.value.Kind == cstore.RunKindChange, domain.InvalidInput); err != nil {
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
		plans := items(member(run.object, "plans"))
		if err := check(len(plans) > 0, domain.NotReady); err != nil {
			return err
		}
		plan := plans[len(plans)-1]
		revision, _ := field(plan, "revision").(float64)
		profile := member(run.object, "profile")
		workflowComplete := !jsjson.Truthy(field(profile, "workflow"))
		if !workflowComplete {
			observations := member(run.object, "workflowObservations")
			if nullish(observations) {
				observations = []any{}
			}
			workflowComplete = workflowCompleted(profile, string(run.value.Kind), observations)
		}
		// Probe output is untrusted repository output: it is redacted before it is stored or shown to anyone.
		redact := func(outcome any) (any, error) {
			output, err := c.Store.Redact(ctx, run.value.ProjectID, textOf(field(outcome, "output")))
			if err != nil {
				return nil, err
			}
			return outcome.(*jsjson.Object).Clone().Set("output", output), nil
		}
		returned := member(result, "businessAssessment")
		// The first evaluation of the plan revision fixes its probes, also when its judge then stalled; later
		// ones are judged by the same.
		written := []any{}
		if field(returned, "planRevision") == revision {
			written = items(field(returned, "probes"))
		}
		probes := written
		if fixed := items(member(run.object, "evaluationProbes")); len(fixed) > 0 {
			probes = fixed
		}
		// UI tests are fixed with the probes, by the first evaluation of the plan revision, also when its judge then
		// stalled: the runner runs a revision's fixed UI tests only with its fixed probes, so an evaluation that
		// fixed no probe fixes no UI test either, and the next one's writer writes both anew. A UI test report is
		// review evidence only: nothing below the record of it reads it.
		uiReport, _ := member(result, "uiReport").(*jsjson.Object)
		if uiReport != nil && field(uiReport, "planRevision") != revision {
			uiReport = nil
		}
		uiTests := []any{}
		if uiReport != nil {
			uiTests = items(field(uiReport, "tests"))
		}
		if fixed := items(member(run.object, "evaluationUiTests")); len(fixed) > 0 {
			uiTests = fixed
		}
		if len(probes) == 0 {
			uiTests = nil
		}
		stalled := jsjson.Truthy(member(result, "stalled"))
		var assessment any
		if !stalled && jsjson.Truthy(returned) {
			receipts := []any{}
			for _, receipt := range items(field(returned, "receipts")) {
				base, err := redact(field(receipt, "base"))
				if err != nil {
					return err
				}
				candidate, err := redact(field(receipt, "candidate"))
				if err != nil {
					return err
				}
				receipts = append(receipts, receipt.(*jsjson.Object).Clone().Set("base", base).Set("candidate", candidate))
			}
			judged := returned.(*jsjson.Object).Clone().Set("receipts", receipts)
			// The evaluator held the probes, and its feedback goes to the next build or plan, which never learn
			// the tests: whatever it quotes of them is withheld before the feedback is recorded anywhere.
			if verdict := field(returned, "verdict"); jsjson.Truthy(verdict) {
				held := probesOf(append(slices.Clone(probes), items(field(returned, "probes"))...))
				judged.Set("verdict", verdict.(*jsjson.Object).Clone().Set("feedback", domain.WithoutProbeText(textOf(field(verdict, "feedback")), held)))
			}
			assessment = judged
		}
		analysis := fixedAnalysis(run, request)
		verify := func(accepted bool) cstore.BusinessVerification {
			return reviewdomain.VerifyBusinessChange(reviewdomain.BusinessChange{Analysis: rawJSON(analysis), Profile: rawJSON(profile),
				Snapshot: &snapshot, Changes: rawJSON(member(run.object, "changes")), Checks: rawJSON(member(run.object, "checks")),
				WorkflowComplete: workflowComplete, Assessment: rawJSON(orUndefined(assessment)), Probes: rawJSON(probes),
				PlanRevision: &revision, Accepted: accepted})
		}
		strict := verify(false)
		bound := !slices.ContainsFunc(strict.Reasons, func(reason string) bool { return strings.HasPrefix(reason, unboundEvaluation) })
		failed := slices.ContainsFunc(strict.Scenarios, func(scenario cstore.BusinessVerificationScenario) bool {
			return scenario.Status == cstore.BenchmarkArmResultStatusFailed
		})
		unproven := slices.ContainsFunc(strict.Scenarios, func(scenario cstore.BusinessVerificationScenario) bool {
			return scenario.Status == cstore.BenchmarkArmResultStatusUnknown
		})
		canReplan := false
		if run.value.Benchmark == nil {
			used, err := r.ReplansUsed(ctx, run.value, planAttemptsOf(run.value))
			if err != nil {
				return err
			}
			canReplan = used < domain.ReplanLimit
		}
		chosen := field(assessment, "verdict")
		chose := func(next string) bool { return field(chosen, "next") == next }
		activeMS, rounds, err := r.usage(ctx, run.value)
		if err != nil {
			return err
		}
		limits := budget.RunBudget(run.value).Limits
		// A plan or a build after this evaluation needs a round to build in and active time.
		roundsLeft := rounds < limits.Rounds && activeMS < limits.ActiveMS
		replan := canReplan && roundsLeft
		var next string
		switch {
		case assessment == nil || !bound:
			next = nextRebuild
		case strict.Verdict == cstore.BusinessVerificationVerdictPassed:
			next = nextPass
		case strict.Verdict == cstore.BusinessVerificationVerdictViolated:
			next = nextReview
		case failed:
			next = nextRebuild
			if chose(nextReplan) && replan {
				next = nextReplan
			}
		// Only an explicit acceptance takes unexecuted scenarios early; otherwise a plan that can execute them is
		// sought while re-plans and rounds are left.
		case unproven:
			next = nextAccept
			if !chose(nextAccept) && replan {
				next = nextReplan
			}
		default:
			next = nextReview
		}
		verification := strict
		accepted := false
		if next == nextAccept {
			verification = verify(true)
			accepted = verification.Verdict == cstore.BusinessVerificationVerdictPassed
			next = nextReview
			if accepted {
				next = nextPass
			}
		}
		// A benchmark replay implements no request, so nothing of it waits for a person's scope review: it is
		// built again within its allowance, as a failed result would be.
		if run.value.Benchmark != nil && next == nextReview {
			next = nextRebuild
		}
		replanning := next == nextReplan
		verified := verificationRecord(verification, items(member(run.object, "checks")), assessment)
		attempts := items(member(run.object, "attempts"))
		// The evaluation's own preparation, the installation of the declared language tools its probes ran with,
		// joins the build's record on the round it judged.
		prepared, err := roundHooks(ctx, c, run.value.ProjectID, member(result, "hooks"))
		if err != nil {
			return err
		}
		var judged *jsjson.Object
		if len(attempts) > 0 {
			judged = attempts[len(attempts)-1].(*jsjson.Object).Clone().Set("businessVerification", verified)
			if len(prepared) > 0 {
				judged.Set("hooks", append(slices.Clone(items(member(judged, "hooks"))), HookRecords(prepared)...))
			}
			if stalled {
				judged.Set("stalled", true).Set("stalledProcess", "evaluating")
			}
		}
		// A build whose evaluation failed as the rounds just before it did is not built again; a new plan may still
		// change how it is evaluated.
		rebuildable := next == nextRebuild && roundsLeft
		judgedAttempts := attempts
		if judged != nil {
			judgedAttempts = append(slices.Clone(attempts[:len(attempts)-1]), judged)
		}
		repeated := rebuildable && judged != nil && domain.RepeatsFailure(judgedAttempts)
		rebuilding := rebuildable && !repeated
		continuing := replanning || rebuilding
		// Without a choice of the evaluator, the run records the control service's own reason for what follows.
		verdict := chosen
		if !jsjson.Truthy(chosen) {
			followed, feedback := nextRebuild, unjudgedFeedback
			if replanning {
				followed, feedback = nextReplan, unjudgedReplanFeedback
			}
			if stalled {
				feedback = domain.StallReason(textOf(member(result, "stalledProcess")), runStallLimit(run.value), true)
			}
			verdict = jsjson.Obj("next", followed, "feedback", feedback)
		}
		now := float64(c.Now())
		recorded := run.object.Clone().Set("model", member(result, "model")).Set("toolVersion", member(result, "toolVersion")).
			Set("usage", roundUsage(run, result)).Set("rateLimits", latestRateLimits(run, member(result, "rateLimits")))
		if !continuing {
			budget.EndedActiveTime(recorded, run.value, now)
		}
		recorded.Set("businessVerification", verified)
		if len(probes) > 0 {
			recorded.Set("evaluationProbes", probes)
		}
		if len(uiTests) > 0 {
			recorded.Set("evaluationUiTests", uiTests)
		}
		recorded.Set("attempts", judgedAttempts)
		// The run shows the UI test report of its latest evaluation only, with the round it judged; an evaluation
		// without one leaves the run none, so no earlier report is read as this evaluation's.
		if uiReport != nil && judged != nil {
			round, _ := field(judged, "round").(float64)
			summary, err := r.recordUITestReport(ctx, run, round, revision, uiReport)
			if err != nil {
				return err
			}
			recorded.Set("uiTestReport", summary)
		} else {
			recorded.Delete("uiTestReport")
		}
		consumed(recorded, run.value, textOf(member(result, "workId")))
		// A passing evaluation leaves nothing for a next phase unless the evaluator still said something.
		var evaluation any
		if next != nextPass || jsjson.Truthy(chosen) {
			followed := "stop"
			switch {
			case accepted:
				followed = nextAccept
			case next == nextPass:
				followed = nextPass
			case replanning:
				followed = nextReplan
			case rebuilding:
				followed = nextRebuild
			}
			evaluation = jsjson.Obj("round", rounds, "planRevision", revision, "verdict", verdict, "followed", followed)
		}
		// The phase the next execution works, also when a person resumes the run later: a re-plan plans, anything
		// else builds from the checkpoint.
		phase := cstore.Building
		if replanning {
			phase = cstore.RunPhasePlanning
		}
		status, stage := cstore.RunStatusFailed, "checks_failed"
		switch {
		case next == nextPass:
			status, stage = cstore.RunStatusCompleted, "checks_passed"
		case next == nextReview:
			status, stage = cstore.AwaitingUser, "scope_review"
		case replanning:
			status, stage = cstore.RunStatusRunning, "replanning"
		case rebuilding:
			status, stage = cstore.RunStatusRunning, "repairing"
		}
		var reason any
		switch {
		case next == nextPass || continuing:
		case next == nextReview:
			reason = ScopeReview
		case repeated:
			reason = runsdomain.RepeatedFailureReason
		case stalled:
			reason = domain.StallReason(textOf(member(result, "stalledProcess")), runStallLimit(run.value), true)
		default:
			reason = evaluationFailedReason
		}
		recorded.Set("evaluation", evaluation).Set("phase", string(phase)).Set("status", string(status)).Set("stage", stage).
			Set("reason", reason).Set("updatedAt", now)
		if _, err := c.Store.Put(ctx, "runs", jsjson.MustStringify(recorded), int64(run.value.Revision)); err != nil {
			return err
		}
		if next == nextReview && request != nil {
			if _, err := c.Store.Put(ctx, "requests", jsjson.MustStringify(request.object.Clone().Set("state", string(cstore.NeedsDecision)).
				Set("updatedAt", c.Now())), int64(request.value.Revision)); err != nil {
				return err
			}
		}
		return c.Store.Audit(ctx, run.value.ProjectID, actor.ID, "run.evaluation_recorded", id, c.Now())
	})
}

// orUndefined is a value with nil as absent.
func orUndefined(value any) any {
	if value == nil {
		return jsjson.Undefined{}
	}
	return value
}
