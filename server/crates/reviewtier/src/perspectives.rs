//! What the control service establishes for each perspective on its own, and how the review's judgment joins it.

use cstore::{
    Importance, PerspectiveResult, PerspectiveReview, PullReview, PullTierBasis, PullTierJudgmentPerspectives,
    ReviewPerspective, TierFacts, TierFactsSimilarUnitStatus, VerificationGap,
};
use jsjson::format_number;

use crate::lanes::{Size, checked_problems, effects, structural};
use crate::{Tier, higher_tier};

/// What the control service established for one perspective.
struct Finding {
    tier: Importance,
    reasons: Vec<String>,
    conditions: Vec<String>,
}

impl Finding {
    fn new(tier: Importance, reasons: Vec<String>, conditions: Vec<String>) -> Finding {
        Finding { tier, reasons, conditions }
    }

    fn unknown(reason: String) -> Finding {
        Finding::new(Importance::Unknown, vec![reason], Vec::new())
    }

    /// A high the control service found holds whatever the review says. Otherwise the perspective needs the review's
    /// own judgment: a missing one, or an unknown on either side, leaves it unknown; of two known ones the higher
    /// counts.
    fn joined(mut self, review: Option<&PerspectiveReview>) -> PerspectiveResult {
        let tier = match (self.tier, review) {
            (Importance::High, _) => Importance::High,
            (_, None) => {
                self.reasons.push("리뷰 출력에 이 관점의 판정이 없습니다.".to_owned());
                Importance::Unknown
            }
            (tier, Some(review)) => higher(tier, review.tier),
        };
        let mut result = PerspectiveResult {
            reasons: self.reasons,
            conditions: self.conditions,
            ..PerspectiveResult::new(tier)
        };
        if let Some(review) = review {
            result.reasons.extend_from_slice(&review.reasons);
            result.evidence = review.evidence.clone();
        }
        result
    }
}

/// The tier a perspective is judged; None while it is unknown.
pub fn known_tier(tier: Importance) -> Option<Tier> {
    match tier {
        Importance::Low => Some(Tier::Low),
        Importance::Medium => Some(Tier::Medium),
        Importance::High => Some(Tier::High),
        Importance::Unknown => None,
    }
}

fn higher(a: Importance, b: Importance) -> Importance {
    match known_tier(a).zip(known_tier(b)).map(|(a, b)| higher_tier(a, b)) {
        Some(Tier::Low) => Importance::Low,
        Some(Tier::Medium) => Importance::Medium,
        Some(Tier::High) => Importance::High,
        None => Importance::Unknown,
    }
}

/// Judges every perspective. `importance` is that of the business elements the change touches.
pub fn judge_perspectives(basis: &PullTierBasis, importance: Importance) -> PullTierJudgmentPerspectives {
    let review = |perspective| reviewed(basis.assessment.as_ref(), perspective);
    let novelty_review = review(ReviewPerspective::Novelty);
    PullTierJudgmentPerspectives {
        business: business(basis, importance).joined(review(ReviewPerspective::Business)),
        complexity: complexity(basis).joined(review(ReviewPerspective::Complexity)),
        novelty: novelty(basis, novelty_review).joined(novelty_review),
        verification: verification(&basis.facts).joined(review(ReviewPerspective::Verification)),
    }
}

/// The review's judgment of a perspective. Two judgments for one perspective are ambiguous, so neither counts.
fn reviewed(assessment: Option<&PullReview>, perspective: ReviewPerspective) -> Option<&PerspectiveReview> {
    let mut judgments = assessment?.perspectives.iter().filter(|item| item.perspective == perspective);
    judgments.next().filter(|_| judgments.next().is_none())
}

/// A diff-based perspective of a diff that was not read completely, naming the failed read when the snapshots could not
/// be read at all.
fn unread(facts: &TierFacts) -> Finding {
    Finding::unknown(facts.unread.clone().unwrap_or_else(|| "변경 전체를 확인하지 못했습니다.".to_owned()))
}

