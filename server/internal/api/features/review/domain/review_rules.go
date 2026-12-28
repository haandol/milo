package reviewdomain

import (
	"encoding/json"
	"slices"
	"strings"

	"github.com/haandol/milo/server/internal/connectors/source"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/reviewtier"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// ValidationDeadlineMS bounds one rubric validation.
const ValidationDeadlineMS = 30 * 60 * 1000

// The reasons and notices Milo shows about review tiers.
const (
	// ReviewAgain is the one reason Milo's withdrawn tier comment gives while a pull request is reviewed
	// again. A review that then stops keeps its reason on Milo's screen only, so the provider sees a single
	// withdrawal.
	ReviewAgain = "변경·대상 또는 판정 입력이 바뀌어 다시 리뷰합니다."
	// BootstrapUntiered is why a bootstrap change's pull request gets no tier, re-check, review or merge.
	BootstrapUntiered = "부트스트랩 PR은 리뷰 등급과 Milo 병합 대상이 아니며 사람이 검토·병합합니다."
	// CanaryUnmerged is why Milo never merges a pull request of the factory canary's work.
	CanaryUnmerged = "팩토리 카나리의 PR은 Milo가 병합하지 않고 판정 뒤 닫습니다."
	// IntegrateFirst is why a head Milo is about to integrate its target into is neither re-checked nor
	// reviewed yet.
	IntegrateFirst = "대상 브랜치를 통합한 뒤 리뷰합니다."
	// MergeUnclear is why Milo sends no merge of a head while an earlier merge of it may still land.
	MergeUnclear = "이전 병합 요청의 실제 결과를 원격 조회로 먼저 확인해야 합니다."
	// TierUnprotected is why Milo does not merge a GitHub pull request whose branch protection requires fewer
	// approvals than its tier: nothing would stop the merge of an approval withdrawn after Milo counted it.
	TierUnprotected = "저장소 보호 규칙의 필요 승인 수가 이 등급의 필요 승인 수보다 적어 Milo가 병합하지 않습니다. 보호 규칙의 필요 승인 수를 등급만큼 올리거나 사람이 직접 병합해야 합니다."
	// ManualOnly is why Milo's tier comment says no tier applies once the project moved to manual review.
	ManualOnly = "처리 모드가 수동 검토로 바뀌어 등급과 근거는 Milo 화면에만 표시합니다."
	// RuleDiffers is why Milo does not merge a CodeCommit pull request whose approval rule is not exactly
	// the one Milo set.
	RuleDiffers = "CodeCommit 승인 규칙이 없거나 현재 등급·자격과 다르거나 재정의되었습니다."
	// NoActiveReviewer is why Milo does not request reviews or merge in a CodeCommit project in apply mode
	// that has no active reviewer.
	NoActiveReviewer = "활성 프로젝트 리뷰어가 없어, 리뷰어가 다시 등록될 때까지 Milo가 CodeCommit 리뷰 요청과 병합을 멈춥니다."
	// NoReconciler is why Milo does not process a pull request no enabled member may reconcile.
	NoReconciler = "이 PR을 처리할 권한이 있는 구성원이 없어 Milo가 등급 처리와 병합을 멈춥니다. 요청자나 요청 담당자의 작업 권한, 또는 프로젝트 관리자가 다시 생기면 다음 조정에서 이어 갑니다."
	// NoAdministrator is why Milo neither merges nor lands a pull request of an apply-mode project without an
	// enabled administrator, whose authority its merge, required CI re-runs, CI repair rounds and target
	// integration run under.
	NoAdministrator = "활성 프로젝트 관리자가 없어 Milo가 이 PR의 병합과 마무리(필수 CI 재실행·CI 수정 라운드·대상 브랜치 통합)를 멈춥니다. 프로젝트 관리자가 다시 생기면 다음 조정에서 이어 갑니다."
	// Unenforced is why the provider enforces no approval for a direct merge of a head that has no Milo rule.
	Unenforced = "활성 프로젝트 리뷰어도 Milo의 승인 규칙도 없어 이 head에는 CodeCommit 승인 규칙을 둘 수 없습니다. 리뷰어가 다시 등록될 때까지 직접 병합에는 저장소 규칙만 적용되며, Milo는 이 PR을 병합하지 않습니다."
)

// Tiers are the review tiers, lowest first.
var Tiers = []cstore.PullTierLabel{cstore.PullTierLabelLow, cstore.PullTierLabelMedium, cstore.PullTierLabelHigh}

// DraftFixedPaths are the repository locations every drafted rubric names for its fixed categories; built-in
// locations always apply. The factory definition holds the work prompt template, the checks and the required
// CI.
func DraftFixedPaths() cstore.TierRubricFixedPaths {
	return cstore.TierRubricFixedPaths{
		Permissions:    []string{},
		Instructions:   []string{"AGENTS.md", "**/AGENTS.md", "DESIGN.md", domain.FactoryPath},
		Ci:             []string{".github/**", domain.FactoryPath},
		Policy:         []string{},
		Contracts:      []string{"docs/adr/**"},
		Infrastructure: []string{},
		Storage:        []string{},
	}
}

// DraftExcluded are the paths a drafted fast lane leaves out.
func DraftExcluded() []string {
	return []string{".github/**", "docs/adr/**", "AGENTS.md", "DESIGN.md", domain.FactoryPath}
}

// Again reports whether a sequenced tier write key follows a confirmed write of the same decision: the effect
// was withdrawn or found gone since, or only Milo's record of it was lost, so a read decides whether it is
// written again.
func Again(key string) bool { return !strings.HasSuffix(key, ":1") }

// MiloHeads are the heads Milo published on a pull request's branch.
func MiloHeads(pull *cstore.PullsClass) []string {
	if pull.PublishedHeads != nil {
		return pull.PublishedHeads
	}
	if pull.PublishedHeadSHA != nil && *pull.PublishedHeadSHA != "" {
		return []string{*pull.PublishedHeadSHA}
	}
	return []string{}
}

// Lines is a pull request's changed lines: added plus deleted, over its files.
func Lines(remote *cstore.RemotePull) float64 {
	sum := 0.0
	for _, file := range remote.Files {
		sum += file.Additions + file.Deletions
	}
	return sum
}

// SameSet reports whether two lists hold the same distinct items, as many of them and every item of left in
// right.
func SameSet(left, right []string) bool {
	distinct := func(items []string) int {
		seen := map[string]bool{}
		for _, item := range items {
			seen[item] = true
		}
		return len(seen)
	}
	if distinct(left) != distinct(right) {
		return false
	}
	for _, item := range left {
		if !slices.Contains(right, item) {
			return false
		}
	}
	return true
}

// RequestShown reports whether a provider read shows Milo's request of identities for required approvals in
// place: every one is requested or has reviewed, and on CodeCommit Milo's approval rule needs exactly that
// count from exactly them.
func RequestShown(state *source.PullReviewState, codecommit bool, required int, identities []string) bool {
	for _, identity := range identities {
		reached := slices.Contains(state.Requested, identity) ||
			slices.ContainsFunc(state.Reviews, func(review source.PullReview) bool { return review.Identity == identity })
		if !reached {
			return false
		}
	}
	return !codecommit ||
		(state.Rule != nil && state.Rule.Required == required && SameSet(state.Rule.Members, identities))
}

// RuleBasis is the judgment a rule write of Milo's was made for; At is nil for a hold of a head not judged yet.
type RuleBasis struct {
	Tier        cstore.PullTierLabel
	Fingerprint string
	At          *float64
}

// Unvoided reports whether Milo's record of its CodeCommit rule for a head, written for basis, clears the
// voided mark of the stored pull request current: a rule of the high tier's count holds the head whatever
// judgment it was written for, and a rule of the judgment current still holds is the head's judged rule, so
// either clears the mark. A judgment a rubric change voided while its rule was on the way is no longer held,
// and then the mark stays, so the next control pass holds the head until it is judged again. Without a mark
// there is nothing to clear.
func Unvoided(current *cstore.PullsClass, basis RuleBasis) bool {
	if voided, ok := current.VoidedRuleHeadSHA.Get(); !ok || voided == "" {
		return false
	}
	judgment, ok := current.TierJudgment.Get()
	judged := ok && basis.At != nil && judgment.At == *basis.At && judgment.Fingerprint == basis.Fingerprint
	return basis.Tier == cstore.PullTierLabelHigh || judged
}

// ApplyUnconfirmed is why apply mode cannot request reviews or merge on a connection now: the CI read,
// reviewer request and approval read, and conditional merge capabilities it needs that are not confirmed.
// Empty while all three are. The mode stays as it is; Milo resumes once all three are confirmed again.
func ApplyUnconfirmed(capabilities *cstore.Capabilities) string {
	var missing []string
	if capabilities.Checks == nil || !*capabilities.Checks {
		missing = append(missing, "CI 조회")
	}
	if review, ok := capabilities.Review.Get(); !ok || !review {
		missing = append(missing, "리뷰어 요청과 승인 확인")
	}
	if capabilities.Merge == nil || !*capabilities.Merge {
		missing = append(missing, "조건부 병합")
	}
	if len(missing) == 0 {
		return ""
	}
	return "연결의 " + strings.Join(missing, "·") + " 능력이 확인되지 않아, 다시 확인될 때까지 Milo가 리뷰 요청과 병합을 멈춥니다."
}

var (
	unenforced  = Unenforced
	reviewAgain = ReviewAgain
)

// Untiered are the digests of the Milo comment of a pull request Milo has shown no tier on, with and without
// Unenforced (see UntieredCommentBody): such a comment carries nothing a withdrawal must keep.
var Untiered = []string{hash(UntieredCommentBody(nil)), hash(UntieredCommentBody(&unenforced))}

// NoticeOnly are the digests of the Milo comments showing no tier whose notice alone can go out of date while
// the pull request's state stays, by whether they carry Unenforced: the comment with the notice alone, and
// the withdrawal a stopped review or a new head's review wrote.
var NoticeOnly = struct{ With, Without []string }{
	With:    []string{hash(UntieredCommentBody(&unenforced)), hash(InvalidatedCommentBody(reviewAgain, &unenforced))},
	Without: []string{hash(UntieredCommentBody(nil)), hash(InvalidatedCommentBody(reviewAgain, nil))},
}

// HoldsTierWrites reports whether Milo still records a tier label, a showing tier comment, a review request
// for the current head, or reviewer requests and an approval rule an earlier head left on the provider on a
// pull request that is not merged: what a processing mode may have to withdraw from it.
func HoldsTierWrites(pull *cstore.PullsClass) bool {
	if pull.Remote.State == cstore.RemotePullStateMerged {
		return false
	}
	_, request := pull.ReviewRequest.Get()
	_, provider := pull.ProviderReview.Get()
	label, labelled := pull.TierLabel.Get()
	comment, commented := pull.TierComment.Get()
	return request || provider || (labelled && label != "") || (commented && comment.Shows != nil && *comment.Shows)
}

// UnderTierRecord is what validations of a project's revisions judged under: the cases, which every later
// validation includes, and the rubric contents of the revisions that recorded them, which never activate.
type UnderTierRecord struct {
	Cases    []string
	Contents []string
}

// RubricContent is the content of a rubric whatever the order of its keys and lists: revisions of equal
// content judge every pull request to the same tier (list order only picks which satisfied fast lane is
// named). The rubric is its JSON; none (empty or null) has the content of null.
func RubricContent(rubric json.RawMessage) string { return rubricContent(tree(rubric)) }

func rubricContent(rubric any) string {
	var canonical func(value any) any
	canonical = func(value any) any {
		switch v := value.(type) {
		case []any:
			items := make([]any, len(v))
			texts := make(map[int]string, len(v))
			order := make([]int, len(v))
			for i, item := range v {
				items[i] = canonical(item)
				texts[i] = string(jsjson.MustStringify(items[i]))
				order[i] = i
			}
			slices.SortStableFunc(order, func(a, b int) int { return js.CompareUTF16(texts[a], texts[b]) })
			sorted := make([]any, len(v))
			for i, at := range order {
				sorted[i] = items[at]
			}
			return sorted
		case *jsjson.Object:
			if v == nil {
				return nil
			}
			keys := slices.Clone(v.Keys())
			slices.SortStableFunc(keys, js.CompareUTF16)
			sorted := jsjson.NewObject()
			for _, key := range keys {
				element, _ := v.Get(key)
				sorted.Set(key, canonical(element))
			}
			return sorted
		}
		return value
	}
	return hash(canonical(orNull(rubric)))
}

func stringsOf(value any) []string {
	items, _ := value.([]any)
	found := make([]string, 0, len(items))
	for _, item := range items {
		text, _ := item.(string)
		found = append(found, text)
	}
	return found
}

// Revalidation refuses validating a policy revision (its JSON as stored) that recorded an under-tier, or whose
// content equals one that did (only a changed revision is validated), with Conflict; and a validation without
// every case that recorded an under-tier in the project or without every case of an earlier validation that
// left unknown outcomes, with InvalidInput.
func Revalidation(policy json.RawMessage, exampleIDs []string, record UnderTierRecord) error {
	value := tree(policy)
	if jsjson.Truthy(member(value, "underTier")) ||
		slices.Contains(record.Contents, rubricContent(member(value, "rubric"))) {
		return domain.NewError(domain.Conflict)
	}
	for _, id := range append(stringsOf(member(value, "unknownCases")), record.Cases...) {
		if !slices.Contains(exampleIDs, id) {
			return domain.NewError(domain.InvalidInput)
		}
	}
	return nil
}

// ActivationProblems are why a rubric revision (the policy's JSON as stored) cannot be activated yet, given
// the project's under-tier record; none when it can. A management screen shows exactly these reasons.
func ActivationProblems(policy json.RawMessage, record UnderTierRecord) []string {
	value := tree(policy)
	rubric := orNull(member(value, "rubric"))
	problems := []string{}
	if jsjson.Truthy(member(value, "underTier")) {
		problems = append(problems, "과소 등급이 기록된 개정은 활성화하지 않습니다. 새 개정으로 다시 검증하세요.")
	} else if slices.Contains(record.Contents, rubricContent(rubric)) {
		problems = append(problems, "과소 등급이 기록된 개정과 내용이 같은 기준은 활성화하지 않습니다. 기준을 바꾼 새 개정으로 검증하세요.")
	}
	validation, _ := member(value, "validation").([]any)
	for _, id := range record.Cases {
		if !slices.ContainsFunc(validation, func(row any) bool { return member(row, "exampleId") == id }) {
			problems = append(problems, "과소 등급이 기록된 사례를 모두 포함한 검증이 아닙니다.")
			break
		}
	}
	if !jsjson.Truthy(rubric) {
		problems = append(problems, "등급 기준이 없거나 필수 항목이 빠졌습니다.")
	} else if _, err := reviewtier.ParseTierRubric(jsjson.MustStringify(rubric)); err != nil {
		problems = append(problems, "등급 기준이 없거나 필수 항목이 빠졌습니다.")
	}
	if digest, _ := member(value, "validatedRulesDigest").(string); digest != hash(rubric) {
		problems = append(problems, "현재 기준으로 검증하지 않았습니다.")
	}
	if !jsjson.Truthy(member(value, "validatedReview")) {
		problems = append(problems, "검증에 쓴 리뷰 작업 개정이 없습니다.")
	}
	var rows []*jsjson.Object
	for _, row := range validation {
		if object, ok := row.(*jsjson.Object); ok && object.Has("outcome") && object.Has("judged") {
			rows = append(rows, object)
		}
	}
	if len(rows) != len(validation) || len(rows) == 0 {
		problems = append(problems, "등급 검증 결과가 없습니다.")
	}
	field := func(row *jsjson.Object, key string) any { value, _ := row.Get(key); return value }
	lanes, _ := member(rubric, "fastLanes").([]any)
	var judgeable []string
	if len(lanes) > 0 {
		judgeable = append(judgeable, "low")
	}
	for _, tier := range append(judgeable, "medium", "high") {
		if !slices.ContainsFunc(rows, func(row *jsjson.Object) bool { return field(row, "expected") == tier }) {
			problems = append(problems, tier+"로 확인한 검증 사례가 없습니다.")
		}
	}
	// A fast lane is what merges without a person, so its low path must have judged a confirmed low case low.
	if len(lanes) > 0 && !slices.ContainsFunc(rows, func(row *jsjson.Object) bool {
		return field(row, "expected") == "low" && field(row, "judged") == "low"
	}) {
		problems = append(problems, "low로 확인한 검증 사례 중 low로 판정한 사례가 없습니다.")
	}
	if slices.ContainsFunc(rows, func(row *jsjson.Object) bool { return field(row, "outcome") == "under" }) {
		problems = append(problems, "과소 등급 사례가 있습니다.")
	}
	if slices.ContainsFunc(rows, func(row *jsjson.Object) bool { return field(row, "outcome") == "unknown" }) {
		problems = append(problems, "미확인 사례가 있습니다.")
	}
	return problems
}

// Boundaries are the business boundaries an example's files touch under the adopted model, and its files the
// model does not map.
type Boundaries struct {
	Contexts []string
	Unmapped []string
}

func wellFormed(values []string) []string {
	formed := make([]string, len(values))
	for i, value := range values {
		formed[i] = jsjson.WellFormed(value)
	}
	return formed
}

func maxOf(values []float64) float64 {
	if len(values) == 0 {
		return 0
	}
	return slices.Max(values)
}

// DeriveRubric drafts a rubric from tier-marked examples: the complexity bounds of the low and medium
// examples, a fast lane covering the low examples' paths, and the fixed-category locations every rubric names.
// The business boundary counts are the examples' own when the adopted model maps every file of them, else
// defaults. The rationale shows every numeric condition with the examples' actual values and says which are
// defaults. A draft the rubric rules refuse (such as a lane whose change type is empty) is InvalidInput.
func DeriveRubric(examples []cstore.Example, ontologyEnabled bool, boundariesOf func(*cstore.Example) Boundaries) (cstore.TierRubric, string, error) {
	tierOf := func(example *cstore.Example) cstore.PullTierLabel {
		if example.Tier == nil {
			return ""
		}
		return *example.Tier
	}
	var low, medium []*cstore.Example
	boundaries := map[string]Boundaries{}
	for i := range examples {
		example := &examples[i]
		if tierOf(example) == cstore.PullTierLabelLow {
			low = append(low, example)
		}
		if tierOf(example) != cstore.PullTierLabelHigh {
			medium = append(medium, example)
		}
		boundaries[example.ID] = boundariesOf(example)
	}
	measure := func(group []*cstore.Example, of func(*cstore.Example) float64) float64 {
		values := make([]float64, len(group))
		for i, example := range group {
			values[i] = of(example)
		}
		return maxOf(values)
	}
	linesOf := func(example *cstore.Example) float64 { return Lines(&example.Remote) }
	filesOf := func(example *cstore.Example) float64 { return float64(len(example.Remote.Files)) }
	lowLines := measure(low, linesOf)
	lowFiles := measure(low, filesOf)
	mediumLines := max(lowLines, measure(medium, linesOf))
	mediumFiles := max(lowFiles, measure(medium, filesOf))
	unmapped := func(example *cstore.Example) bool { return len(boundaries[example.ID].Unmapped) > 0 }
	// The most boundaries an example of group touches; false when the model leaves one unmapped.
	counted := func(group []*cstore.Example) (float64, bool) {
		if slices.ContainsFunc(group, unmapped) {
			return 0, false
		}
		return measure(group, func(example *cstore.Example) float64 {
			return float64(len(boundaries[example.ID].Contexts))
		}), true
	}
	lowCounted, lowKnown := counted(low)
	mediumCounted, mediumKnown := counted(medium)
	lowContexts := 1.0
	if lowKnown {
		lowContexts = lowCounted
	}
	mediumContexts := 2.0
	if mediumKnown {
		mediumContexts = mediumCounted
	}
	mediumContexts = max(lowContexts, mediumContexts)
	laneLines := max(1, lowLines)
	laneFiles := max(1, lowFiles)
	rubric := cstore.TierRubric{
		Business: cstore.TierRubricBusiness{CoreContexts: []string{}, CoreRules: []string{}},
		Complexity: cstore.TierRubricComplexity{
			Low:    cstore.TierBound{MaxLines: lowLines, MaxFiles: lowFiles, MaxContexts: lowContexts},
			Medium: cstore.TierBound{MaxLines: mediumLines, MaxFiles: mediumFiles, MaxContexts: mediumContexts},
		},
		FixedPaths: DraftFixedPaths(),
		ExtraHigh:  []cstore.TierRubricExtraHigh{},
		FastLanes:  []cstore.FastLane{},
	}
	if len(low) > 0 {
		var paths, explanations []string
		seen := map[string]bool{}
		for _, example := range low {
			explanations = append(explanations, example.Explanation)
			for _, file := range example.Remote.Files {
				if !seen[file.Path] {
					seen[file.Path] = true
					paths = append(paths, file.Path)
				}
			}
		}
		changeType := jsjson.ToUTF16(strings.Join(explanations, " / "))
		rubric.FastLanes = append(rubric.FastLanes, cstore.FastLane{
			Name:             "low-examples",
			MaxLines:         laneLines,
			MaxFiles:         laneFiles,
			AllowedPaths:     append([]string{}, paths...),
			ExcludedPaths:    DraftExcluded(),
			Purpose:          low[0].Explanation,
			MaxImportance:    cstore.MaxImportanceLow,
			RequiresOntology: ontologyEnabled,
			ChangeType:       jsjson.FromUTF16(first(changeType, 500)),
			AllowedEffects:   []cstore.FastLaneAllowedEffect{cstore.FastLaneAllowedEffectDocumentation},
		})
	}
	// The rubric rules read the draft as JSON, where a lone surrogate (a change type cut inside a pair) is one
	// replacement character, as long as it was.
	checked := rubric
	checked.FastLanes = slices.Clone(rubric.FastLanes)
	for i := range checked.FastLanes {
		lane := &checked.FastLanes[i]
		lane.ChangeType, lane.Purpose = jsjson.WellFormed(lane.ChangeType), jsjson.WellFormed(lane.Purpose)
		lane.AllowedPaths = wellFormed(lane.AllowedPaths)
	}
	raw, err := json.Marshal(checked)
	if err != nil {
		return cstore.TierRubric{}, "", err
	}
	if _, err = reviewtier.ParseTierRubric(raw); err != nil {
		return cstore.TierRubric{}, "", err
	}
	var counts []string
	for _, tier := range Tiers {
		n := 0
		for i := range examples {
			if tierOf(&examples[i]) == tier {
				n++
			}
		}
		counts = append(counts, string(tier)+" "+number(float64(n))+"개")
	}
	measured := make([]string, len(examples))
	for i := range examples {
		example := &examples[i]
		b := boundaries[example.ID]
		touched := "업무 경계 미확인 (" + strings.Join(b.Unmapped, ", ") + ")"
		if len(b.Unmapped) == 0 {
			touched = "업무 경계 " + number(float64(len(b.Contexts))) + "개"
			if len(b.Contexts) > 0 {
				touched += " (" + strings.Join(b.Contexts, ", ") + ")"
			}
		}
		measured[i] = "#" + example.Remote.RemoteID + " " + string(tierOf(example)) + ": " + number(Lines(&example.Remote)) +
			"행 · " + number(float64(len(example.Remote.Files))) + "개 파일 · " + touched
	}
	var defaults []string
	if !lowKnown {
		defaults = append(defaults, "low "+number(lowContexts))
	}
	if !mediumKnown {
		defaults = append(defaults, "medium "+number(mediumContexts))
	}
	lane := "low 예시가 없어 바로 머지 범주가 없으며 low를 판정하지 않습니다."
	if len(low) > 0 {
		lane = "바로 머지 범주 low-examples: 최대 " + number(laneLines) + "행 · " + number(laneFiles) + "개 파일 — low 예시의 최댓값"
		if laneLines != lowLines || laneFiles != lowFiles {
			lane += "은 " + number(lowLines) + "행 · " + number(lowFiles) + "개 파일이며 범주 조건은 1 이상입니다."
		} else {
			lane += "."
		}
		lane += " 경로는 low 예시가 바꾼 파일이며, 허용 영향은 기본값(documentation)이므로 검토해야 합니다."
	}
	rationale := []string{
		"마킹 예시 " + strings.Join(counts, ", ") + "에서 만들었습니다.",
		"예시별 실제 수치: " + strings.Join(measured, "; ") + ".",
		"복잡도 low: 최대 " + number(lowLines) + "행 · " + number(lowFiles) + "개 파일 · 업무 경계 " + number(lowContexts) + "개 — low 예시의 최댓값.",
		"복잡도 medium: 최대 " + number(mediumLines) + "행 · " + number(mediumFiles) + "개 파일 · 업무 경계 " + number(mediumContexts) + "개 — low·medium 예시의 최댓값.",
	}
	if len(defaults) > 0 {
		var unmappedMedium []string
		for _, example := range medium {
			if unmapped(example) {
				unmappedMedium = append(unmappedMedium, "#"+example.Remote.RemoteID)
			}
		}
		rationale = append(rationale, "업무 경계 수는 예시의 파일을 업무 경계에 대응시키지 못해 기본값("+strings.Join(defaults, ", ")+")입니다: "+
			strings.Join(unmappedMedium, ", ")+".")
	}
	rationale = append(rationale, lane, "고정 상향 위치는 기본값이므로 검토해야 합니다.")
	return rubric, strings.Join(rationale, " "), nil
}
