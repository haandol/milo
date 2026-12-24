package reviewdomain

import (
	"strings"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/reviewtier"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

var perspectiveNames = map[cstore.ReviewPerspective]string{
	cstore.Business:     "업무 중요도",
	cstore.Complexity:   "복잡도",
	cstore.Novelty:      "기존 코드와의 차이",
	cstore.Verification: "검증 근거",
}

var categoryNames = map[cstore.FixedCategory]string{
	cstore.Permissions:          "권한·인증·비밀",
	cstore.Instructions:         "실행 지침·하네스",
	cstore.Ci:                   "CI·검사 설정",
	cstore.FixedCategoryPolicy:  "자동화 정책·등급 기준",
	cstore.Contracts:            "ADR 계약",
	cstore.Infrastructure:       "인프라·배포",
	cstore.FixedCategoryStorage: "저장 구조 이전",
}

// StrengthLine is how a judgment shows the project's verification strength beside the verification perspective:
// the kinds its active registered checks declare, and, when a static check or a test is missing, that fact,
// what is missing and what it does to the tier: once a check declares a kind it keeps the perspective above low;
// when none declares one, or the strength was fixed before declarations were recorded, it changes no tier.
func StrengthLine(strength *cstore.VerificationStrength) string {
	kinds := make([]string, len(strength.Kinds))
	for i, kind := range strength.Kinds {
		kinds[i] = string(kind)
	}
	declared := "선언된 검사 종류 없음"
	if len(kinds) > 0 {
		declared = "선언된 종류 " + strings.Join(kinds, ", ")
	}
	if len(strength.Missing) == 0 {
		return "검증 강도: 정적 검사와 테스트 있음 (" + declared + ")"
	}
	missing := make([]string, len(strength.Missing))
	for i, gap := range strength.Missing {
		missing[i] = reviewtier.GapNames[gap]
	}
	effect := "이 표시는 등급을 바꾸지 않습니다."
	switch {
	case domain.StrengthEnforced(strength):
		effect = "검사 종류를 선언한 프로젝트라 검증 근거 관점이 low가 아닙니다."
	case strength.Declared != nil:
		effect = "종류를 선언한 검사가 없어 이 표시는 등급을 바꾸지 않습니다."
	}
	return "검증 강도 부족: 등록 검사에 " + strings.Join(missing, "와 ") + "가 없습니다 (" + declared + "). " + effect
}

const (
	maxLine = 300
	maxBody = 9_000
)

var (
	markdownSpecial = js.MustRegexp("[`*_#[\\]|]", "")
)

// truncate cuts text longer than limit UTF-16 units to limit-1 units and an ellipsis, as the TypeScript does.
func truncate(text string, limit int) string {
	units := jsjson.ToUTF16(text)
	if len(units) <= limit {
		return text
	}
	return jsjson.FromUTF16(units[:limit-1]) + "…"
}

// plain shows untrusted review output and repository text as plain text on one line: it cannot open HTML,
// cannot mention or notify anyone, and cannot fake the Milo marker or headings.
func plain(value string) string {
	line := spaces.ReplaceAll(value, " ")
	line = strings.ReplaceAll(line, "<", "‹")
	line = strings.ReplaceAll(line, ">", "›")
	line = strings.ReplaceAll(line, "@", "@\u200b")
	var b strings.Builder
	last := 0
	for _, m := range markdownSpecial.All(line) {
		b.WriteString(line[last:m[0]])
		b.WriteByte('\\')
		b.WriteString(line[m[0]:m[1]])
		last = m[1]
	}
	b.WriteString(line[last:])
	return truncate(jsjson.Trim(b.String()), maxLine)
}

// Approvals is the required count Milo merges with and the qualified approvals it counted for the judged
// head; Approved is nil while they are not counted.
type Approvals struct {
	Required float64
	Approved *float64
}

func perspectiveResult(judgment *cstore.PullTierJudgment, perspective cstore.ReviewPerspective) cstore.PerspectiveResult {
	switch perspective {
	case cstore.Business:
		return judgment.Perspectives.Business
	case cstore.Complexity:
		return judgment.Perspectives.Complexity
	case cstore.Novelty:
		return judgment.Perspectives.Novelty
	}
	return judgment.Perspectives.Verification
}

func number(value float64) string { return jsjson.FormatNumber(value) }

func first[T any](items []T, n int) []T {
	if len(items) > n {
		return items[:n]
	}
	return items
}

// TierCommentBody is the one Milo comment that shows a pull request's review tier, the reasons per
// perspective, suspected defects, confirmed pre-existing defects, fixed categories, weakening and the required
// approvals. It states that a
// tier is the amount of human review needed, never an approval to merge. With approvals (apply mode) it also
// shows the required count Milo merges with, which the repository's protection may raise, and the qualified
// approvals Milo counted for the judged head, or that they are not counted yet. A notice of Milo's own, such
// as why the provider does not enforce the approvals, follows them.
func TierCommentBody(judgment *cstore.PullTierJudgment, approvals *Approvals, notice *string) string {
	required := judgment.RequiredApprovals
	if approvals != nil {
		required = approvals.Required
	}
	lines := []string{
		reviewtier.TierCommentMarker,
		"## Milo 리뷰 등급: " + string(judgment.Tier) + " · 필요 사람 승인 " + number(required) + "명",
		"",
	}
	if approvals != nil {
		if approvals.Approved == nil {
			lines = append(lines, "현재 자격 승인: 아직 세지 않았습니다.")
		} else {
			lines = append(lines, "현재 자격 승인: "+number(*approvals.Approved)+"/"+number(required)+"명")
		}
		lines = append(lines, "")
	}
	if notice != nil && *notice != "" {
		lines = append(lines, *notice, "")
	}
	rubric := "활성 기준 없음"
	if judgment.Rubric != nil {
		rubric = plain(judgment.Rubric.ID) + "@" + number(judgment.Rubric.Revision)
	}
	head := jsjson.ToUTF16(judgment.HeadSHA)
	lines = append(lines,
		"리뷰 등급은 병합 전에 필요한 사람 리뷰의 양이며 병합 승인이 아닙니다.",
		"판정 대상 head: `"+jsjson.FromUTF16(first(head, 12))+"` · 등급 기준: "+rubric,
	)
	if judgment.Weakening.Weakens {
		lines = append(lines, "", "**약화 변경 — 수동 병합 필요.** Milo는 이 PR을 병합하지 않습니다.")
	}
	if judgment.Floor != nil && judgment.Floor.Tier == judgment.Tier && judgment.Judged != judgment.Tier {
		lines = append(lines, "", "사람이 등급을 "+string(judgment.Floor.Tier)+"로 올렸습니다 (판정 "+string(judgment.Judged)+").")
	}
	lines = append(lines, "", "### 관점별 근거")
	for _, perspective := range reviewtier.Perspectives {
		result := perspectiveResult(judgment, perspective)
		reasons := first(append(append([]string{}, result.Conditions...), result.Reasons...), 4)
		shown := make([]string, len(reasons))
		for i, reason := range reasons {
			shown[i] = plain(reason)
		}
		line := "- " + perspectiveNames[perspective] + ": " + string(result.Tier)
		if len(shown) > 0 {
			line += " — " + strings.Join(shown, " / ")
		}
		lines = append(lines, line)
		if perspective == cstore.Verification && judgment.VerificationStrength != nil {
			lines = append(lines, "  - "+StrengthLine(judgment.VerificationStrength))
		}
	}
	if len(judgment.Fixed) > 0 {
		lines = append(lines, "", "### 고정 상향 범주")
		for _, item := range judgment.Fixed {
			line := "- " + categoryNames[item.Category]
			if len(item.Paths) > 0 {
				paths := first(item.Paths, 10)
				shown := make([]string, len(paths))
				for i, path := range paths {
					shown[i] = plain(path)
				}
				line += ": " + strings.Join(shown, ", ")
			}
			lines = append(lines, line)
		}
	}
	if judgment.Weakening.Weakens {
		lines = append(lines, "", "### 약화 근거")
		for _, reason := range first(judgment.Weakening.Reasons, 10) {
			lines = append(lines, "- "+plain(reason))
		}
	}
	if len(judgment.Defects) > 0 {
		lines = append(lines, "", "### 결함 의심")
		for _, defect := range first(judgment.Defects, 20) {
			line := "- " + plain(defect.Summary)
			if defect.Path != nil && *defect.Path != "" {
				line += " (" + plain(*defect.Path) + ")"
			}
			if defect.PreExisting != nil && *defect.PreExisting {
				line += " — 기존 결함 표시를 기준 커밋에서 확인하지 못했습니다."
			}
			lines = append(lines, line)
		}
	}
	if len(judgment.PreExistingDefects) > 0 {
		lines = append(lines, "", "### 기존 결함", "이 변경 전부터 기준 커밋에 있던 결함입니다. 등급을 바꾸지 않습니다.")
		for _, defect := range first(judgment.PreExistingDefects, 20) {
			line := "- " + plain(defect.Summary)
			if defect.Path != nil && *defect.Path != "" {
				line += " (" + plain(*defect.Path) + ")"
			}
			lines = append(lines, line)
		}
	}
	if len(judgment.Reasons) > 0 {
		lines = append(lines, "", "### 판정 이유")
		for _, reason := range first(judgment.Reasons, 10) {
			lines = append(lines, "- "+plain(reason))
		}
	}
	return truncate(strings.Join(lines, "\n"), maxBody)
}

// UntieredCommentBody is the Milo comment of a pull request Milo has shown no tier on, while its current
// change has none: it exists so a notice of Milo's own, such as why the provider does not enforce approvals,
// reaches the pull request before any tier does, and without the notice it says only that no tier applies
// yet. It names no tier, reason or person.
func UntieredCommentBody(notice *string) string {
	lines := []string{
		reviewtier.TierCommentMarker,
		"## Milo 리뷰 등급: 판정 없음",
		"",
		"현재 변경에는 아직 Milo가 정한 리뷰 등급이 없습니다.",
		"등급이 정해질 때까지 Milo는 이 PR을 병합하지 않습니다.",
	}
	if notice != nil && *notice != "" {
		lines = append(lines, "", *notice)
	}
	return strings.Join(lines, "\n")
}

// InvalidatedCommentBody is the Milo comment once no tier applies to the current state: an earlier tier is
// withdrawn, never left to stand for code that was not reviewed. A notice of Milo's own follows on a line of
// its own.
func InvalidatedCommentBody(reason string, notice *string) string {
	lines := []string{
		reviewtier.TierCommentMarker,
		"## Milo 리뷰 등급: 판정 없음",
		"",
		"이전에 표시한 등급은 현재 변경에 적용되지 않습니다. " + plain(reason),
		"등급이 다시 정해질 때까지 Milo는 이 PR을 병합하지 않습니다.",
	}
	if notice != nil && *notice != "" {
		lines = append(lines, "", *notice)
	}
	return strings.Join(lines, "\n")
}