/// The touched core contexts and rules, or else the importance of what the change touches.
fn business(basis: &PullTierBasis, importance: Importance) -> Finding {
    let facts = &basis.facts;
    let touched = &facts.boundaries;
    if !facts.complete {
        return unread(facts);
    }
    if !touched.unmapped.is_empty() {
        return Finding::unknown(format!("업무 경계 근거가 없는 파일: {}", touched.unmapped.join(", ")));
    }
    if let Some(active) = &basis.rubric {
        let core = &active.rubric.business;
        let contexts = touched.contexts.iter().filter(|context| core.core_contexts.contains(context));
        let rules = touched.rules.iter().filter(|rule| core.core_rules.contains(rule));
        let changed: Vec<&str> = contexts.chain(rules).map(String::as_str).collect();
        if !changed.is_empty() {
            return Finding::new(
                Importance::High,
                vec![format!("핵심 업무 경계·규칙을 바꿉니다: {}", changed.join(", "))],
                vec!["핵심 업무 경계·규칙에 닿으면 high".to_owned()],
            );
        }
    }
    let mut reasons = Vec::new();
    if importance == Importance::Unknown {
        reasons.push("닿는 업무 요소의 중요도를 확인하지 못했습니다.".to_owned());
    }
    let contexts = or_text(touched.contexts.join(", "), "없음");
    let source = match touched.importance {
        Importance::Unknown if importance != Importance::Unknown => " (리뷰 근거)",
        _ => "",
    };
    Finding::new(importance, reasons, vec![format!("닿는 업무 경계 {contexts} · 중요도 {importance}{source}")])
}

fn or_text(text: String, fallback: &str) -> String {
    if text.is_empty() { fallback.to_owned() } else { text }
}

/// The diff's size against the rubric's bounds, and its special or structural changes.
fn complexity(basis: &PullTierBasis) -> Finding {
    let facts = &basis.facts;
    if !facts.complete {
        return unread(facts);
    }
    let Some(active) = &basis.rubric else {
        return Finding::unknown("활성 기준이 없어 규모 조건을 확인할 수 없습니다.".to_owned());
    };
    let (low, medium) = (&active.rubric.complexity.low, &active.rubric.complexity.medium);
    let size = Size::of(facts);
    let measures = [
        ("변경 행", size.lines, low.max_lines, medium.max_lines),
        ("변경 파일", size.files, low.max_files, medium.max_files),
        ("업무 경계", facts.boundaries.contexts.len() as f64, low.max_contexts, medium.max_contexts),
    ];
    let mut conditions: Vec<String> = measures
        .iter()
        .map(|(name, value, low, medium)| {
            let [value, low, medium] = [value, low, medium].map(|number| format_number(*number));
            format!("{name} {value} (low ≤ {low}, medium ≤ {medium})")
        })
        .collect();
    if let Some(added) = facts.added_tests.as_ref().filter(|added| !added.paths.is_empty()) {
        conditions.push(format!(
            "새 테스트 파일 {}개({}행)는 규모에 세지 않음",
            added.paths.len(),
            format_number(added.lines)
        ));
    }
    if measures.iter().any(|(_, value, _, medium)| value > medium) {
        return Finding::new(Importance::High, vec!["변경 규모가 medium 조건을 넘습니다.".to_owned()], conditions);
    }
    let mut reasons = Vec::new();
    if !facts.special.is_empty() {
        let files: Vec<String> =
            facts.special.iter().map(|file| format!("{} ({})", file.path, file.kind)).collect();
        reasons.push(format!("특수 변경: {}", files.join(", ")));
    }
    let changes: Vec<&str> = effects(basis.assessment.as_ref())
        .iter()
        .filter(|effect| structural(**effect))
        .map(|effect| effect.as_str())
        .collect();
    if !changes.is_empty() {
        reasons.push(format!("상태·동시성·저장 구조 변경: {}", changes.join(", ")));
    }
    let small = measures.iter().all(|(_, value, low, _)| value <= low) && reasons.is_empty();
    Finding::new(if small { Importance::Low } else { Importance::Medium }, reasons, conditions)
}

