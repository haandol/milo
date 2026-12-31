use cstore::{
    FixedCategory, Importance, PerspectiveResult, PullReview, PullTierBasis, PullTierJudgment,
    PullTierJudgmentExtraHigh, PullTierJudgmentFixed, PullTierJudgmentPerspectives, PullTierJudgmentRubric,
    PullTierJudgmentStatus, ReviewDefect, TierFacts, TierFloor,
};

use crate::lanes::fast_lane;
use crate::perspectives::{judge_perspectives, known_tier};
use crate::weakening::judge_weakening;
use crate::{Tier, higher_tier, required_approvals};

/// The one synthesis of a pull request's review tier, shared by live classification and rubric validation.
///
/// Each perspective takes the higher of the control service's own finding and the review's judgment, and a missing,
/// duplicated or unknown judgment stays unknown. The tier is then the highest of the perspectives, where unknown counts
/// as high; a fixed category, an extra escalation of the rubric or a weakening change makes it high; without an active
/// rubric it is high.
///
/// - Novelty is low only for a change-type claim of a lane whose paths and size the actual diff meets. Otherwise it is
///   medium only when every package or service unit the change touches has a verified similar location, high when any
///   unit has none, and unknown when a unit's only citations could not be read.
/// - A diff that could not be read leaves the diff-based perspectives unknown with the failed read as their reason.
/// - Once a check of the project declares a kind, a verification strength that lacks a static check or a test keeps the
///   verification perspective above low.
/// - Low survives only when every perspective is low, no defect is suspected, one fast lane holds completely and the
///   review revision is the one the rubric was validated with; otherwise it becomes medium.
/// - A human floor raises the result and never lowers it.
/// - A reason in `stopped` judges the pull request stopped and high.
///
/// The judgment leaves `head_sha`, `fingerprint` and `at` empty: they fix it to the remote state its caller judged.
pub fn judge_tier(basis: &PullTierBasis, floor: Option<&TierFloor>) -> PullTierJudgment {
    match basis.stopped.as_deref() {
        Some(reason) if !reason.is_empty() => judge_stopped(basis, reason, floor),
        _ => judge_reviewed(basis, floor),
    }
}

/// The parts of a judgment that only pass on what it was made from.
fn judgment(
    basis: &PullTierBasis,
    floor: Option<&TierFloor>,
    perspectives: PullTierJudgmentPerspectives,
    status: PullTierJudgmentStatus,
    judged: Tier,
) -> PullTierJudgment {
    let tier = floor.map_or(judged, |floor| higher_tier(judged, floor.tier));
    PullTierJudgment {
        required_approvals: f64::from(required_approvals(tier)),
        floor: floor.cloned(),
        rubric: basis
            .rubric
            .as_ref()
            .map(|rubric| PullTierJudgmentRubric { id: rubric.id.clone(), revision: rubric.revision }),
        review: basis.review.clone(),
        // Shown beside the verification perspective, which it keeps above low once a check declares a kind.
        verification_strength: basis.facts.verification_strength.clone(),
        ..PullTierJudgment::new(judged, perspectives, status, tier)
    }
}

fn judge_stopped(basis: &PullTierBasis, reason: &str, floor: Option<&TierFloor>) -> PullTierJudgment {
    let unknown =
        PerspectiveResult { reasons: vec![reason.to_owned()], ..PerspectiveResult::new(Importance::Unknown) };
    let perspectives = PullTierJudgmentPerspectives {
        business: unknown.clone(),
        complexity: unknown.clone(),
        novelty: unknown.clone(),
        verification: unknown,
    };
    PullTierJudgment {
        reasons: vec![reason.to_owned(), "수동 처리가 필요합니다.".to_owned()],
        ..judgment(basis, floor, perspectives, PullTierJudgmentStatus::Stopped, Tier::High)
    }
}

fn judge_reviewed(basis: &PullTierBasis, floor: Option<&TierFloor>) -> PullTierJudgment {
    let facts = &basis.facts;
    let assessment = basis.assessment.as_ref();
    let importance = touched_importance(facts, assessment);
    let perspectives = judge_perspectives(basis, importance);
    let fixed = fixed_categories(facts, assessment);
    let weakening = judge_weakening(facts, assessment, !fixed.is_empty());
    // A pre-existing defect the control service confirmed changes no tier; every other defect is the change's own.
    let (defects, pre_existing_defects) = split_defects(assessment, facts);

    let tiers = [
        perspectives.business.tier,
        perspectives.complexity.tier,
        perspectives.novelty.tier,
        perspectives.verification.tier,
    ];
    let unknown = tiers.contains(&Importance::Unknown);
    let escalated =
        !fixed.is_empty() || !facts.extra_high.is_empty() || weakening.weakens || basis.rubric.is_none();
    let highest = tiers.iter().map(|tier| known_tier(*tier).unwrap_or(Tier::High)).fold(Tier::Low, higher_tier);
    let mut judged = if escalated { Tier::High } else { highest };

    let mut reasons = high_reasons(basis, unknown, &fixed, weakening.weakens);
    let mut lane = None;
    if let (Tier::Low, Some(rubric)) = (judged, &basis.rubric) {
        match fast_lane(basis, rubric, importance, !defects.is_empty()) {
            Ok(name) => lane = Some(name),
            Err(reason) => {
                judged = Tier::Medium;
                reasons.push(reason);
            }
        }
    }
    if !defects.is_empty() && !reasons.iter().any(|reason| reason.contains("결함")) {
        reasons.push(format!("결함 의심 {}건이 있습니다.", defects.len()));
    }
    if let Some(found) = &pre_existing_defects {
        reasons.push(format!("기준 커밋부터 있던 기존 결함 {}건은 등급을 바꾸지 않습니다.", found.len()));
    }
    if let Some(floor) = floor.filter(|floor| domain::tier_above(floor.tier, judged)) {
        reasons.push(format!("사람이 {}로 올렸습니다.", floor.tier));
    }
    PullTierJudgment {
        extra_high: facts
            .extra_high
            .iter()
            .map(|item| PullTierJudgmentExtraHigh { name: item.name.clone(), paths: item.paths.clone() })
            .collect(),
        fixed,
        weakening,
        defects,
        pre_existing_defects,
        fast_lane: lane,
        unknown_only: unknown && !tiers.contains(&Importance::High) && !escalated,
        reasons,
        ..judgment(basis, floor, perspectives, PullTierJudgmentStatus::Judged, judged)
    }
}

