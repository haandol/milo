//! Whether a change weakens the checks, tests or gates that hold the next changes.

use cstore::{PullReview, PullTierJudgmentWeakening, TierFacts};

/// Judges the signals of the facts and the review's own finding. A deleted test, a changed assertion or a change of a
/// fixed category (`fixed`) is presumed to weaken until the review clears it.
pub fn judge_weakening(
    facts: &TierFacts,
    assessment: Option<&PullReview>,
    fixed: bool,
) -> PullTierJudgmentWeakening {
    let signals = &facts.weakening;
    let review = assessment.map(|assessment| &assessment.weakening);
    let mut reasons = Vec::new();
    reasons.extend(signals.removed_checks.iter().map(|item| format!("등록 검사 또는 필수 CI 제거: {item}")));
    reasons.extend(signals.removed_assertions.iter().map(|path| format!("테스트 단언 삭제: {path}")));
    reasons.extend(
        signals
            .repaired_checks
            .iter()
            .flatten()
            .map(|path| format!("CI 수정 라운드가 CI 정의·검사·테스트를 바꿈: {path}")),
    );
    if let Some(review) = review.filter(|review| review.weakens == Some(true)) {
        if review.reasons.is_empty() {
            reasons.push("리뷰가 약화를 지적했습니다.".to_owned());
        }
        reasons.extend_from_slice(&review.reasons);
    }
    // The review clears the presumption only with evidence the control service found at the base or head.
    let cleared = signals.evidence_matched == Some(true)
        && review.is_some_and(|review| {
            review.weakens == Some(false) && !review.reasons.is_empty() && !review.evidence.is_empty()
        });
    let presumed = presumptions(facts, fixed);
    if !presumed.is_empty() && !cleared {
        reasons.push(format!(
            "{} 리뷰가 약화가 아님을 기준·head에서 확인되는 근거와 함께 확인하지 않았습니다.",
            presumed.join(" ")
        ));
    }
    PullTierJudgmentWeakening { weakens: !reasons.is_empty(), reasons }
}

fn presumptions(facts: &TierFacts, fixed: bool) -> Vec<String> {
    let signals = &facts.weakening;
    let mut presumed = Vec::new();
    if !signals.deleted_tests.is_empty() {
        presumed.push(format!("테스트를 지웠습니다: {}.", signals.deleted_tests.join(", ")));
    }
    let changed = signals.changed_assertions.as_deref().unwrap_or_default();
    if !changed.is_empty() {
        presumed.push(format!("테스트 단언을 지우거나 바꿨습니다: {}.", changed.join(", ")));
    }
    if fixed {
        presumed.push("고정 상향 범주를 바꾸었습니다.".to_owned());
    }
    presumed
}
