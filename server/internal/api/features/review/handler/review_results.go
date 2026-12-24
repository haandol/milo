package reviewhandler

import (
	"context"
	"encoding/json"
	"errors"
	"slices"
	"strings"

	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/cause"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The texts AcceptReview records on an assessment.
const (
	ontologyOffPrefix   = "온톨로지 꺼짐"
	ontologyOffReason   = "온톨로지 꺼짐: ADR·코드·문서와 실행 근거만 검토했습니다."
	unconfirmedPrefix   = "필수 실행 근거가 미완료여서 변경 불필요로 확정할 수 없습니다. "
	incidentalReason    = "리뷰가 원인 유형을 정하지 못해 일회성·원인 미확인으로 둡니다."
	missingCauseReason  = "리뷰가 이 원인 유형의 이유를 남기지 않았습니다."
	patternDeferred     = " 실행 방식의 변경은 여러 요청에서 반복된 원인을 묶은 패턴 리뷰에서 다룹니다."
	partialUncertainty  = "중단된 리뷰의 부분 근거입니다."
	ruleUncertainty     = "업무 규칙의 리뷰 근거가 없습니다: "
	handoffUncertainty  = "업무 인계의 리뷰 근거가 없습니다: "
	noMeaningDifference = "검토 가능한 의미 차이가 없습니다: "
	excludedSummary     = " 실패 원인 유형과 맞지 않아 변경 후보에서 제외했습니다: "
	uncheckedSummary    = " 지침 미준수 원인의 프로파일 후보가 등록 검사를 제안하지도, 기계적 검사를 택하지 않은 이유를 남기지도 않아 변경 후보에서 제외했습니다: "
	uncheckedRequired   = " 지침 문장으로 고친 뒤 다시 나온 원인의 프로파일 후보가 검사를 제안하지도, 기계적 검사를 택하지 않은 이유를 남기지도 않아 변경 후보에서 제외했습니다: "
	awaitingSummary     = " 지침 문장으로 고친 뒤 다시 나온 원인을 기계적으로 확인할 수 없다는 후보는 개선 묶음에 넣지 않고 관리자 확인 대기로 보냅니다: "
)

// set is a JavaScript Set of JSON values: membership by value, iteration in insertion order.
type set struct {
	order   []any
	members map[string]bool
}

func newSet(values ...any) *set {
	s := &set{members: map[string]bool{}}
	for _, value := range values {
		s.add(value)
	}
	return s
}

func (s *set) add(value any) {
	if k := key(value); !s.members[k] {
		s.members[k] = true
		s.order = append(s.order, value)
	}
}

func (s *set) has(value any) bool { return s.members[key(value)] }

// every reports whether every value of items is in s.
func (s *set) every(items []any) bool {
	for _, item := range items {
		if !s.has(item) {
			return false
		}
	}
	return true
}

// ids are the id members of the objects of a list.
func ids(list []any) []any {
	result := make([]any, len(list))
	for i, item := range list {
		result[i] = member(item, "id")
	}
	return result
}

func object(value any) *jsjson.Object {
	o, _ := value.(*jsjson.Object)
	return o
}

// trimmed is `value?.trim()` as a condition: a string with something besides whitespace.
func trimmed(value any) bool {
	text, ok := value.(string)
	return ok && jsjson.Trim(text) != ""
}

// workflowProfile is the profile a session records with the proposed workflow in place of its own.
func workflowProfile(profile any, workflow []byte) (domain.WorkflowProfile, error) {
	var parsed struct {
		Stages []domain.Stage            `json:"stages"`
		Checks []domain.DevelopmentCheck `json:"checks"`
		Limits runtime.Limits            `json:"limits"`
	}
	raw, err := jsjson.Stringify(profile)
	if err != nil {
		return domain.WorkflowProfile{}, err
	}
	if err := json.Unmarshal(raw, &parsed); err != nil {
		return domain.WorkflowProfile{}, err
	}
	return domain.WorkflowProfile{Stages: parsed.Stages, Checks: parsed.Checks, Limits: parsed.Limits, Workflow: workflow}, nil
}

// checkWorkflow parses a proposal's workflow and checks it against the profile of the evidence's last
// session: text that is no JSON fails as it is, a workflow the contract or its rules refuse is invalid_input.
func checkWorkflow(sessions []any, text string) error {
	parsed, err := jsjson.Parse(text)
	if err != nil {
		return err
	}
	workflow, err := jsjson.Stringify(parsed)
	if err != nil {
		return err
	}
	var last any = jsjson.Undefined{}
	if len(sessions) > 0 {
		last = sessions[len(sessions)-1]
	}
	profile, err := workflowProfile(member(last, "profile"), workflow)
	if err != nil {
		return fail(domain.InvalidInput)
	}
	if _, err := domain.ValidateWorkflow(profile); err != nil {
		if errors.Is(err, domain.ErrMalformedProfile) {
			return fail(domain.InvalidInput)
		}
		return err
	}
	return nil
}

// knownFindings are what the evidence itself observed and the review may not overwrite: each violated
// business verification of a session's round, and each required scenario of it whose check did not pass.
func knownFindings(evidence *jsjson.Object) []any {
	observations := items(member(evidence, "observations"))
	evidenceOf := func(runID any, kinds ...string) []any {
		result := []any{}
		for _, item := range observations {
			kind, _ := member(item, "kind").(string)
			if js.StrictEqual(member(item, "runId"), runID) && (len(kinds) == 0 || slices.Contains(kinds, kind)) {
				result = append(result, member(item, "id"))
			}
		}
		return result
	}
	known := []any{}
	for _, session := range items(member(evidence, "sessions")) {
		runID := member(session, "runId")
		type proofOf struct{ round, proof any }
		var proofs []proofOf
		if attempts := items(member(session, "attempts")); len(attempts) > 0 {
			for _, attempt := range attempts {
				proofs = append(proofs, proofOf{member(attempt, "round"), member(attempt, "businessVerification")})
			}
		} else {
			proofs = []proofOf{{member(session, "rounds"), member(session, "businessVerification")}}
		}
		for _, item := range proofs {
			round, proof := item.round, item.proof
			if member(proof, "verdict") == "violated" {
				reasons := []string{}
				for _, reason := range items(member(proof, "reasons")) {
					reasons = append(reasons, textOf(reason))
				}
				units := items(member(proof, "workUnits"))
				contexts := make([]any, len(units))
				rules, handoffs := newSet(), newSet()
				for i, unit := range units {
					contexts[i] = member(unit, "contextId")
					for _, id := range items(member(unit, "ruleIds")) {
						rules.add(id)
					}
					for _, id := range items(member(unit, "handoffIds")) {
						handoffs.add(id)
					}
				}
				known = append(known, jsjson.Obj(
					"id", platform.Hash([]any{"observed", runID, round}),
					"verdict", "violated",
					"summary", textOf(round)+"회차: "+strings.Join(reasons, " "),
					"contextIds", contexts,
					"ruleIds", rules.list(),
					"handoffIds", handoffs.list(),
					"scenarioIds", ids(items(member(proof, "scenarios"))),
					"evidenceIds", evidenceOf(runID),
				))
			}
			for _, scenario := range items(member(proof, "scenarios")) {
				if member(scenario, "status") == "passed" {
					continue
				}
				known = append(known, jsjson.Obj(
					"id", platform.Hash([]any{"scenario", runID, round, member(scenario, "id")}),
					"verdict", "unknown",
					"summary", textOf(round)+"회차 필수 업무 시나리오의 실제 검사가 "+textOf(member(scenario, "status"))+"입니다: "+textOf(member(scenario, "id")),
					"contextIds", []any{},
					"ruleIds", member(scenario, "ruleIds"),
					"handoffIds", member(scenario, "handoffIds"),
					"scenarioIds", []any{member(scenario, "id")},
					"evidenceIds", evidenceOf(runID, "check", "outcome"),
				))
			}
		}
	}
	return known
}

func (s *set) list() []any { return append([]any{}, s.order...) }

// AcceptReview records the assessment raw a review run's worker returned for the frozen review the run
// (a record as stored) performs, and answers the review's id. Only cited observations of this frozen review
// are accepted: every finding and proposal cites only the evidence, contexts, rules, handoffs and scenarios
// the evidence holds (invalid_input), the review must still be the one the run froze with the same evidence
// (conflict), and an assessment that holds a project credential is refused (invalid_input). A worker can
// propose meaning, never activate it: violated business verifications and incomplete scenario checks the
// evidence observed replace the model's own findings of the same id, a rule or handoff no finding covers is an
// uncertainty, a review without the ontology proposes no ontology change (not_ready), and an impact the review
// called unnecessary on incomplete evidence or a partial review is unknown. Every finding gets one failure
// cause and its reason, incidental when the review named none. A change candidate is kept only for the target
// its findings' causes allow; a pattern review changes only the profile, each proposal for one of the causes it
// groups; one request's review changes the profile only for a workflow step a kept meaning change of the same
// findings requires and names, and a profile candidate for an ignored instruction only when it proposes a
// registered check or says why the rule is left unchecked. A review with uncertainties beyond the ontology
// being off, or a partial one, is incomplete. The write is the caller's transaction's.
func AcceptReview(ctx context.Context, c *platform.Context, run, raw *jsjson.Object, partial bool) (string, error) {
	evidence := object(member(run, "reviewSnapshot"))
	if !jsjson.Truthy(member(run, "reviewId")) || !jsjson.Truthy(member(run, "reviewSnapshot")) || evidence == nil {
		return "", fail(domain.NotReady)
	}
	reviewID, _ := member(run, "reviewId").(string)
	stored, err := c.Store.Require(ctx, "reviews", reviewID)
	if err != nil {
		return "", err
	}
	review, err := record(stored)
	if err != nil {
		return "", err
	}
	if !js.StrictEqual(member(review, "projectId"), member(run, "projectId")) ||
		!js.StrictEqual(member(review, "runId"), member(run, "id")) ||
		!js.StrictEqual(member(review, "evidenceDigest"), ReviewEvidenceDigest(evidence)) {
		return "", fail(domain.Conflict)
	}
	projectID, _ := member(run, "projectId").(string)
	text := string(jsjson.MustStringify(raw))
	redacted, err := c.Store.Redact(ctx, projectID, text)
	if err != nil {
		return "", err
	}
	if redacted != text {
		return "", fail(domain.InvalidInput)
	}
	parsed, err := jsjson.Parse(text)
	if err != nil {
		return "", err
	}
	assessment := parsed.(*jsjson.Object)

	sessions := items(member(evidence, "sessions"))
	contexts, rules, handoffs := newSet(), newSet(), newSet()
	for _, session := range sessions {
		scope := member(session, "analysis", "workScope")
		if !jsjson.Truthy(scope) {
			continue
		}
		for _, id := range ids(items(member(scope, "contexts"))) {
			contexts.add(id)
		}
		for _, id := range ids(items(member(scope, "rules"))) {
			rules.add(id)
		}
		for _, id := range ids(items(member(scope, "handoffs"))) {
			handoffs.add(id)
		}
	}
	scenarios := newSet(ids(items(member(evidence, "scenarios")))...)
	observations := newSet(ids(items(member(evidence, "observations")))...)
	findings := items(member(assessment, "findings"))
	proposals := items(member(assessment, "proposals"))
	findingIDs := newSet(ids(findings)...)
	if len(findingIDs.order) != len(findings) || len(newSet(ids(proposals)...).order) != len(proposals) {
		return "", fail(domain.InvalidInput)
	}
	for _, finding := range findings {
		if !observations.every(items(member(finding, "evidenceIds"))) || !contexts.every(items(member(finding, "contextIds"))) ||
			!rules.every(items(member(finding, "ruleIds"))) || !handoffs.every(items(member(finding, "handoffIds"))) ||
			!scenarios.every(items(member(finding, "scenarioIds"))) {
			return "", fail(domain.InvalidInput)
		}
	}
	for _, proposal := range proposals {
		if len(items(member(proposal, "scenarioIds"))) == 0 && len(items(member(proposal, "verification"))) == 0 {
			return "", fail(domain.InvalidInput)
		}
		if !findingIDs.every(items(member(proposal, "findingIds"))) || !contexts.every(items(member(proposal, "contextIds"))) ||
			!rules.every(items(member(proposal, "ruleIds"))) || !scenarios.every(items(member(proposal, "scenarioIds"))) {
			return "", fail(domain.InvalidInput)
		}
		if workflow := member(proposal, "workflowJson"); workflow != nil {
			if member(proposal, "target") != "profile" {
				return "", fail(domain.InvalidInput)
			}
			text, ok := workflow.(string)
			if !ok {
				return "", fail(domain.InvalidInput)
			}
			if err := checkWorkflow(sessions, text); err != nil {
				return "", err
			}
		}
	}

	// Observed violations and incomplete checks cannot be overwritten by a model's success summary.
	known := knownFindings(evidence)
	knownIDs := newSet(ids(known)...)
	merged := append([]any{}, known...)
	for _, finding := range findings {
		if !knownIDs.has(member(finding, "id")) {
			merged = append(merged, finding)
		}
	}
	findings = merged
	assessment.Set("findings", findings)
	uncertainties := append([]any{}, items(member(assessment, "uncertainties"))...)
	covered := func(field string, value any) bool {
		return slices.ContainsFunc(findings, func(finding any) bool {
			return slices.ContainsFunc(items(member(finding, field)), func(id any) bool { return js.StrictEqual(id, value) })
		})
	}
	for _, rule := range rules.order {
		if !covered("ruleIds", rule) {
			uncertainties = append(uncertainties, ruleUncertainty+textOf(rule))
		}
	}
	for _, handoff := range handoffs.order {
		if !covered("handoffIds", handoff) {
			uncertainties = append(uncertainties, handoffUncertainty+textOf(handoff))
		}
	}
	impacts := object(member(assessment, "impacts"))
	if !jsjson.Truthy(member(evidence, "ontologyEnabled")) {
		if slices.ContainsFunc(proposals, func(proposal any) bool { return member(proposal, "target") == "ontology" }) {
			return "", fail(domain.NotReady)
		}
		impacts.Set("ontology", jsjson.Obj("status", "unknown", "reason", ontologyOffReason))
	}
	missing := items(member(evidence, "missing"))
	incompleteEvidence := slices.ContainsFunc(missing, func(reason any) bool {
		text, _ := reason.(string)
		return !strings.HasPrefix(text, ontologyOffPrefix)
	})
	if partial || incompleteEvidence {
		for _, name := range impacts.Keys() {
			impact := object(member(impacts, name))
			if member(impact, "status") == "unnecessary" {
				impact.Set("status", "unknown")
				impact.Set("reason", unconfirmedPrefix+textOf(member(impact, "reason")))
			}
		}
	}
	// Every finding has one failure cause and its reason; one the review could not name is an unexplained,
	// incidental failure, and a reason the review did not give is recorded as missing, never invented.
	causes := map[string]string{}
	for _, item := range findings {
		finding := object(item)
		if !jsjson.Truthy(member(finding, "cause")) {
			finding.Set("cause", "incidental")
			if nullish(member(finding, "causeReason")) {
				finding.Set("causeReason", incidentalReason)
			}
		} else if nullish(member(finding, "causeReason")) {
			finding.Set("causeReason", missingCauseReason)
		}
		causes[key(member(finding, "id"))], _ = member(finding, "cause").(string)
	}
	// The business elements a proposal names, each kind kept apart.
	references := func(proposal any) []string {
		var named []string
		for _, part := range []struct{ prefix, field string }{{"context:", "contextIds"}, {"rule:", "ruleIds"},
			{"adr:", "adrPaths"}, {"scenario:", "scenarioIds"}} {
			for _, id := range items(member(proposal, part.field)) {
				named = append(named, part.prefix+textOf(id))
			}
		}
		return named
	}
	causesOf := func(proposal any) []string {
		found := []string{}
		for _, id := range items(member(proposal, "findingIds")) {
			found = append(found, causes[key(id)])
		}
		return found
	}
	meaning := func(proposal any) bool {
		target, _ := member(proposal, "target").(string)
		if target == "profile" {
			return false
		}
		for _, found := range causesOf(proposal) {
			if !cause.Allows(cstore.Cause(found), cause.ProposalTarget(target)) {
				return false
			}
		}
		return true
	}
	var excluded, unchecked, uncheckedRequiredIDs, awaiting []string
	// The causes a guidance sentence no longer answers: a proposal for one adds a check, or says why it cannot and
	// waits for the administrator outside the batch.
	var requiredCauses []any
	if member(evidence, "kind") == "pattern" {
		requiredCauses = items(member(evidence, "pattern", "checkRequiredCauses"))
	}
	required := func(found []string) bool {
		return slices.ContainsFunc(found, func(c string) bool { return slices.Contains(requiredCauses, any(c)) })
	}
	deferred := false
	kept := []any{}
	for _, proposal := range proposals {
		found := causesOf(proposal)
		target, _ := member(proposal, "target").(string)
		var keep bool
		switch {
		case member(evidence, "kind") == "pattern":
			// A pattern review changes only the profile, each proposal for exactly one of the causes it groups.
			grouped := []string{}
			for _, item := range items(member(evidence, "pattern", "causes")) {
				text, _ := item.(string)
				grouped = append(grouped, text)
			}
			distinct := newSet()
			for _, item := range found {
				distinct.add(item)
			}
			keep = target == "profile" && len(distinct.order) == 1 && slices.Contains(grouped, found[0])
		case target == "profile":
			// One request's review changes the profile only for a workflow step its own meaning change requires,
			// and the step names at least one of the boundaries, rules, decisions or scenarios that change alters.
			named := references(proposal)
			ownFindings := items(member(proposal, "findingIds"))
			keep = member(proposal, "workflowJson") != nil &&
				!slices.ContainsFunc(found, func(c string) bool { return !slices.Contains(cause.MeaningCauses, cstore.Cause(c)) }) &&
				slices.ContainsFunc(proposals, func(other any) bool {
					return meaning(other) &&
						slices.ContainsFunc(items(member(other, "findingIds")), func(id any) bool {
							return slices.ContainsFunc(ownFindings, func(own any) bool { return js.StrictEqual(own, id) })
						}) &&
						slices.ContainsFunc(references(other), func(reference string) bool { return slices.Contains(named, reference) })
				})
			if !keep {
				deferred = true
			}
		default:
			keep = meaning(proposal)
		}
		id := textOf(member(proposal, "id"))
		if !keep {
			excluded = append(excluded, id)
		} else if target == "profile" && required(found) && !trimmed(member(proposal, "registeredCheck")) {
			// Guidance alone no longer answers the cause: without a check the proposal is no batch point, and only
			// a reason why the rule cannot be checked mechanically keeps it for the administrator.
			if trimmed(member(proposal, "noCheckReason")) {
				awaiting = append(awaiting, id)
			} else {
				uncheckedRequiredIDs = append(uncheckedRequiredIDs, id)
				keep = false
			}
		} else if target == "profile" && slices.Contains(found, "instruction_ignored") &&
			!trimmed(member(proposal, "registeredCheck")) && !trimmed(member(proposal, "noCheckReason")) {
			// A profile candidate for an ignored instruction proposes a registered check for the rule first, or
			// says why the rule cannot be checked mechanically; guidance alone without that reason is not one.
			unchecked = append(unchecked, id)
			keep = false
		}
		if keep {
			kept = append(kept, proposal)
		}
	}
	assessment.Set("proposals", kept)
	summary := textOf(member(assessment, "summary"))
	if len(excluded) > 0 {
		summary += excludedSummary + strings.Join(excluded, ", ") + "."
	}
	if len(unchecked) > 0 {
		summary += uncheckedSummary + strings.Join(unchecked, ", ") + "."
	}
	if len(uncheckedRequiredIDs) > 0 {
		summary += uncheckedRequired + strings.Join(uncheckedRequiredIDs, ", ") + "."
	}
	if len(awaiting) > 0 {
		summary += awaitingSummary + strings.Join(awaiting, ", ") + "."
	}
	if len(excluded) > 0 || len(unchecked) > 0 || len(uncheckedRequiredIDs) > 0 || len(awaiting) > 0 {
		assessment.Set("summary", summary)
	}
	for _, pair := range []struct{ target, impact string }{{"ontology", "ontology"}, {"profile", "workflow"}} {
		impact := object(member(impacts, pair.impact))
		if pair.target == "profile" && deferred && member(impact, "status") == "needed" {
			impact.Set("reason", textOf(member(impact, "reason"))+patternDeferred)
			continue
		}
		if member(impact, "status") == "needed" &&
			!slices.ContainsFunc(kept, func(proposal any) bool { return member(proposal, "target") == pair.target }) {
			impact.Set("status", "unknown")
			uncertainties = append(uncertainties, noMeaningDifference+pair.target)
		}
	}
	all := newSet(uncertainties...)
	for _, reason := range missing {
		all.add(reason)
	}
	if partial {
		all.add(partialUncertainty)
	}
	uncertainties = all.list()
	assessment.Set("uncertainties", uncertainties)
	reasons := make([]string, len(uncertainties))
	incomplete := partial
	for i, reason := range uncertainties {
		reasons[i] = textOf(reason)
		text, _ := reason.(string)
		incomplete = incomplete || !strings.HasPrefix(text, ontologyOffPrefix)
	}
	status := "completed"
	if incomplete {
		status = "incomplete"
	}
	var reason any
	if joined := strings.Join(reasons, " "); joined != "" {
		reason = joined
	}
	revision, _ := review.Number("revision")
	next := review.Clone().Set("assessment", assessment).Set("status", status).Set("reason", reason).Set("updatedAt", c.Now())
	if err := put(ctx, c.Store, "reviews", next, revision); err != nil {
		return "", err
	}
	id, _ := review.String("id")
	return id, nil
}
