package factoryloophandler

import (
	"context"
	"encoding/json"
	"errors"
	"math"
	"slices"
	"strings"

	factoryloopdomain "github.com/haandol/milo/server/internal/api/features/factory-loop/domain"
	profilehandler "github.com/haandol/milo/server/internal/api/features/profile/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/budget"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// replayRounds is how often each replay may repair, as a request's change would; the whole comparison shares
// one time allowance.
const replayRounds = 3

// The reasons and problems people read about a comparison.
const (
	budgetSpentReason       = "비교 한도가 소진되어 남은 사례는 미확인입니다."
	mixedVersionsReason     = "두 쪽 재실행의 모델·도구 버전이 다른 사례가 있어 그 사례는 미확인입니다."
	noBatchProblem          = "개선 묶음 PR 없이 만든 후보는 활성화할 수 없습니다."
	endedBatchProblem       = "끝난 개선 묶음의 후보는 활성화할 수 없습니다."
	noComparisonProblem     = "벤치마크 비교가 없습니다."
	runningProblem          = "벤치마크 비교가 진행 중입니다."
	unsettledProblem        = "결과가 불명확한 개선 묶음 게시가 있어 활성화할 수 없습니다. 다음 조회나 관리자의 결과 확정으로 그 게시를 정리하거나, 번들을 거절하고 묶음을 끝내야 합니다."
	unfinishedProblem       = "벤치마크 비교를 마치지 못했습니다."
	otherCurrentProblem     = "비교한 현재 프로파일이 지금의 활성 프로파일이 아닙니다."
	otherCasesProblem       = "비교한 사례가 개선 묶음이 고정한 사례와 다릅니다."
	regressionsProblem      = "회귀 사례가 있습니다: "
	weakeningProblem        = "약화 변경이 있습니다: "
	unconfirmedProblem      = "효과 미확인 표시를 확인해야 활성화할 수 있습니다."
	unmergedProblem         = "개선 묶음 PR이 아직 병합되지 않았습니다."
	otherDefinitionProblem  = "병합한 정의가 비교한 개정과 다릅니다. 다시 비교해야 합니다."
	removedCheckWeakening   = "등록 검사 제거·변경: "
	removedRequiredCIReason = "필수 외부 CI 제거: "
)

// Benchmarks are the comparisons of an improvement batch's profile candidate with the active profile. The case
// set is the probes the grouped requests fixed plus the kept evaluation cases the batch fixed when its
// improvement run started, and the allowance is the batch's own; neither is anyone's input, and a comparison's
// set and digest never change once it started. Each case is replayed once under each profile from the same
// source version and inputs and scored by the same fixed probe and the active profile's registered checks; a
// case whose two replays ran on different model or tool versions is not scored. Replays never publish and start
// only while no request work of the project is queued or running. Activation reads only the comparison the
// batch started and needs no regression and no weakening; the effect is shown.
type Benchmarks struct {
	ctx *platform.Context
	// OnFinished continues what waits on a comparison once it ended, such as an improvement batch's draft
	// decision; its failure is left for the next control pass, which looks at the finished comparison again.
	OnFinished func(ctx context.Context, benchmark *cstore.Benchmark) error
}

// NewBenchmarks returns the benchmark comparisons of the context.
func NewBenchmarks(c *platform.Context) *Benchmarks { return &Benchmarks{ctx: c} }

// StartOptions are how a comparison starts: Reuse names an earlier comparison whose current arm stands for
// this one when it compared the same cases under the same active profile; RemainingMS, when set, is what the
// improvement request has left of its allowance.
type StartOptions struct {
	Reuse       *string
	RemainingMS *float64
}

func fail(code domain.Code) error { return domain.NewError(code) }

func invariant(condition bool, code domain.Code) error {
	if condition {
		return nil
	}
	return fail(code)
}

// objects are the JSON objects of an array member.
func objects(value any) []*jsjson.Object {
	items, _ := value.([]any)
	out := make([]*jsjson.Object, 0, len(items))
	for _, item := range items {
		if object, ok := item.(*jsjson.Object); ok {
			out = append(out, object)
		}
	}
	return out
}

func orNull(value any) any {
	if isUndefined(value) {
		return nil
	}
	return value
}

func profileTarget(evolution *cstore.Evolution) (int, bool) {
	for i, target := range evolution.Targets {
		if target.Kind == cstore.EvolutionTargetKindProfile {
			return i, true
		}
	}
	return 0, false
}

// Start starts the comparison of an improvement batch's bundle evolutionID, or finds the one already started,
// and answers it as stored: its cases are the grouped requests' fixed probes and the kept cases the batch fixed
// when its improvement run started, and its allowance is the batch's active-time allowance. Neither is an
// input, so a comparison can never be started again with cases left out or an allowance chosen after its
// results were seen. A batch that ended is never compared (not_ready). The comparison also keeps each case's
// request as it reads it then (its ticket and times, outside the case set and its digest), which every round of
// both arms renders from.
func (b *Benchmarks) Start(ctx context.Context, actor *cstore.User, projectID, evolutionID string, options StartOptions) (json.RawMessage, error) {
	c := b.ctx
	project, err := c.Project(ctx, actor.ID, projectID, cstore.Admin)
	if err != nil {
		return nil, err
	}
	if err := c.Active(project); err != nil {
		return nil, err
	}
	evolutionRaw, err := c.Store.Require(ctx, "evolutions", evolutionID)
	if err != nil {
		return nil, err
	}
	evolution, err := entryOf[cstore.Evolution]("evolutions", evolutionRaw)
	if err != nil {
		return nil, err
	}
	if err := invariant(evolution.Value.ProjectID == projectID && evolution.Value.Status == cstore.EvolutionStatusProposed, domain.NotFound); err != nil {
		return nil, err
	}
	review, err := required[cstore.Review](ctx, c.Store, "reviews", evolution.Value.ReviewID)
	if err != nil {
		return nil, err
	}
	if err := invariant(review.Kind == cstore.Pattern && review.Evidence.Pattern != nil, domain.NotReady); err != nil {
		return nil, err
	}
	// Only an improvement batch's bundle is compared: the definition of its pull request head. A batch that
	// ended is compared no more.
	batch, err := ImprovementBatchOf(ctx, c, projectID, evolutionID)
	if err != nil {
		return nil, err
	}
	if err := invariant(batch != nil && batch.Improvement.Ended == nil, domain.NotReady); err != nil {
		return nil, err
	}
	index, ok := profileTarget(evolution.Value)
	if err := invariant(ok, domain.NotReady); err != nil {
		return nil, err
	}
	target := evolution.Value.Targets[index]
	targetObject := objects(member(evolution.Object, "targets"))[index]
	candidateRaw, err := c.Store.Require(ctx, "profiles", target.ID)
	if err != nil {
		return nil, err
	}
	candidate, err := entryOf[cstore.Profile]("profiles", candidateRaw)
	if err != nil {
		return nil, err
	}
	if err := invariant(candidate.Value.Revision == target.Revision, domain.Conflict); err != nil {
		return nil, err
	}
	current, err := required[cstore.Profile](ctx, c.Store, "profiles", project.ProfileID)
	if err != nil {
		return nil, err
	}
	cases := []*jsjson.Object{}
	type caseRef struct{ key, requestID string }
	refs := []caseRef{}
	// The probes the grouped requests fixed show whether the candidate repairs what made the pattern; each such
	// case carries the causes its request is evidence of.
	requests := map[string][]cstore.Cause{}
	for _, finding := range review.Evidence.Pattern.Findings {
		if !slices.Contains(requests[finding.RequestID], finding.Cause) {
			requests[finding.RequestID] = append(requests[finding.RequestID], finding.Cause)
		}
	}
	// The grouped requests' work as the improvement request fixed it when it was made: work of those requests
	// that ended later adds no case, so every comparison of the request replays the same set.
	origin := batch.Improvement.OriginRunIDS
	runs, err := entries[cstore.RunsClass](ctx, c.Store, "runs", &projectID)
	if err != nil {
		return nil, err
	}
	for _, run := range runs {
		value := run.Value
		causes, grouped := requests[textOf(value.RequestID)]
		if value.Kind != cstore.RunKindChange || value.Benchmark != nil || textOf(value.RequestID) == "" || !grouped {
			continue
		}
		if origin != nil && !slices.Contains(origin, value.ID) {
			continue
		}
		var scenarios []*jsjson.Object
		if analysis, ok := run.Object.Object("analysisSnapshot"); ok {
			if scope, ok := analysis.Object("workScope"); ok {
				scenarios = objects(member(scope, "scenarios"))
			}
		}
		for _, probe := range objects(member(run.Object, "evaluationProbes")) {
			var scenario *jsjson.Object
			for _, item := range scenarios {
				if member(item, "id") == member(probe, "scenarioId") {
					scenario = item
					break
				}
			}
			if scenario == nil {
				continue
			}
			sorted := make([]string, len(causes))
			for i, cause := range causes {
				sorted[i] = string(cause)
			}
			js.SortUTF16(sorted)
			key := platform.Hash(jsjson.Obj("origin", value.ID, "scenario", member(scenario, "id")))
			cases = append(cases, jsjson.Obj("key", key, "origin", true, "causes", stringList(sorted), "evaluationCaseId", nil,
				"requestId", *value.RequestID, "runId", value.ID, "scenario", scenario, "probe", probe, "sourceSha", value.SourceSHA))
			refs = append(refs, caseRef{key, *value.RequestID})
		}
	}
	// Exactly the kept cases the batch fixed, also one archived since: archiving leaves a later batch's set.
	seen := map[string]bool{}
	for _, id := range batch.Improvement.CaseIDS {
		if seen[id] {
			continue
		}
		seen[id] = true
		raw, err := c.Store.Require(ctx, "evaluationCases", id)
		if err != nil {
			return nil, err
		}
		kept, err := entryOf[cstore.EvaluationCase]("evaluationCases", raw)
		if err != nil {
			return nil, err
		}
		if err := invariant(kept.Value.ProjectID == projectID, domain.InvalidInput); err != nil {
			return nil, err
		}
		cases = append(cases, jsjson.Obj("key", kept.Value.ID, "origin", false, "evaluationCaseId", kept.Value.ID,
			"requestId", kept.Value.RequestID, "runId", kept.Value.RunID, "scenario", member(kept.Object, "scenario"),
			"probe", member(kept.Object, "probe"), "sourceSha", kept.Value.SourceSHA))
		refs = append(refs, caseRef{kept.Value.ID, kept.Value.RequestID})
	}
	if err := invariant(len(cases) > 0, domain.NotReady); err != nil {
		return nil, err
	}
	caseList := make([]any, len(cases))
	for i, item := range cases {
		caseList[i] = item
	}
	casesDigest := platform.Hash(caseList)
	id := platform.Hash(jsjson.Obj("benchmark", evolutionID, "candidate", targetObject,
		"current", []any{current.ID, current.Revision}, "casesDigest", casesDigest))
	var saved json.RawMessage
	err = c.Write(ctx, actor.ID, projectID, "benchmark.started", id, func(ctx context.Context) error {
		if _, err := c.Project(ctx, actor.ID, projectID, cstore.Admin); err != nil {
			return err
		}
		existing, err := c.Store.Get(ctx, "benchmarks", id)
		if err != nil {
			return err
		}
		if existing != nil {
			saved = existing
			return nil
		}
		// An earlier comparison of the same request under the same active profile already replayed the current
		// arm: its results stand for this one, so a rebuild replays only the candidate.
		var reusable *jsjson.Object
		if options.Reuse != nil && *options.Reuse != "" {
			raw, err := c.Store.Get(ctx, "benchmarks", *options.Reuse)
			if err != nil {
				return err
			}
			if raw != nil {
				earlier, err := entryOf[cstore.Benchmark]("benchmarks", raw)
				if err != nil {
					return err
				}
				if earlier.Value.Current.ProfileID == current.ID && earlier.Value.Current.Revision == current.Revision &&
					earlier.Value.CasesDigest == casesDigest {
					reusable = earlier.Object
				}
			}
		}
		// Each case's ticket and request times are read once, now, so both arms render the same request.
		caseRequests := jsjson.NewObject()
		for _, ref := range refs {
			raw, err := c.Store.Require(ctx, "requests", ref.requestID)
			if err != nil {
				return err
			}
			request, err := record(raw)
			if err != nil {
				return err
			}
			caseRequests.Set(ref.key, jsjson.Obj("ticket", orNull(member(request, "ticket")),
				"createdAt", member(request, "createdAt"), "updatedAt", member(request, "updatedAt")))
		}
		results := make([]any, len(refs))
		for i, ref := range refs {
			var reused any
			if reusable != nil {
				for _, row := range objects(member(reusable, "results")) {
					if member(row, "key") == ref.key {
						reused = orNull(member(row, "current"))
						break
					}
				}
			}
			results[i] = jsjson.Obj("key", ref.key, "current", reused, "candidate", nil)
		}
		// The comparison spends what the improvement request has left of its own allowance.
		activeMS := budget.RunBudget(batch).Limits.ActiveMS
		if options.RemainingMS != nil {
			activeMS = *options.RemainingMS
		}
		entity, err := c.Entity(projectID, id)
		if err != nil {
			return err
		}
		benchmark := entity.Object().Set("evolutionId", evolutionID).
			Set("current", jsjson.Obj("profileId", current.ID, "revision", current.Revision)).
			Set("candidate", jsjson.Obj("profileId", candidate.Value.ID, "revision", candidate.Value.Revision)).
			Set("cases", caseList).Set("casesDigest", casesDigest).Set("caseRequests", caseRequests).
			Set("budget", jsjson.Obj("id", id, "limits", jsjson.Obj("activeMs", activeMS, "rounds", float64(len(cases)*2*replayRounds)))).
			Set("status", "running").Set("reason", nil).Set("results", results).Set("regressions", []any{}).
			Set("improved", []any{}).
			// The definition's own weakening; what the request's repository changes weaken is read from its latest
			// build wherever the comparison is judged, so a rebuild that repaired it is not held by an earlier one.
			Set("weakening", stringList(weakening(current, candidate.Value))).
			Set("effect", nil).Set("startedBy", actor.ID)
		saved, err = c.Store.Put(ctx, "benchmarks", jsjson.MustStringify(benchmark), 0)
		return err
	})
	if err != nil {
		return nil, err
	}
	return saved, nil
}

// Advance starts the next replay of every running comparison of the project (every project for nil) when the
// project has no request work in flight.
func (b *Benchmarks) Advance(ctx context.Context, projectID *string) error {
	c := b.ctx
	benchmarks, err := listed[cstore.Benchmark](ctx, c.Store, "benchmarks", projectID)
	if err != nil {
		return err
	}
	for _, benchmark := range benchmarks {
		if benchmark.Status != cstore.BenchmarkStatusRunning {
			continue
		}
		admin, err := c.Administrator(ctx, benchmark.ProjectID)
		if err != nil {
			return err
		}
		if admin == nil {
			continue
		}
		project, err := required[cstore.Project](ctx, c.Store, "projects", benchmark.ProjectID)
		if err != nil {
			return err
		}
		if project.Status != cstore.ProjectStatusActive {
			continue
		}
		runs, err := listed[cstore.RunsClass](ctx, c.Store, "runs", &benchmark.ProjectID)
		if err != nil {
			return err
		}
		replays := []*cstore.RunsClass{}
		for _, run := range runs {
			if run.Benchmark != nil && run.Benchmark.ID == benchmark.ID {
				replays = append(replays, run)
			}
		}
		for _, replay := range replays {
			if err := b.Record(ctx, replay); err != nil {
				return err
			}
		}
		latestRaw, err := c.Store.Require(ctx, "benchmarks", benchmark.ID)
		if err != nil {
			return err
		}
		stored, err := entryOf[cstore.Benchmark]("benchmarks", latestRaw)
		if err != nil {
			return err
		}
		latest := stored.Value
		active := func(run *cstore.RunsClass) bool { return slices.Contains(factoryloopdomain.Active, run.Status) }
		if latest.Status != cstore.BenchmarkStatusRunning || slices.ContainsFunc(replays, active) {
			continue
		}
		spent := 0.0
		for _, run := range replays {
			spent += run.ActiveMS
		}
		if spent >= latest.Budget.Limits.ActiveMS {
			reason := budgetSpentReason
			if err := b.finish(ctx, latest.ID, cstore.BenchmarkStatusIncomplete, &reason); err != nil {
				return err
			}
			continue
		}
		var next *cstore.BenchmarkCase
		var nextObject *jsjson.Object
		var nextArm cstore.RunBenchmarkArm
	find:
		for i := range latest.Cases {
			item := &latest.Cases[i]
			for _, arm := range []cstore.RunBenchmarkArm{cstore.Current, cstore.RunBenchmarkArmCandidate} {
				var row *cstore.BenchmarkResult
				for j := range latest.Results {
					if latest.Results[j].Key == item.Key {
						row = &latest.Results[j]
						break
					}
				}
				if row != nil && armResult(row, arm) != nil {
					continue
				}
				if slices.ContainsFunc(replays, func(run *cstore.RunsClass) bool {
					return run.Benchmark.CaseKey == item.Key && run.Benchmark.Arm == arm
				}) {
					continue
				}
				next, nextObject, nextArm = item, objects(member(stored.Object, "cases"))[i], arm
				break find
			}
		}
		if next == nil {
			if err := b.finish(ctx, latest.ID, cstore.BenchmarkStatusCompleted, nil); err != nil {
				return err
			}
			continue
		}
		// Request work of the project goes first; a comparison waits until none is queued or running. The
		// improvement request waiting for this very comparison is no such work.
		if slices.ContainsFunc(runs, func(run *cstore.RunsClass) bool {
			waiting := run.Improvement != nil && textOf(run.Improvement.BenchmarkID) == latest.ID && run.Stage == "benchmark"
			return run.Benchmark == nil && active(run) && !waiting
		}) {
			continue
		}
		if err := b.replay(ctx, admin, latest, next, nextObject, nextArm, latest.Budget.Limits.ActiveMS-spent); err != nil {
			return err
		}
	}
	return nil
}

func armResult(row *cstore.BenchmarkResult, arm cstore.RunBenchmarkArm) *cstore.BenchmarkArmResult {
	if arm == cstore.Current {
		return row.Current
	}
	return row.Candidate
}

// convert reads a contract value as another contract type of the same JSON.
func convert[T any](value any) (T, error) {
	var out T
	data, err := json.Marshal(value)
	if err == nil {
		err = json.Unmarshal(data, &out)
	}
	return out, err
}

// Record records a replay's scored outcome. Both arms are scored alike: by the same fixed probe and by the
// registered checks of the active profile the comparison started with that the scenario names. A candidate
// that changed or dropped such a check proved nothing about it, so that case stays unknown.
func (b *Benchmarks) Record(ctx context.Context, run *cstore.RunsClass) error {
	c := b.ctx
	if run.Benchmark == nil || slices.Contains(factoryloopdomain.Active, run.Status) {
		return nil
	}
	id, arm, caseKey := run.Benchmark.ID, run.Benchmark.Arm, run.Benchmark.CaseKey
	return c.Store.Atomic(ctx, func(ctx context.Context) error {
		raw, err := c.Store.Get(ctx, "benchmarks", id)
		if err != nil || raw == nil {
			return err
		}
		benchmark, err := entryOf[cstore.Benchmark]("benchmarks", raw)
		if err != nil || benchmark.Value.Status != cstore.BenchmarkStatusRunning {
			return err
		}
		var item *cstore.BenchmarkCase
		for i := range benchmark.Value.Cases {
			if benchmark.Value.Cases[i].Key == caseKey {
				item = &benchmark.Value.Cases[i]
				break
			}
		}
		var row *cstore.BenchmarkResult
		for i := range benchmark.Value.Results {
			if benchmark.Value.Results[i].Key == caseKey {
				row = &benchmark.Value.Results[i]
				break
			}
		}
		if item == nil || row == nil || armResult(row, arm) != nil {
			return nil
		}
		var scenario *cstore.BusinessVerificationScenario
		if run.BusinessVerification != nil {
			for i := range run.BusinessVerification.Scenarios {
				if run.BusinessVerification.Scenarios[i].ID == item.Scenario.ID {
					scenario = &run.BusinessVerification.Scenarios[i]
					break
				}
			}
		}
		evidence := domain.ProbeNone
		if scenario != nil && scenario.Probe != nil {
			var behavior rt.TicketReviewScenarioBehavior
			if item.Scenario.Behavior != nil {
				behavior = rt.TicketReviewScenarioBehavior(*item.Scenario.Behavior)
			}
			receipt, err := convert[rt.ProbeReceipt](scenario.Probe)
			if err != nil {
				return err
			}
			evidence = domain.ProbeEvidence(behavior, &receipt)
		}
		profile, err := required[cstore.Profile](ctx, c.Store, "profiles", benchmark.Value.Current.ProfileID)
		if err != nil {
			return err
		}
		scoring := []domain.DevelopmentCheck{}
		for _, check := range profile.Checks {
			if slices.Contains(item.Scenario.CheckRefs, check.Name) {
				scoring = append(scoring, domain.DevelopmentCheck{Name: check.Name, Command: check.Command})
			}
		}
		var results []domain.CheckResult
		if scenario != nil {
			if results, err = convert[[]domain.CheckResult](scenario.Checks); err != nil {
				return err
			}
		}
		checked := len(item.Scenario.CheckRefs) > 0 && !slices.ContainsFunc(item.Scenario.CheckRefs, func(name string) bool {
			return !slices.ContainsFunc(scoring, func(check domain.DevelopmentCheck) bool { return check.Name == name })
		}) && domain.DevelopmentChecksPassed(scoring, results)
		status := cstore.BenchmarkArmResultStatusUnknown
		switch {
		case scenario != nil && scenario.Status == cstore.BenchmarkArmResultStatusPassed && evidence == domain.ProbeExecuted && checked:
			status = cstore.BenchmarkArmResultStatusPassed
		case scenario != nil && scenario.Status == cstore.BenchmarkArmResultStatusFailed || evidence == domain.ProbeFailed:
			status = cstore.BenchmarkArmResultStatusFailed
		}
		var tokens any
		if run.Usage != nil {
			tokens = run.Usage.InputTokens + run.Usage.OutputTokens
		}
		result := jsjson.Obj("status", string(status), "runId", run.ID, "rounds", float64(len(run.Attempts)),
			"activeMs", run.ActiveMS, "tokens", tokens)
		rows := objects(member(benchmark.Object, "results"))
		updated := make([]any, len(rows))
		for i, entry := range rows {
			if member(entry, "key") == caseKey {
				entry = entry.Clone().Set(string(arm), result)
			}
			updated[i] = entry
		}
		object := benchmark.Object.Clone().Set("results", updated).Set("updatedAt", c.Now())
		_, err = c.Store.Put(ctx, "benchmarks", jsjson.MustStringify(object), int64(benchmark.Value.Revision))
		return err
	})
}

// ComparisonOf is the comparison of exactly the evolution's profile candidate that its improvement batch
// started and names, nil when there is none. No other comparison record of the bundle, however recent, stands
// for it.
func (b *Benchmarks) ComparisonOf(ctx context.Context, evolutionID string) (*cstore.Benchmark, error) {
	c := b.ctx
	evolution, err := required[cstore.Evolution](ctx, c.Store, "evolutions", evolutionID)
	if err != nil {
		return nil, err
	}
	index, ok := profileTarget(evolution)
	if !ok {
		return nil, nil
	}
	target := evolution.Targets[index]
	batch, err := ImprovementBatchOf(ctx, c, evolution.ProjectID, evolutionID)
	if err != nil || batch == nil || textOf(batch.Improvement.BenchmarkID) == "" {
		return nil, err
	}
	benchmark, err := stored[cstore.Benchmark](ctx, c.Store, "benchmarks", *batch.Improvement.BenchmarkID)
	if err != nil || benchmark == nil {
		return nil, err
	}
	if benchmark.EvolutionID != evolutionID || benchmark.Candidate.ProfileID != target.ID || benchmark.Candidate.Revision != target.Revision {
		return nil, nil
	}
	return benchmark, nil
}

// ActivationProblems are why activating the evolution's profile candidate is refused; none when its comparison
// allows it. A publication of its batch whose outcome is still unclear refuses it until a read or an
// administrator's settlement clears that publication; rejecting the bundle instead lets the administrator end
// the batch with it.
func (b *Benchmarks) ActivationProblems(ctx context.Context, evolutionID string, acknowledged bool) ([]string, error) {
	c := b.ctx
	evolution, err := required[cstore.Evolution](ctx, c.Store, "evolutions", evolutionID)
	if err != nil {
		return nil, err
	}
	review, err := required[cstore.Review](ctx, c.Store, "reviews", evolution.ReviewID)
	if err != nil {
		return nil, err
	}
	index, ok := profileTarget(evolution)
	if review.Kind != cstore.Pattern || !ok {
		return []string{}, nil
	}
	target := evolution.Targets[index]
	batch, err := ImprovementBatchOf(ctx, c, evolution.ProjectID, evolutionID)
	if err != nil {
		return nil, err
	}
	if batch == nil {
		return []string{noBatchProblem}, nil
	}
	if batch.Improvement.Ended != nil {
		return []string{endedBatchProblem}, nil
	}
	benchmark, err := b.ComparisonOf(ctx, evolutionID)
	if err != nil {
		return nil, err
	}
	if benchmark == nil {
		return []string{noComparisonProblem}, nil
	}
	if benchmark.Status == cstore.BenchmarkStatusRunning {
		return []string{runningProblem}, nil
	}
	problems := []string{}
	unsettled, err := UnsettledPublications(ctx, c, batch)
	if err != nil {
		return nil, err
	}
	if len(unsettled) > 0 {
		problems = append(problems, unsettledProblem)
	}
	if benchmark.Status == cstore.BenchmarkStatusIncomplete {
		reason := unfinishedProblem
		if benchmark.Reason != nil {
			reason = *benchmark.Reason
		}
		problems = append(problems, reason)
	}
	project, err := required[cstore.Project](ctx, c.Store, "projects", evolution.ProjectID)
	if err != nil {
		return nil, err
	}
	current, err := required[cstore.Profile](ctx, c.Store, "profiles", project.ProfileID)
	if err != nil {
		return nil, err
	}
	if benchmark.Current.ProfileID != current.ID || benchmark.Current.Revision != current.Revision {
		problems = append(problems, otherCurrentProblem)
	}
	// The comparison holds exactly the kept cases the batch fixed, so no case was left out after results.
	kept := []any{}
	for _, item := range benchmark.Cases {
		if !item.Origin {
			if item.EvaluationCaseID == nil {
				kept = append(kept, nil)
			} else {
				kept = append(kept, *item.EvaluationCaseID)
			}
		}
	}
	if platform.Hash(sortedValues(kept)) != platform.Hash(sortedValues(stringList(batch.Improvement.CaseIDS))) {
		problems = append(problems, otherCasesProblem)
	}
	if len(benchmark.Regressions) > 0 {
		problems = append(problems, regressionsProblem+strings.Join(benchmark.Regressions, ", "))
	}
	weakened := append(append([]string{}, benchmark.Weakening...), batch.Improvement.Weakening...)
	if len(weakened) > 0 {
		problems = append(problems, weakeningProblem+strings.Join(weakened, ", "))
	}
	if benchmark.Effect != nil && *benchmark.Effect == cstore.BenchmarkEffectUnconfirmed && !acknowledged {
		problems = append(problems, unconfirmedProblem)
	}
	// An improvement batch's definition activates only once its pull request merged, and only when the default
	// branch now holds exactly the definition that was compared.
	pulls, err := listed[cstore.PullsClass](ctx, c.Store, "pulls", &evolution.ProjectID)
	if err != nil {
		return nil, err
	}
	var pull *cstore.PullsClass
	for _, item := range pulls {
		if item.RunID == batch.ID {
			pull = item
			break
		}
	}
	if pull == nil || pull.Remote.State != cstore.RemotePullStateMerged {
		problems = append(problems, unmergedProblem)
	} else {
		candidate, err := required[cstore.Profile](ctx, c.Store, "profiles", target.ID)
		if err != nil {
			return nil, err
		}
		observed, err := stored[cstore.FactoryDefinitionRecord](ctx, c.Store, "factoryDefinitions", profilehandler.FactoryDefinitionRecordID(evolution.ProjectID))
		if err != nil {
			return nil, err
		}
		source, sourced := candidate.Source.Get()
		// The text's own digest decides where both have it; the provider's digest of the same text differs by
		// provider.
		same := false
		if observed != nil {
			observedContent, _ := observed.ContentDigest.Get()
			switch {
			case observedContent != "" && sourced && textOf(source.ContentDigest) != "":
				same = observedContent == *source.ContentDigest
			case sourced:
				same = observed.Digest != nil && *observed.Digest == source.Digest
			default:
				same = observed.Digest == nil
			}
		}
		if !same {
			problems = append(problems, otherDefinitionProblem)
		}
	}
	return problems, nil
}

// sortedValues are the values sorted as JavaScript's default sort orders them: by their string's UTF-16 code
// units, undefined and null last as strings "null".
func sortedValues(values []any) []any {
	sorted := slices.Clone(values)
	key := func(value any) string {
		if value == nil {
			return "null"
		}
		return value.(string)
	}
	slices.SortStableFunc(sorted, func(a, b any) int { return js.CompareUTF16(key(a), key(b)) })
	return sorted
}

// finish ends a running comparison and judges it (see finished), then continues what waits on it.
func (b *Benchmarks) finish(ctx context.Context, id string, status cstore.BenchmarkStatus, reason *string) error {
	if err := b.finished(ctx, id, status, reason); err != nil {
		return err
	}
	benchmark, err := required[cstore.Benchmark](ctx, b.ctx.Store, "benchmarks", id)
	if err != nil {
		return err
	}
	if b.OnFinished != nil && benchmark.Status != cstore.BenchmarkStatusRunning {
		// The next control pass looks at the finished comparison again.
		_ = b.OnFinished(ctx, benchmark)
	}
	return nil
}

// finished ends a running comparison and judges it. A case whose two replays report different model or tool
// versions is no comparison of the profiles: both its arms stay unknown, it counts neither as a regression nor
// as an effect, and the comparison ends incomplete with that reason, so it does not allow activation.
func (b *Benchmarks) finished(ctx context.Context, id string, status cstore.BenchmarkStatus, reason *string) error {
	c := b.ctx
	return c.Store.Atomic(ctx, func(ctx context.Context) error {
		raw, err := c.Store.Require(ctx, "benchmarks", id)
		if err != nil {
			return err
		}
		benchmark, err := entryOf[cstore.Benchmark]("benchmarks", raw)
		if err != nil || benchmark.Value.Status != cstore.BenchmarkStatusRunning {
			return err
		}
		runs, err := listed[cstore.RunsClass](ctx, c.Store, "runs", &benchmark.Value.ProjectID)
		if err != nil {
			return err
		}
		replays := map[string]*cstore.RunsClass{}
		for _, run := range runs {
			if run.Benchmark != nil && run.Benchmark.ID == benchmark.Value.ID {
				replays[run.ID] = run
			}
		}
		differ := func(a, b *string) bool { return a != nil && b != nil && *a != *b }
		replayOf := func(result *cstore.BenchmarkArmResult) *cstore.RunsClass {
			if result == nil || textOf(result.RunID) == "" {
				return nil
			}
			return replays[*result.RunID]
		}
		mixed := map[string]bool{}
		for _, row := range benchmark.Value.Results {
			current, candidate := replayOf(row.Current), replayOf(row.Candidate)
			if current != nil && candidate != nil &&
				(differ(current.Model, candidate.Model) || differ(current.ToolVersion, candidate.ToolVersion)) {
				mixed[row.Key] = true
			}
		}
		rows := objects(member(benchmark.Object, "results"))
		results := make([]any, len(rows))
		judged := make([]cstore.BenchmarkResult, len(rows))
		for i, row := range rows {
			judged[i] = benchmark.Value.Results[i]
			if key, _ := row.String("key"); mixed[key] {
				current, _ := row.Object("current")
				candidate, _ := row.Object("candidate")
				row = row.Clone().Set("current", current.Clone().Set("status", "unknown")).
					Set("candidate", candidate.Clone().Set("status", "unknown"))
				currentResult, candidateResult := *judged[i].Current, *judged[i].Candidate
				currentResult.Status, candidateResult.Status = cstore.BenchmarkArmResultStatusUnknown, cstore.BenchmarkArmResultStatusUnknown
				judged[i].Current, judged[i].Candidate = &currentResult, &candidateResult
			}
			results[i] = row
		}
		passed := func(result *cstore.BenchmarkArmResult) bool {
			return result != nil && result.Status == cstore.BenchmarkArmResultStatusPassed
		}
		caseOf := func(key string) *cstore.BenchmarkCase {
			for i := range benchmark.Value.Cases {
				if benchmark.Value.Cases[i].Key == key {
					return &benchmark.Value.Cases[i]
				}
			}
			return nil
		}
		regressions := []any{}
		improved := []any{}
		for _, row := range judged {
			if passed(row.Current) && !passed(row.Candidate) {
				regressions = append(regressions, row.Key)
			}
		}
		for _, row := range judged {
			item := caseOf(row.Key)
			if item == nil || !item.Origin {
				continue
			}
			// A case counts an efficiency gain only when its request is evidence of an inefficient procedure.
			inefficient := slices.Contains(item.Causes, cstore.WorkflowInefficient)
			if (!passed(row.Current) && passed(row.Candidate)) ||
				(inefficient && passed(row.Current) && passed(row.Candidate) &&
					(row.Candidate.Rounds < row.Current.Rounds || row.Candidate.ActiveMS < row.Current.ActiveMS)) {
				improved = append(improved, row.Key)
			}
		}
		var reasons []string
		if reason != nil && *reason != "" {
			reasons = append(reasons, *reason)
		}
		if len(mixed) > 0 {
			reasons = append(reasons, mixedVersionsReason)
			status = cstore.BenchmarkStatusIncomplete
		}
		var joined any
		if len(reasons) > 0 {
			joined = strings.Join(reasons, " ")
		}
		effect := cstore.BenchmarkEffectUnconfirmed
		if len(improved) > 0 {
			effect = cstore.BenchmarkEffectConfirmed
		}
		object := benchmark.Object.Clone().Set("status", string(status)).Set("reason", joined).Set("results", results).
			Set("regressions", regressions).Set("improved", improved).Set("effect", string(effect)).Set("updatedAt", c.Now())
		_, err = c.Store.Put(ctx, "benchmarks", jsjson.MustStringify(object), int64(benchmark.Value.Revision))
		return err
	})
}

// replay queues one replay: a copy of the case's change work under one profile, from its fixed source version.
// A case's arm has one replay: its id follows from the comparison, the case and the arm, and one already queued
// — by a dispatcher tick and a replay's conductor deciding from the same comparison at once — is left as it is.
func (b *Benchmarks) replay(ctx context.Context, admin *cstore.User, benchmark *cstore.Benchmark, item *cstore.BenchmarkCase,
	caseObject *jsjson.Object, arm cstore.RunBenchmarkArm, remainingMS float64) error {
	c := b.ctx
	originalRaw, err := c.Store.Require(ctx, "runs", item.RunID)
	if err != nil {
		return err
	}
	original, err := record(originalRaw)
	if err != nil {
		return err
	}
	reference := benchmark.Current.ProfileID
	revision := benchmark.Current.Revision
	if arm == cstore.RunBenchmarkArmCandidate {
		reference, revision = benchmark.Candidate.ProfileID, benchmark.Candidate.Revision
	}
	profileRaw, err := c.Store.Require(ctx, "profiles", reference)
	if err != nil {
		return err
	}
	profile, err := entryOf[cstore.Profile]("profiles", profileRaw)
	if err != nil {
		return err
	}
	if err := invariant(profile.Value.Revision == revision, domain.Conflict); err != nil {
		return err
	}
	project, err := required[cstore.Project](ctx, c.Store, "projects", benchmark.ProjectID)
	if err != nil {
		return err
	}
	identity := jsjson.Obj("replay", benchmark.ID, "case", item.Key, "arm", string(arm))
	id := platform.Hash(identity)[:32]
	if existing, err := c.Store.Get(ctx, "runs", id); err != nil || existing != nil {
		return err
	}
	probe := member(caseObject, "probe")
	queued := c.Write(ctx, admin.ID, benchmark.ProjectID, "benchmark.replay_queued", benchmark.ID, func(ctx context.Context) error {
		existing, err := c.Store.Get(ctx, "runs", id)
		if err != nil {
			return err
		}
		if existing != nil {
			return fail(domain.Conflict)
		}
		basis, err := c.Basis(ctx, project, nil)
		if err != nil {
			return err
		}
		entity, err := c.Entity(benchmark.ProjectID, id)
		if err != nil {
			return err
		}
		var baselineID any
		if project.BaselineID != nil {
			baselineID = *project.BaselineID
		}
		replay := entity.Object().Set("kind", "change").
			Set("benchmark", jsjson.Obj("id", benchmark.ID, "arm", string(arm), "caseKey", item.Key)).
			Set("requestId", nil).Set("logicalKey", "benchmark:"+benchmark.ID+":"+item.Key+":"+string(arm)).
			Set("actorId", admin.ID).Set("originalActorId", admin.ID).Set("resumedBy", []any{}).
			Set("status", "queued").Set("stage", "queued").Set("reason", nil).Set("sourceSha", item.SourceSHA).
			Set("baselineId", baselineID).Set("ontologyId", member(original, "ontologyId")).Set("profile", profile.Object).
			Set("decisionIds", member(original, "decisionIds")).Set("decisionRevisions", member(original, "decisionRevisions")).
			Set("basis", basis).
			// Each replay repairs at most like a request's change and spends only what the comparison has left.
			Set("budget", jsjson.Obj("id", platform.Hash(identity), "limits",
				jsjson.Obj("activeMs", math.Max(1, remainingMS), "rounds", float64(replayRounds)))).
			Set("requestSnapshot", orNull(member(original, "requestSnapshot"))).
			Set("analysisSnapshot", orNull(member(original, "analysisSnapshot")))
		if required := member(original, "requiredScenarios"); jsjson.Truthy(required) {
			replay.Set("requiredScenarios", required)
		}
		replay.Set("evaluationProbes", []any{probe}).Set("activeMs", 0.0).Set("rounds", 0.0).Set("activeSince", nil).
			Set("cancelRequested", false).Set("predecessorId", nil).Set("changes", []any{}).Set("checks", []any{}).
			Set("attempts", []any{}).Set("model", nil).Set("toolVersion", nil).Set("usage", nil).Set("resultId", nil)
		_, err = c.Store.Put(ctx, "runs", jsjson.MustStringify(replay), 0)
		return err
	})
	if queued != nil {
		// Another advance queued it meanwhile: the arm keeps that one replay.
		existing, err := c.Store.Get(ctx, "runs", id)
		if err != nil {
			return errors.Join(queued, err)
		}
		if existing != nil {
			return nil
		}
		return queued
	}
	return nil
}

// weakening are the checks and required external CI the candidate drops from the active profile; dropping any
// is weakening.
func weakening(current, candidate *cstore.Profile) []string {
	weakened := []string{}
	for _, check := range current.Checks {
		if !slices.ContainsFunc(candidate.Checks, func(item cstore.DevelopmentCheck) bool {
			return item.Name == check.Name && platform.Hash(stringList(item.Command)) == platform.Hash(stringList(check.Command))
		}) {
			weakened = append(weakened, removedCheckWeakening+check.Name)
		}
	}
	for _, name := range current.RequiredCi {
		if !slices.Contains(candidate.RequiredCi, name) {
			weakened = append(weakened, removedRequiredCIReason+name)
		}
	}
	return weakened
}