/// The importance of the business elements the change touches: that of the adopted model or, where the model states none,
/// the review's when it has evidence. A review cannot establish what the adopted model left unconfirmed.
fn touched_importance(facts: &TierFacts, assessment: Option<&PullReview>) -> Importance {
    let touched = &facts.boundaries;
    match assessment {
        Some(review)
            if touched.importance == Importance::Unknown
                && touched.unconfirmed != Some(true)
                && !review.importance_evidence.is_empty() =>
        {
            review.importance
        }
        _ => touched.importance,
    }
}

/// The fixed categories the change touches by a designated location or by the review, each once, in the order they were
/// found.
fn fixed_categories(facts: &TierFacts, assessment: Option<&PullReview>) -> Vec<PullTierJudgmentFixed> {
    let mut fixed = Vec::new();
    for item in &facts.fixed {
        let entry = fixed_entry(&mut fixed, item.category);
        for path in &item.paths {
            if !entry.paths.contains(path) {
                entry.paths.push(path.clone());
            }
        }
        entry.reasons.push("지정 위치의 변경입니다.".to_owned());
    }
    for item in assessment.iter().flat_map(|assessment| &assessment.fixed_categories) {
        fixed_entry(&mut fixed, item.category).reasons.push(item.reason.clone());
    }
    fixed
}

fn fixed_entry(fixed: &mut Vec<PullTierJudgmentFixed>, category: FixedCategory) -> &mut PullTierJudgmentFixed {
    let place = fixed.iter().position(|item| item.category == category).unwrap_or_else(|| {
        fixed.push(PullTierJudgmentFixed::new(category));
        fixed.len() - 1
    });
    &mut fixed[place]
}

/// Why a pull request is high beside the perspectives judged high.
fn high_reasons(
    basis: &PullTierBasis,
    unknown: bool,
    fixed: &[PullTierJudgmentFixed],
    weakens: bool,
) -> Vec<String> {
    let facts = &basis.facts;
    let mut reasons = Vec::new();
    if unknown {
        reasons.push("미확인 관점이 있어 high입니다.".to_owned());
    }
    reasons.extend(facts.unread.clone().filter(|reason| !reason.is_empty()));
    if !fixed.is_empty() {
        let names: Vec<&str> = fixed.iter().map(|item| item.category.as_str()).collect();
        reasons.push(format!("고정 상향 범주: {}", names.join(", ")));
    }
    if !facts.extra_high.is_empty() {
        let names: Vec<&str> = facts.extra_high.iter().map(|item| item.name.as_str()).collect();
        reasons.push(format!("추가 상향 범주: {}", names.join(", ")));
    }
    if weakens {
        reasons.push("약화 변경입니다. Milo는 병합하지 않으며 사람이 직접 병합해야 합니다.".to_owned());
    }
    if basis.rubric.is_none() {
        reasons.push("활성 등급 기준이 없거나 일시정지·보관 상태입니다.".to_owned());
    }
    reasons
}

/// Divides the review's defects into the change's own and the pre-existing ones the facts confirmed by their positions
/// among the review's defects; None when there are none. Facts recorded before the confirmation existed confirm none.
pub fn split_defects(
    assessment: Option<&PullReview>,
    facts: &TierFacts,
) -> (Vec<ReviewDefect>, Option<Vec<ReviewDefect>>) {
    let defects = assessment.map_or(&[][..], |assessment| assessment.defects.as_slice());
    let confirmed =
        |place: usize| facts.pre_existing_defects.iter().flatten().any(|position| position.trunc() == place as f64);
    let (pre_existing, own): (Vec<_>, Vec<_>) =
        defects.iter().cloned().enumerate().partition(|(place, _)| confirmed(*place));
    let without_place =
        |defects: Vec<(usize, ReviewDefect)>| -> Vec<_> { defects.into_iter().map(|(_, defect)| defect).collect() };
    (without_place(own), Some(without_place(pre_existing)).filter(|defects| !defects.is_empty()))
}