/// New dependencies, paths, structure or integration first, then a confirmed lane change type, then a verified similar
/// location for every unit the change touches. `review` is the review's novelty judgment.
fn novelty(basis: &PullTierBasis, review: Option<&PerspectiveReview>) -> Finding {
    let facts = &basis.facts;
    if !facts.complete {
        return unread(facts);
    }
    let reasons = new_elements(facts, basis.assessment.as_ref());
    if !reasons.is_empty() {
        return Finding::new(Importance::High, reasons, Vec::new());
    }
    if !facts.dependencies.unknown.is_empty() {
        return Finding::unknown(format!(
            "의존성 목록을 비교하지 못했습니다: {}",
            facts.dependencies.unknown.join(", ")
        ));
    }
    let claims = change_type_claims(basis, review);
    if !claims.confirmed.is_empty() {
        let condition = format!("바로 머지 범주 변경 유형 일치: {}", claims.confirmed.join(", "));
        return Finding::new(Importance::Low, Vec::new(), vec![condition]);
    }
    similar_locations(facts, claims.refused)
}

/// The new dependencies, packages, structure and integration the facts hold or the review reported.
fn new_elements(facts: &TierFacts, assessment: Option<&PullReview>) -> Vec<String> {
    let mut reasons = Vec::new();
    if !facts.dependencies.added.is_empty() {
        reasons.push(format!("새 외부 의존성: {}", facts.dependencies.added.join(", ")));
    }
    if !facts.new_paths.is_empty() {
        reasons.push(format!("기준 커밋에 없던 패키지·서비스 경로: {}", facts.new_paths.join(", ")));
    }
    if let Some(review) = assessment {
        let reported = [
            (review.new_structure, "리뷰가 새 구조를 지적했습니다."),
            (review.new_integration, "리뷰가 새 통합 방식을 지적했습니다."),
            // A new dependency in a format the control service does not read counts once the review reports it.
            (review.new_dependency, "리뷰가 새 외부 의존성을 지적했습니다."),
        ];
        reasons.extend(
            reported.into_iter().filter(|(found, _)| *found == Some(true)).map(|(_, reason)| reason.to_owned()),
        );
    }
    reasons
}

/// What came of the review's claim that the change is of a fast lane's change type.
#[derive(Default)]
struct ChangeTypeClaims<'a> {
    /// The lanes whose claim the control service confirmed.
    confirmed: Vec<&'a str>,
    /// Why it refused the claim for a lane.
    refused: Vec<String>,
}

/// The claim, backed by the review's novelty evidence, counts only for the lane it names and only where the control
/// service confirms that lane's checkable conditions on the actual diff.
fn change_type_claims<'a>(basis: &'a PullTierBasis, review: Option<&PerspectiveReview>) -> ChangeTypeClaims<'a> {
    let mut claims = ChangeTypeClaims::default();
    let claim = basis.assessment.as_ref().and_then(|assessment| assessment.fast_lane.as_ref());
    let (Some(active), Some(claim), Some(review)) = (&basis.rubric, claim, review) else { return claims };
    if claim.change_type_matches != Some(true) || review.evidence.is_empty() {
        return claims;
    }
    for lane in active.rubric.fast_lanes.iter().filter(|lane| lane.name == claim.name) {
        let problems = checked_problems(lane, &basis.facts);
        if problems.is_empty() {
            claims.confirmed.push(&lane.name);
        } else {
            claims.refused.push(format!(
                "바로 머지 범주 {}의 경로·규모 조건을 만족하지 않아 변경 유형 일치 주장을 받지 않습니다: {}",
                lane.name,
                problems.join(" ")
            ));
        }
    }
    claims
}

