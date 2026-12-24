package reviewtier

import (
	"slices"
	"strings"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
)

// Tier is the amount of human review a Milo pull request needs before it is merged: low merges without a
// human approval, medium needs one reviewer and high two. A tier is never itself an approval.
type Tier = cstore.PullTierLabel

// The review tiers.
const (
	Low    Tier = cstore.PullTierLabelLow
	Medium Tier = cstore.PullTierLabelMedium
	High   Tier = cstore.PullTierLabelHigh
)

// PerspectiveTier is one perspective's judgment: a tier, or unknown when no evidence-backed judgment exists,
// which always reads as high.
type PerspectiveTier = cstore.Importance

// Perspectives are the four perspectives a pull request is judged from, in their fixed order: business
// importance, complexity, difference from existing code and verification evidence.
var Perspectives = []cstore.ReviewPerspective{cstore.Business, cstore.Complexity, cstore.Novelty, cstore.Verification}

// FixedCategories are the categories that make a pull request high whatever any rubric or perspective says:
// permissions, authentication and secrets; execution instructions and harness; CI and check configuration;
// automation policies and tier rubrics; decision contracts; infrastructure and deployment; storage
// migrations.
var FixedCategories = []cstore.FixedCategory{
	cstore.Permissions, cstore.Instructions, cstore.Ci, cstore.FixedCategoryPolicy, cstore.Contracts,
	cstore.Infrastructure, cstore.FixedCategoryStorage,
}

// LaneEffects are the effects a fast lane may allow. State, concurrency and storage changes never merge
// without a person, so no lane can allow them.
var LaneEffects = []cstore.FastLaneAllowedEffect{
	cstore.FastLaneAllowedEffectDocumentation, cstore.FastLaneAllowedEffectInterface,
	cstore.FastLaneAllowedEffectRuntime,
}

// RequiredApprovals returns the human approvals a tier requires: 0, 1 and 2. A rubric or a review can never
// change these numbers.
func RequiredApprovals(tier Tier) int {
	return domain.TierRank(tier)
}

// HigherTier returns the higher of two tiers.
func HigherTier(a, b Tier) Tier {
	if domain.TierRank(a) >= domain.TierRank(b) {
		return a
	}
	return b
}

// FixedCondition is the low and medium condition of a perspective no rubric changes, as people read it.
type FixedCondition struct {
	Name   string
	Low    string
	Medium string
}

// FixedPerspectiveConditions are the low and medium conditions of the three perspectives a rubric never
// changes, as JudgeTier applies them; the activation screen shows them beside the rubric's own complexity
// bounds.
var FixedPerspectiveConditions = map[cstore.ReviewPerspective]FixedCondition{
	cstore.Business: {
		Name:   "업무 중요도",
		Low:    "바뀐 파일이 닿는 업무 요소의 채택 모델 중요도가 모두 low (모델이 중요도를 말하지 않으면 근거가 있는 리뷰 중요도)",
		Medium: "그 중요도가 medium. 기준이 핵심으로 지정한 업무 경계·규칙에 닿으면 high, 업무 경계 근거가 없는 파일이 있으면 미확인",
	},
	cstore.Novelty: {
		Name:   "기존 코드와의 차이",
		Low:    "바로 머지 범주의 허용·제외 경로와 행·파일 수를 실제 차이가 만족하고, 리뷰가 그 범주의 변경 유형과 일치함을 근거와 함께 확인",
		Medium: "코드를 바꾼 패키지·서비스 단위마다 기준 커밋의 그 단위 안에서 제어 서비스가 확인한 유사 구현을 따름(패키지·서비스 밖 파일은 같은 업무 경계 안의 위치). 새 외부 의존성·새 패키지 경로가 있거나 확인된 유사 구현이 없는 단위가 하나라도 있으면 high",
	},
	cstore.Verification: {
		Name:   "검증 근거",
		Low:    "바뀐 동작의 필수 업무 시나리오가 같은 변경에서 실행 근거로 충족됨",
		Medium: "시나리오 결과가 같은 변경에 없거나, 실행 근거 없이 받아들인 시나리오가 있음",
	},
}

// ValidationOutcome compares a judgment with the tier a person confirmed for the same case. A case judged high
// only because a perspective was unknown, or whose review stopped, counts as unknown rather than as an
// over-tier.
func ValidationOutcome(judgment *cstore.PullTierJudgment, expected Tier) cstore.TierValidationRowOutcome {
	if judgment.Status == cstore.Stopped || judgment.UnknownOnly {
		return cstore.TierValidationRowOutcomeUnknown
	}
	if judgment.Judged == expected {
		return cstore.Match
	}
	if domain.TierAbove(judgment.Judged, expected) {
		return cstore.Over
	}
	return cstore.Under
}

// TierLabelPrefix starts the label names Milo owns on a pull request; every other label is left as it is.
const TierLabelPrefix = "milo:review-"

// TierLabelName is the label that shows a tier on a pull request.
func TierLabelName(tier Tier) string { return TierLabelPrefix + string(tier) }

// IsTierLabel reports whether a label is one Milo owns.
func IsTierLabel(label string) bool { return strings.HasPrefix(label, TierLabelPrefix) }

// TierCommentMarker marks the one Milo tier comment so it is found and updated in place, and never read as
// human feedback.
const TierCommentMarker = "<!-- milo-review-tier -->"

// PullTaskKinds are the run kinds of pull request tasks. They run outside the profile workflow: reviews and
// re-checks use no round; a conflict resolution or a CI repair counts as one modifying round of its request,
// and an improvement batch counts the rounds of its own points.
var PullTaskKinds = []cstore.RunKind{cstore.RunKindPullReview, cstore.PullCheck, cstore.PullLand, cstore.PullRepair}

// IsPullTask reports whether a run of the kind is a pull request task.
func IsPullTask(kind cstore.RunKind) bool { return slices.Contains(PullTaskKinds, kind) }

// IsWorkflowRun reports whether a run of the kind is workflow work, every kind but the pull request tasks;
// only it travels as a work input to the profile's steps.
func IsWorkflowRun(kind cstore.RunKind) bool { return !IsPullTask(kind) }

// ReviewMode is the project's review-tier processing; a project without one is manual.
func ReviewMode(project *cstore.Project) cstore.ProjectReviewMode {
	if project.ReviewMode == nil {
		return cstore.Manual
	}
	return *project.ReviewMode
}

// AppliesOnCodeCommit reports whether tier processing applies its tiers on the provider: a CodeCommit project
// in apply mode.
func AppliesOnCodeCommit(project *cstore.Project) bool {
	return project.Connection.Provider == cstore.Codecommit && ReviewMode(project) == cstore.Apply
}
