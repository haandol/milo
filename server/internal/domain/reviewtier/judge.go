package reviewtier

import (
	"slices"
	"strings"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// deterministic is what the control service established for one perspective on its own.
type deterministic struct {
	tier       PerspectiveTier
	reasons    []string
	conditions []string
}

// strs joins string lists into a new, never nil list.
func strs(lists ...[]string) []string {
	out := []string{}
	for _, list := range lists {
		out = append(out, list...)
	}
	return out
}

func evidenceOf(list []cstore.Evidence) []cstore.Evidence {
	if list == nil {
		return []cstore.Evidence{}
	}
	return list
}

func number(value float64) string { return jsjson.FormatNumber(value) }

func unknownPerspective(reason string) cstore.PerspectiveResult {
	return cstore.PerspectiveResult{
		Tier: cstore.ImportanceUnknown, Reasons: []string{reason}, Conditions: []string{}, Evidence: []cstore.Evidence{},
	}
}

func maxPerspective(a, b PerspectiveTier) PerspectiveTier {
	if a == cstore.ImportanceUnknown || b == cstore.ImportanceUnknown {
		return cstore.ImportanceUnknown
	}
	return cstore.Importance(HigherTier(Tier(a), Tier(b)))
}

// combine takes a deterministic high whatever the review says. Otherwise the perspective needs the review's
// own judgment: a missing one, or an unknown on either side, leaves it unknown; both known take the higher.
func combine(det deterministic, review *cstore.PerspectiveReview) cstore.PerspectiveResult {
	if det.tier == cstore.ImportanceHigh {
		result := cstore.PerspectiveResult{
			Tier: cstore.ImportanceHigh, Reasons: strs(det.reasons), Conditions: strs(det.conditions),
			Evidence: []cstore.Evidence{},
		}
		if review != nil {
			result.Reasons = strs(det.reasons, review.Reasons)
			result.Evidence = evidenceOf(review.Evidence)
		}
		return result
	}
	if review == nil {
		return cstore.PerspectiveResult{
			Tier:       cstore.ImportanceUnknown,
			Reasons:    strs(det.reasons, []string{"리뷰 출력에 이 관점의 판정이 없습니다."}),
			Conditions: strs(det.conditions),
			Evidence:   []cstore.Evidence{},
		}
	}
	return cstore.PerspectiveResult{
		Tier:       maxPerspective(det.tier, review.Tier),
		Reasons:    strs(det.reasons, review.Reasons),
		Conditions: strs(det.conditions),
		Evidence:   evidenceOf(review.Evidence),
	}
}

// size is a change as the size bounds count it: its lines, files and paths without the test files it adds
// (see TierFacts.AddedTests).
type size struct {
	lines, files float64
	paths        []string
}

func measured(facts *cstore.TierFacts) size {
	var added cstore.TierFactsAddedTests
	if facts.AddedTests != nil {
		added = *facts.AddedTests
	}
	paths := []string{}
	for _, path := range facts.Paths {
		if !slices.Contains(added.Paths, path) {
			paths = append(paths, path)
		}
	}
	return size{lines: facts.Lines - added.Lines, files: facts.Files - float64(len(added.Paths)), paths: paths}
}

func matchesAny(path string, patterns []string) bool {
	return slices.ContainsFunc(patterns, func(pattern string) bool { return domain.MatchesPath(path, pattern) })
}

// checkedLaneProblems are the lane conditions the control service checks on the actual diff: its size, and
// its allowed and excluded paths.
func checkedLaneProblems(lane *cstore.FastLane, facts *cstore.TierFacts) []string {
	problems := []string{}
	measure := measured(facts)
	if measure.lines > lane.MaxLines {
		problems = append(problems, "변경 행 "+number(measure.lines)+"이 "+number(lane.MaxLines)+"을 넘습니다.")
	}
	if measure.files > lane.MaxFiles {
		problems = append(problems, "변경 파일 "+number(measure.files)+"개가 "+number(lane.MaxFiles)+"개를 넘습니다.")
	}
	for _, path := range measure.paths {
		if !matchesAny(path, lane.AllowedPaths) {
			problems = append(problems, path+"은 허용 경로가 아닙니다.")
		}
	}
	// An added test is not measured, but a path the lane excludes keeps it out whatever the path holds.
	for _, path := range facts.Paths {
		if matchesAny(path, lane.ExcludedPaths) {
			problems = append(problems, path+"은 제외 조건에 해당합니다.")
		}
	}
	return problems
}

func structural(effect cstore.ReviewEffect) bool {
	return effect == cstore.State || effect == cstore.Concurrency || effect == cstore.ReviewEffectStorage
}

func laneProblems(lane *cstore.FastLane, basis *cstore.PullTierBasis, importance cstore.Importance) []string {
	facts, assessment := &basis.Facts, basis.Assessment
	problems := checkedLaneProblems(lane, facts)
	if len(facts.Special) > 0 {
		problems = append(problems, "이름 변경·바이너리·생성물은 바로 머지 범주가 아닙니다.")
	}
	if importance != cstore.ImportanceLow {
		problems = append(problems, "업무 중요도가 low로 확인되지 않았습니다.")
	}
	if lane.RequiresOntology && !facts.OntologyReady {
		problems = append(problems, "현재 기준의 채택 온톨로지가 필요합니다.")
	}
	var effects []cstore.ReviewEffect
	if assessment != nil {
		effects = assessment.Effects
	}
	if slices.ContainsFunc(effects, structural) {
		problems = append(problems, "상태·동시성·저장 구조 영향이 있습니다.")
	}
	outside := []string{}
	for _, effect := range effects {
		if !structural(effect) && !slices.Contains(lane.AllowedEffects, cstore.FastLaneAllowedEffect(effect)) {
			outside = append(outside, string(effect))
		}
	}
	if len(outside) > 0 {
		problems = append(problems, "범주가 허용하지 않은 영향이 있습니다: "+strings.Join(outside, ", "))
	}
	var claim *cstore.PullReviewFastLane
	if assessment != nil {
		claim = assessment.FastLane
	}
	if claim == nil || claim.Name != lane.Name || !isTrue(claim.PurposeMatches) {
		problems = append(problems, "리뷰가 범주의 목적과 일치함을 확인하지 않았습니다.")
	}
	if claim == nil || claim.Name != lane.Name || !isTrue(claim.ChangeTypeMatches) {
		problems = append(problems, "리뷰가 범주의 변경 유형과 일치함을 확인하지 않았습니다.")
	}
	return problems
}

func isTrue(value *bool) bool  { return value != nil && *value }
func isFalse(value *bool) bool { return value != nil && !*value }

// unread leaves a diff-based perspective unknown when the diff was not read completely, naming the failed read
// when the snapshots could not be read at all.
func unread(facts *cstore.TierFacts) deterministic {
	reason := "변경 전체를 확인하지 못했습니다."
	if facts.Unread != nil {
		reason = *facts.Unread
	}
	return deterministic{tier: cstore.ImportanceUnknown, reasons: []string{reason}, conditions: []string{}}
}

func filterIn(values, set []string) []string {
	out := []string{}
	for _, value := range values {
		if slices.Contains(set, value) {
			out = append(out, value)
		}
	}
	return out
}

// businessPerspective judges the touched core contexts and rules, or else the importance of what the change
// touches.
func businessPerspective(basis *cstore.PullTierBasis, importance cstore.Importance) deterministic {
	facts := &basis.Facts
	touched := facts.Boundaries
	coreContexts, coreRules := []string{}, []string{}
	if basis.Rubric != nil {
		coreContexts = filterIn(touched.Contexts, basis.Rubric.Rubric.Business.CoreContexts)
		coreRules = filterIn(touched.Rules, basis.Rubric.Rubric.Business.CoreRules)
	}
	switch {
	case !facts.Complete:
		return unread(facts)
	case len(touched.Unmapped) > 0:
		return deterministic{
			tier:       cstore.ImportanceUnknown,
			reasons:    []string{"업무 경계 근거가 없는 파일: " + strings.Join(touched.Unmapped, ", ")},
			conditions: []string{},
		}
	case len(coreContexts) > 0 || len(coreRules) > 0:
		return deterministic{
			tier:       cstore.ImportanceHigh,
			reasons:    []string{"핵심 업무 경계·규칙을 바꿉니다: " + strings.Join(strs(coreContexts, coreRules), ", ")},
			conditions: []string{"핵심 업무 경계·규칙에 닿으면 high"},
		}
	}
	reasons := []string{}
	if importance == cstore.ImportanceUnknown {
		reasons = append(reasons, "닿는 업무 요소의 중요도를 확인하지 못했습니다.")
	}
	contexts := strings.Join(touched.Contexts, ", ")
	if contexts == "" {
		contexts = "없음"
	}
	condition := "닿는 업무 경계 " + contexts + " · 중요도 " + string(importance)
	if touched.Importance == cstore.ImportanceUnknown && importance != cstore.ImportanceUnknown {
		condition += " (리뷰 근거)"
	}
	return deterministic{tier: importance, reasons: reasons, conditions: []string{condition}}
}

// complexityPerspective compares the diff's size with the rubric's bounds, and notes its special or structural
// changes.
func complexityPerspective(basis *cstore.PullTierBasis) deterministic {
	facts := &basis.Facts
	if !facts.Complete {
		return unread(facts)
	}
	if basis.Rubric == nil {
		return deterministic{
			tier:       cstore.ImportanceUnknown,
			reasons:    []string{"활성 기준이 없어 규모 조건을 확인할 수 없습니다."},
			conditions: []string{},
		}
	}
	low, medium := basis.Rubric.Rubric.Complexity.Low, basis.Rubric.Rubric.Complexity.Medium
	contexts := float64(len(facts.Boundaries.Contexts))
	measure := measured(facts)
	conditions := []string{
		"변경 행 " + number(measure.lines) + " (low ≤ " + number(low.MaxLines) + ", medium ≤ " + number(medium.MaxLines) + ")",
		"변경 파일 " + number(measure.files) + " (low ≤ " + number(low.MaxFiles) + ", medium ≤ " + number(medium.MaxFiles) + ")",
		"업무 경계 " + number(contexts) + " (low ≤ " + number(low.MaxContexts) + ", medium ≤ " + number(medium.MaxContexts) + ")",
	}
	if facts.AddedTests != nil && len(facts.AddedTests.Paths) > 0 {
		conditions = append(conditions, "새 테스트 파일 "+number(float64(len(facts.AddedTests.Paths)))+"개("+
			number(facts.AddedTests.Lines)+"행)는 규모에 세지 않음")
	}
	if measure.lines > medium.MaxLines || measure.files > medium.MaxFiles || contexts > medium.MaxContexts {
		return deterministic{tier: cstore.ImportanceHigh, reasons: []string{"변경 규모가 medium 조건을 넘습니다."}, conditions: conditions}
	}
	reasons := []string{}
	if len(facts.Special) > 0 {
		items := make([]string, len(facts.Special))
		for i, file := range facts.Special {
			items[i] = file.Path + " (" + string(file.Kind) + ")"
		}
		reasons = append(reasons, "특수 변경: "+strings.Join(items, ", "))
	}
	changes := []string{}
	if basis.Assessment != nil {
		for _, effect := range basis.Assessment.Effects {
			if structural(effect) {
				changes = append(changes, string(effect))
			}
		}
	}
	if len(changes) > 0 {
		reasons = append(reasons, "상태·동시성·저장 구조 변경: "+strings.Join(changes, ", "))
	}
	tier := cstore.ImportanceMedium
	if measure.lines <= low.MaxLines && measure.files <= low.MaxFiles && contexts <= low.MaxContexts && len(reasons) == 0 {
		tier = cstore.ImportanceLow
	}
	return deterministic{tier: tier, reasons: reasons, conditions: conditions}
}

// noveltyPerspective judges new dependencies, paths, structure or integration first, then a confirmed lane
// change type, then a verified similar location for every unit the change touches. review is the review's
// novelty judgment.
func noveltyPerspective(basis *cstore.PullTierBasis, review *cstore.PerspectiveReview) deterministic {
	facts, assessment := &basis.Facts, basis.Assessment
	// A review's change-type claim, backed by its novelty evidence, counts only for the lane it names and only
	// where the control service confirms that lane's checkable conditions on the actual diff.
	var lanes []cstore.FastLane
	if basis.Rubric != nil {
		lanes = basis.Rubric.Rubric.FastLanes
	}
	var laneTypes []string
	refusedClaims := []string{}
	for i := range lanes {
		lane := &lanes[i]
		if assessment == nil || assessment.FastLane == nil || assessment.FastLane.Name != lane.Name ||
			!isTrue(assessment.FastLane.ChangeTypeMatches) || review == nil || len(review.Evidence) == 0 {
			continue
		}
		if problems := checkedLaneProblems(lane, facts); len(problems) == 0 {
			laneTypes = append(laneTypes, lane.Name)
		} else {
			refusedClaims = append(refusedClaims, "바로 머지 범주 "+lane.Name+
				"의 경로·규모 조건을 만족하지 않아 변경 유형 일치 주장을 받지 않습니다: "+strings.Join(problems, " "))
		}
	}
	if !facts.Complete {
		return unread(facts)
	}
	reasons := []string{}
	if len(facts.Dependencies.Added) > 0 {
		reasons = append(reasons, "새 외부 의존성: "+strings.Join(facts.Dependencies.Added, ", "))
	}
	if len(facts.NewPaths) > 0 {
		reasons = append(reasons, "기준 커밋에 없던 패키지·서비스 경로: "+strings.Join(facts.NewPaths, ", "))
	}
	if assessment != nil {
		if isTrue(assessment.NewStructure) {
			reasons = append(reasons, "리뷰가 새 구조를 지적했습니다.")
		}
		if isTrue(assessment.NewIntegration) {
			reasons = append(reasons, "리뷰가 새 통합 방식을 지적했습니다.")
		}
		// A new dependency in a format the control service does not read counts once the review reports it.
		if isTrue(assessment.NewDependency) {
			reasons = append(reasons, "리뷰가 새 외부 의존성을 지적했습니다.")
		}
	}
	if len(reasons) > 0 {
		return deterministic{tier: cstore.ImportanceHigh, reasons: reasons, conditions: []string{}}
	}
	if len(facts.Dependencies.Unknown) > 0 {
		return deterministic{
			tier:       cstore.ImportanceUnknown,
			reasons:    []string{"의존성 목록을 비교하지 못했습니다: " + strings.Join(facts.Dependencies.Unknown, ", ")},
			conditions: []string{},
		}
	}
	verified := []string{}
	for _, item := range facts.Similar.Verified {
		verified = append(verified, item.Path+":"+number(item.StartLine)+"-"+number(item.EndLine))
	}
	rejected := []string{}
	for _, item := range facts.Similar.Rejected {
		rejected = append(rejected, item.Path+": "+item.Reason)
	}
	if len(laneTypes) > 0 {
		return deterministic{
			tier:       cstore.ImportanceLow,
			reasons:    []string{},
			conditions: []string{"바로 머지 범주 변경 유형 일치: " + strings.Join(laneTypes, ", ")},
		}
	}
	// Every package or service unit the change touches needs its own verified citation: one that is missing
	// makes the perspective high, and one whose only citations could not be read, or whose changed file's unit
	// could not be determined, leaves it unknown.
	units := facts.Similar.Units
	var missing, unchecked, undetermined []string
	for _, item := range units {
		switch item.Status {
		case cstore.TierFactsSimilarUnitStatusMissing:
			missing = append(missing, item.Unit)
		case cstore.Unchecked:
			unchecked = append(unchecked, item.Unit)
		case cstore.Undetermined:
			undetermined = append(undetermined, item.Unit)
		}
	}
	conditions := []string{}
	if len(verified) > 0 {
		conditions = append(conditions, "확인된 유사 구현: "+strings.Join(verified, ", "))
	}
	if len(units) == 0 || len(missing) > 0 {
		first := "기준 커밋의 같은 패키지·서비스(패키지 밖 파일은 같은 업무 경계)에서 확인된 유사 구현이 없습니다."
		if len(verified) > 0 {
			first = "기준 커밋에서 확인된 유사 구현이 없는 단위가 있습니다: " + strings.Join(missing, ", ")
		}
		return deterministic{
			tier: cstore.ImportanceHigh, reasons: strs([]string{first}, rejected, refusedClaims), conditions: conditions,
		}
	}
	if len(unchecked) > 0 || len(undetermined) > 0 {
		reasons := []string{}
		if len(undetermined) > 0 {
			reasons = append(reasons, "패키지·서비스 단위를 정하지 못한 변경 파일: "+strings.Join(undetermined, ", "))
		}
		if len(unchecked) > 0 {
			cited := make([]string, len(facts.Similar.Unchecked))
			for i, item := range facts.Similar.Unchecked {
				cited[i] = item.Path + " (" + item.Reason + ")"
			}
			reasons = append(reasons, "인용 위치를 확인하지 못했습니다: "+strings.Join(cited, ", "),
				"확인하지 못한 단위: "+strings.Join(unchecked, ", "))
		}
		return deterministic{
			tier: cstore.ImportanceUnknown, reasons: strs(reasons, rejected, refusedClaims), conditions: conditions,
		}
	}
	return deterministic{
		tier:       cstore.ImportanceMedium,
		reasons:    refusedClaims,
		conditions: []string{"확인된 유사 구현: " + strings.Join(verified, ", ")},
	}
}

// GapNames name what a verification strength lacks, as the judgment and its display name it.
var GapNames = map[cstore.VerificationGap]string{
	cstore.Static:              "정적 검사(type 또는 lint)",
	cstore.VerificationGapTest: "테스트(test)",
}

// verificationPerspective judges whether the same change carries executed scenario results for the behaviour
// it changes and, once a check of the project declares a kind, whether its checks hold a static check and a
// test: a missing one keeps the perspective above low, with that as a reason.
func verificationPerspective(facts *cstore.TierFacts) deterministic {
	judged := scenarioPerspective(facts)
	if strength := facts.VerificationStrength; domain.StrengthEnforced(strength) {
		missing := make([]string, len(strength.Missing))
		for i, gap := range strength.Missing {
			missing[i] = GapNames[gap]
		}
		judged.tier = maxPerspective(judged.tier, cstore.ImportanceMedium)
		judged.reasons = append(judged.reasons,
			"검사 종류를 선언한 프로젝트의 등록 검사에 "+strings.Join(missing, "와 ")+"가 없어 low가 아닙니다.")
	}
	return judged
}

// scenarioPerspective judges whether the same change carries executed scenario results for the behaviour it
// changes.
func scenarioPerspective(facts *cstore.TierFacts) deterministic {
	behaviors := facts.Behaviors
	scenarios := strings.Join(behaviors.ScenarioIDS, ", ")
	switch {
	case isTrue(behaviors.Assumed):
		return deterministic{
			tier:       cstore.ImportanceLow,
			reasons:    []string{},
			conditions: []string{"검증 사례에는 요청 시나리오가 없어 바뀐 동작의 실행 근거가 있는 것으로 두고 판정합니다."},
		}
	case behaviors.Covered && len(behaviors.Unexecuted) > 0:
		return deterministic{
			tier: cstore.ImportanceMedium,
			reasons: []string{
				"평가가 실행 근거 없이 받아들인 시나리오가 있어 low가 아닙니다: " + strings.Join(behaviors.Unexecuted, ", "),
			},
			conditions: []string{"같은 변경의 시나리오 결과: " + scenarios},
		}
	case behaviors.Covered:
		return deterministic{
			tier: cstore.ImportanceLow, reasons: []string{}, conditions: []string{"같은 변경의 시나리오 실행 근거: " + scenarios},
		}
	}
	if scenarios == "" {
		scenarios = "미확인"
	}
	return deterministic{
		tier:       cstore.ImportanceMedium,
		reasons:    []string{"바뀐 동작에 대응하는 시나리오 결과가 같은 변경에 없습니다."},
		conditions: []string{"바뀐 동작: " + scenarios},
	}
}

func sameReview(a, b *cstore.ReviewRevision) bool {
	return a != nil && b != nil && a.ProfileID == b.ProfileID && a.ProfileRevision == b.ProfileRevision && a.Model == b.Model
}

type fixedEntry struct {
	category cstore.FixedCategory
	paths    []string
	reasons  []string
}

// JudgeTier is the one synthesis of a pull request's review tier, shared by live classification and rubric
// validation. Each perspective takes the higher of the control service's own finding and the review's
// judgment, and a missing, duplicated or unknown judgment stays unknown. The tier is then the highest of the
// perspectives, where unknown counts as high; a fixed category, an extra escalation of the rubric or a
// weakening change makes it high; without an active rubric it is high. Novelty is low only for a change-type
// claim of a lane whose paths and size the actual diff meets; otherwise it is medium only when every package
// or service unit the change touches has a verified similar location, high when any unit has none, and unknown
// when a unit's only citations could not be read. A diff that could not be read leaves the diff-based
// perspectives unknown with the failed read as their reason. Once a check of the project declares a kind, a
// verification strength that lacks a static check or a test keeps the verification perspective above low. Low
// survives only when every perspective is low, no defect is suspected, one fast lane holds completely and the
// review revision is the one the rubric was validated with; otherwise it becomes medium. A human floor raises
// the result and never lowers it. A non-empty Stopped judges the pull request stopped and high.
//
// The judgment leaves HeadSHA, Fingerprint and At empty: they fix it to the remote state its caller judged.
func JudgeTier(basis *cstore.PullTierBasis, floor *cstore.TierFloor) cstore.PullTierJudgment {
	facts, assessment, rubric := &basis.Facts, basis.Assessment, basis.Rubric
	var rubricRef *cstore.PullTierJudgmentRubric
	if rubric != nil {
		rubricRef = &cstore.PullTierJudgmentRubric{ID: rubric.ID, Revision: rubric.Revision}
	}
	if basis.Stopped != nil && *basis.Stopped != "" {
		stopped := *basis.Stopped
		tier := High
		if floor != nil {
			tier = HigherTier(High, floor.Tier)
		}
		return cstore.PullTierJudgment{
			Status:            cstore.Stopped,
			Judged:            High,
			Tier:              tier,
			RequiredApprovals: float64(RequiredApprovals(tier)),
			Perspectives: cstore.PullTierJudgmentPerspectives{
				Business:     unknownPerspective(stopped),
				Complexity:   unknownPerspective(stopped),
				Novelty:      unknownPerspective(stopped),
				Verification: unknownPerspective(stopped),
			},
			Fixed:     []cstore.PullTierJudgmentFixed{},
			ExtraHigh: []cstore.PullTierJudgmentExtraHigh{},
			Weakening: cstore.PullTierJudgmentWeakening{Weakens: false, Reasons: []string{}},
			Defects:   []cstore.ReviewDefect{},
			Floor:     floor,
			Reasons:   []string{stopped, "수동 처리가 필요합니다."},
			Rubric:    rubricRef,
			Review:    basis.Review,
			// Shown beside the verification perspective.
			VerificationStrength: facts.VerificationStrength,
		}
	}
	// Two judgments for one perspective are ambiguous, so neither counts.
	reviewed := map[cstore.ReviewPerspective]*cstore.PerspectiveReview{}
	if assessment != nil {
		for i := range assessment.Perspectives {
			item := &assessment.Perspectives[i]
			if _, seen := reviewed[item.Perspective]; seen {
				reviewed[item.Perspective] = nil
			} else {
				reviewed[item.Perspective] = item
			}
		}
	}
	touched := facts.Boundaries
	importance := touched.Importance
	if importance == cstore.ImportanceUnknown {
		if !isTrue(touched.Unconfirmed) && assessment != nil && assessment.Importance != cstore.ImportanceUnknown &&
			len(assessment.ImportanceEvidence) > 0 {
			importance = assessment.Importance
		}
	}
	perspectives := cstore.PullTierJudgmentPerspectives{
		Business:     combine(businessPerspective(basis, importance), reviewed[cstore.Business]),
		Complexity:   combine(complexityPerspective(basis), reviewed[cstore.Complexity]),
		Novelty:      combine(noveltyPerspective(basis, reviewed[cstore.Novelty]), reviewed[cstore.Novelty]),
		Verification: combine(verificationPerspective(facts), reviewed[cstore.Verification]),
	}

	var fixed []*fixedEntry
	entry := func(category cstore.FixedCategory) *fixedEntry {
		for _, item := range fixed {
			if item.category == category {
				return item
			}
		}
		item := &fixedEntry{category: category, paths: []string{}, reasons: []string{}}
		fixed = append(fixed, item)
		return item
	}
	for _, item := range facts.Fixed {
		target := entry(item.Category)
		for _, path := range item.Paths {
			if !slices.Contains(target.paths, path) {
				target.paths = append(target.paths, path)
			}
		}
		target.reasons = append(target.reasons, "지정 위치의 변경입니다.")
	}
	if assessment != nil {
		for _, item := range assessment.FixedCategories {
			target := entry(item.Category)
			target.reasons = append(target.reasons, item.Reason)
		}
	}

	signals := facts.Weakening
	weakeningReasons := []string{}
	for _, item := range signals.RemovedChecks {
		weakeningReasons = append(weakeningReasons, "등록 검사 또는 필수 CI 제거: "+item)
	}
	for _, path := range signals.RemovedAssertions {
		weakeningReasons = append(weakeningReasons, "테스트 단언 삭제: "+path)
	}
	for _, path := range signals.RepairedChecks {
		weakeningReasons = append(weakeningReasons, "CI 수정 라운드가 CI 정의·검사·테스트를 바꿈: "+path)
	}
	if assessment != nil && isTrue(assessment.Weakening.Weakens) {
		if len(assessment.Weakening.Reasons) > 0 {
			weakeningReasons = append(weakeningReasons, assessment.Weakening.Reasons...)
		} else {
			weakeningReasons = append(weakeningReasons, "리뷰가 약화를 지적했습니다.")
		}
	}
	// The review clears the presumption only with evidence the control service found at the base or head.
	clearedByReview := assessment != nil && isFalse(assessment.Weakening.Weakens) &&
		len(assessment.Weakening.Reasons) > 0 && len(assessment.Weakening.Evidence) > 0 && isTrue(signals.EvidenceMatched)
	presumed := []string{}
	if len(signals.DeletedTests) > 0 {
		presumed = append(presumed, "테스트를 지웠습니다: "+strings.Join(signals.DeletedTests, ", ")+".")
	}
	if len(signals.ChangedAssertions) > 0 {
		presumed = append(presumed, "테스트 단언을 지우거나 바꿨습니다: "+strings.Join(signals.ChangedAssertions, ", ")+".")
	}
	if len(fixed) > 0 {
		presumed = append(presumed, "고정 상향 범주를 바꾸었습니다.")
	}
	if len(presumed) > 0 && !clearedByReview {
		weakeningReasons = append(weakeningReasons,
			strings.Join(presumed, " ")+" 리뷰가 약화가 아님을 기준·head에서 확인되는 근거와 함께 확인하지 않았습니다.")
	}
	weakens := len(weakeningReasons) > 0

	reasons := []string{}
	tiers := []PerspectiveTier{
		perspectives.Business.Tier, perspectives.Complexity.Tier, perspectives.Novelty.Tier, perspectives.Verification.Tier,
	}
	unknown := slices.Contains(tiers, cstore.ImportanceUnknown)
	confirmedHigh := slices.Contains(tiers, cstore.ImportanceHigh)
	judged := Low
	for _, tier := range tiers {
		if tier == cstore.ImportanceUnknown {
			judged = HigherTier(judged, High)
		} else {
			judged = HigherTier(judged, Tier(tier))
		}
	}
	if unknown {
		reasons = append(reasons, "미확인 관점이 있어 high입니다.")
	}
	if facts.Unread != nil && *facts.Unread != "" {
		reasons = append(reasons, *facts.Unread)
	}
	if len(fixed) > 0 {
		names := make([]string, len(fixed))
		for i, item := range fixed {
			names[i] = string(item.category)
		}
		reasons = append(reasons, "고정 상향 범주: "+strings.Join(names, ", "))
	}
	if len(facts.ExtraHigh) > 0 {
		names := make([]string, len(facts.ExtraHigh))
		for i, item := range facts.ExtraHigh {
			names[i] = item.Name
		}
		reasons = append(reasons, "추가 상향 범주: "+strings.Join(names, ", "))
	}
	if weakens {
		reasons = append(reasons, "약화 변경입니다. Milo는 병합하지 않으며 사람이 직접 병합해야 합니다.")
	}
	if rubric == nil {
		reasons = append(reasons, "활성 등급 기준이 없거나 일시정지·보관 상태입니다.")
	}
	if len(fixed) > 0 || len(facts.ExtraHigh) > 0 || weakens || rubric == nil {
		judged = High
	}
	// A pre-existing defect the control service confirmed changes no tier; every other defect is the change's own.
	defects, preExisting := SplitDefects(assessment, facts)
	var fastLane *string
	if judged == Low {
		lanes := rubric.Rubric.FastLanes
		var satisfied *cstore.FastLane
		for i := range lanes {
			if len(laneProblems(&lanes[i], basis, importance)) == 0 {
				satisfied = &lanes[i]
				break
			}
		}
		switch {
		case len(defects) > 0:
			judged = Medium
			reasons = append(reasons, "수정이 필요한 결함 의심이 있어 low가 아닙니다.")
		case satisfied == nil:
			judged = Medium
			if len(lanes) > 0 {
				missed := make([]string, len(lanes))
				for i := range lanes {
					missed[i] = lanes[i].Name + " — " + strings.Join(laneProblems(&lanes[i], basis, importance), " ")
				}
				reasons = append(reasons, "바로 머지 범주의 모든 조건을 만족하지 않습니다: "+strings.Join(missed, " / "))
			} else {
				reasons = append(reasons, "활성 기준에 바로 머지 범주가 없습니다.")
			}
		case !sameReview(rubric.ValidatedReview, basis.Review):
			judged = Medium
			reasons = append(reasons, "리뷰 작업의 프로파일 개정 또는 모델이 기준 검증 때와 달라 low를 판정하지 않습니다.")
		default:
			name := satisfied.Name
			fastLane = &name
		}
	}
	if len(defects) > 0 && judged != Low &&
		!slices.ContainsFunc(reasons, func(item string) bool { return strings.Contains(item, "결함") }) {
		reasons = append(reasons, "결함 의심 "+number(float64(len(defects)))+"건이 있습니다.")
	}
	if len(preExisting) > 0 {
		reasons = append(reasons, "기준 커밋부터 있던 기존 결함 "+number(float64(len(preExisting)))+"건은 등급을 바꾸지 않습니다.")
	}
	tier := judged
	if floor != nil {
		tier = HigherTier(judged, floor.Tier)
		if domain.TierAbove(floor.Tier, judged) {
			reasons = append(reasons, "사람이 "+string(floor.Tier)+"로 올렸습니다.")
		}
	}
	fixedOut := make([]cstore.PullTierJudgmentFixed, len(fixed))
	for i, item := range fixed {
		fixedOut[i] = cstore.PullTierJudgmentFixed{Category: item.category, Paths: item.paths, Reasons: item.reasons}
	}
	extraHigh := make([]cstore.PullTierJudgmentExtraHigh, len(facts.ExtraHigh))
	for i, item := range facts.ExtraHigh {
		extraHigh[i] = cstore.PullTierJudgmentExtraHigh{Name: item.Name, Paths: strs(item.Paths)}
	}
	return cstore.PullTierJudgment{
		Status:            cstore.Judged,
		Judged:            judged,
		Tier:              tier,
		RequiredApprovals: float64(RequiredApprovals(tier)),
		Perspectives:      perspectives,
		Fixed:             fixedOut,
		ExtraHigh:         extraHigh,
		Weakening:         cstore.PullTierJudgmentWeakening{Weakens: weakens, Reasons: weakeningReasons},
		Defects:           defects,
		FastLane:          fastLane,
		UnknownOnly: judged == High && unknown && !confirmedHigh && len(fixed) == 0 && len(facts.ExtraHigh) == 0 &&
			!weakens && rubric != nil,
		Floor:   floor,
		Reasons: reasons,
		Rubric:  rubricRef,
		Review:  basis.Review,
		// Shown beside the verification perspective, which it keeps above low once a check declares a kind.
		VerificationStrength: facts.VerificationStrength,
		PreExistingDefects:   preExisting,
	}
}

// SplitDefects divides the review's defects into the change's own and the pre-existing ones the facts confirmed
// (facts.PreExistingDefects, positions in the review's defects). The change's own are never nil; the pre-existing
// ones are nil when there are none. Facts recorded before the confirmation existed confirm none.
func SplitDefects(assessment *cstore.PullReview, facts *cstore.TierFacts) ([]cstore.ReviewDefect, []cstore.ReviewDefect) {
	own := []cstore.ReviewDefect{}
	var preExisting []cstore.ReviewDefect
	if assessment == nil {
		return own, nil
	}
	confirmed := map[int]bool{}
	for _, position := range facts.PreExistingDefects {
		confirmed[int(position)] = true
	}
	for i, defect := range assessment.Defects {
		if confirmed[i] {
			preExisting = append(preExisting, defect)
		} else {
			own = append(own, defect)
		}
	}
	return own, preExisting
}