/// Every package or service unit the change touches needs its own verified citation: one that is missing makes the
/// perspective high, and one whose only citations could not be read, or whose changed file's unit could not be
/// determined, leaves it unknown.
fn similar_locations(facts: &TierFacts, refused_claims: Vec<String>) -> Finding {
    let similar = &facts.similar;
    let verified: Vec<String> = similar
        .verified
        .iter()
        .map(|item| format!("{}:{}-{}", item.path, format_number(item.start_line), format_number(item.end_line)))
        .collect();
    let units = |status: TierFactsSimilarUnitStatus| -> Vec<&str> {
        similar.units.iter().filter(|item| item.status == status).map(|item| item.unit.as_str()).collect()
    };
    let missing = units(TierFactsSimilarUnitStatus::Missing);
    let unchecked = units(TierFactsSimilarUnitStatus::Unchecked);
    let undetermined = units(TierFactsSimilarUnitStatus::Undetermined);

    let confirmed = format!("확인된 유사 구현: {}", verified.join(", "));
    let conditions = if verified.is_empty() { Vec::new() } else { vec![confirmed.clone()] };
    let rejected = similar.rejected.iter().map(|item| format!("{}: {}", item.path, item.reason));
    if similar.units.is_empty() || !missing.is_empty() {
        let mut reasons = vec![if verified.is_empty() {
            "기준 커밋의 같은 패키지·서비스(패키지 밖 파일은 같은 업무 경계)에서 확인된 유사 구현이 없습니다."
                .to_owned()
        } else {
            format!("기준 커밋에서 확인된 유사 구현이 없는 단위가 있습니다: {}", missing.join(", "))
        }];
        reasons.extend(rejected);
        reasons.extend(refused_claims);
        return Finding::new(Importance::High, reasons, conditions);
    }
    if unchecked.is_empty() && undetermined.is_empty() {
        return Finding::new(Importance::Medium, refused_claims, vec![confirmed]);
    }
    let mut reasons = Vec::new();
    if !undetermined.is_empty() {
        reasons.push(format!("패키지·서비스 단위를 정하지 못한 변경 파일: {}", undetermined.join(", ")));
    }
    if !unchecked.is_empty() {
        let cited: Vec<String> =
            similar.unchecked.iter().map(|item| format!("{} ({})", item.path, item.reason)).collect();
        reasons.push(format!("인용 위치를 확인하지 못했습니다: {}", cited.join(", ")));
        reasons.push(format!("확인하지 못한 단위: {}", unchecked.join(", ")));
    }
    reasons.extend(rejected);
    reasons.extend(refused_claims);
    Finding::new(Importance::Unknown, reasons, conditions)
}

/// What a verification strength lacks, as the judgment and its display name it.
pub const fn gap_name(gap: VerificationGap) -> &'static str {
    match gap {
        VerificationGap::Static => "정적 검사(type 또는 lint)",
        VerificationGap::Test => "테스트(test)",
    }
}

/// Whether the same change carries executed scenario results for the behaviour it changes and, once a check of the
/// project declares a kind, whether its checks hold a static check and a test: a missing one keeps the perspective above
/// low, with that as a reason.
fn verification(facts: &TierFacts) -> Finding {
    let mut finding = scenarios(facts);
    let strength =
        facts.verification_strength.as_ref().filter(|strength| domain::strength_enforced(Some(strength)));
    if let Some(strength) = strength {
        let missing: Vec<&str> = strength.missing.iter().map(|gap| gap_name(*gap)).collect();
        finding.tier = higher(finding.tier, Importance::Medium);
        finding.reasons.push(format!(
            "검사 종류를 선언한 프로젝트의 등록 검사에 {}가 없어 low가 아닙니다.",
            missing.join("와 ")
        ));
    }
    finding
}

/// Whether the same change carries executed scenario results for the behaviour it changes.
fn scenarios(facts: &TierFacts) -> Finding {
    let behaviors = &facts.behaviors;
    let scenarios = behaviors.scenario_ids.join(", ");
    let unexecuted = behaviors.unexecuted.as_deref().unwrap_or_default();
    if behaviors.assumed == Some(true) {
        let condition = "검증 사례에는 요청 시나리오가 없어 바뀐 동작의 실행 근거가 있는 것으로 두고 판정합니다.";
        return Finding::new(Importance::Low, Vec::new(), vec![condition.to_owned()]);
    }
    if !behaviors.covered {
        return Finding::new(
            Importance::Medium,
            vec!["바뀐 동작에 대응하는 시나리오 결과가 같은 변경에 없습니다.".to_owned()],
            vec![format!("바뀐 동작: {}", or_text(scenarios, "미확인"))],
        );
    }
    if unexecuted.is_empty() {
        return Finding::new(
            Importance::Low,
            Vec::new(),
            vec![format!("같은 변경의 시나리오 실행 근거: {scenarios}")],
        );
    }
    Finding::new(
        Importance::Medium,
        vec![format!("평가가 실행 근거 없이 받아들인 시나리오가 있어 low가 아닙니다: {}", unexecuted.join(", "))],
        vec![format!("같은 변경의 시나리오 결과: {scenarios}")],
    )
}
