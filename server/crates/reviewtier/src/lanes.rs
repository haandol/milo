//! The fast lanes of a rubric: the only changes that may merge without a person.

use cstore::{
    ActiveRubric, FastLane, Importance, PullReview, PullTierBasis, ReviewEffect, ReviewRevision, TierFacts,
};
use jsjson::format_number;

/// A change as the size bounds count it: without the test files it adds.
pub struct Size<'a> {
    pub lines: f64,
    pub files: f64,
    paths: Vec<&'a str>,
}

impl Size<'_> {
    pub fn of(facts: &TierFacts) -> Size<'_> {
        let (added, lines) = match &facts.added_tests {
            Some(added) => (added.paths.as_slice(), added.lines),
            None => (&[][..], 0.0),
        };
        Size {
            lines: facts.lines - lines,
            files: facts.files - added.len() as f64,
            paths: facts.paths.iter().filter(|path| !added.contains(path)).map(String::as_str).collect(),
        }
    }
}

/// Whether an effect changes state, concurrency or storage, which no lane can allow.
pub fn structural(effect: ReviewEffect) -> bool {
    matches!(effect, ReviewEffect::State | ReviewEffect::Concurrency | ReviewEffect::Storage)
}

/// The lane conditions the control service checks on the actual diff: its size, and its allowed and excluded paths.
pub fn checked_problems(lane: &FastLane, facts: &TierFacts) -> Vec<String> {
    let size = Size::of(facts);
    let mut problems = Vec::new();
    if size.lines > lane.max_lines {
        problems.push(format!(
            "변경 행 {}이 {}을 넘습니다.",
            format_number(size.lines),
            format_number(lane.max_lines)
        ));
    }
    if size.files > lane.max_files {
        problems.push(format!(
            "변경 파일 {}개가 {}개를 넘습니다.",
            format_number(size.files),
            format_number(lane.max_files)
        ));
    }
    problems.extend(
        size.paths
            .iter()
            .filter(|path| !lane.allowed_paths.iter().any(|pattern| domain::matches_path(path, pattern)))
            .map(|path| format!("{path}은 허용 경로가 아닙니다.")),
    );
    // An added test is not measured, but a path the lane excludes keeps it out whatever the path holds.
    problems.extend(
        facts
            .paths
            .iter()
            .filter(|path| lane.excluded_paths.iter().any(|pattern| domain::is_at_location(path, pattern)))
            .map(|path| format!("{path}은 제외 조건에 해당합니다.")),
    );
    problems
}

/// The lane that takes a change whose every perspective is low without a person, or else why none does: a suspected
/// defect, a condition every lane misses, or a review by another revision than the one the rubric was validated with.
pub fn fast_lane(
    basis: &PullTierBasis,
    rubric: &ActiveRubric,
    importance: Importance,
    defects: bool,
) -> Result<String, String> {
    if defects {
        return Err("수정이 필요한 결함 의심이 있어 low가 아닙니다.".to_owned());
    }
    let mut missed = Vec::new();
    for lane in &rubric.rubric.fast_lanes {
        let problems = lane_problems(lane, basis, importance);
        if !problems.is_empty() {
            missed.push(format!("{} — {}", lane.name, problems.join(" ")));
        } else if same_review(rubric.validated_review.as_ref(), basis.review.as_ref()) {
            return Ok(lane.name.clone());
        } else {
            return Err(
                "리뷰 작업의 프로파일 개정 또는 모델이 기준 검증 때와 달라 low를 판정하지 않습니다.".to_owned()
            );
        }
    }
    if missed.is_empty() {
        return Err("활성 기준에 바로 머지 범주가 없습니다.".to_owned());
    }
    Err(format!("바로 머지 범주의 모든 조건을 만족하지 않습니다: {}", missed.join(" / ")))
}

fn same_review(validated: Option<&ReviewRevision>, review: Option<&ReviewRevision>) -> bool {
    validated.is_some() && validated == review
}

fn lane_problems(lane: &FastLane, basis: &PullTierBasis, importance: Importance) -> Vec<String> {
    let facts = &basis.facts;
    let assessment = basis.assessment.as_ref();
    let mut problems = checked_problems(lane, facts);
    if !facts.special.is_empty() {
        problems.push("이름 변경·바이너리·생성물은 바로 머지 범주가 아닙니다.".to_owned());
    }
    if importance != Importance::Low {
        problems.push("업무 중요도가 low로 확인되지 않았습니다.".to_owned());
    }
    if lane.requires_ontology && !facts.ontology_ready {
        problems.push("현재 기준의 채택 온톨로지가 필요합니다.".to_owned());
    }
    let effects = effects(assessment);
    if effects.iter().any(|effect| structural(*effect)) {
        problems.push("상태·동시성·저장 구조 영향이 있습니다.".to_owned());
    }
    let outside: Vec<&str> = effects
        .iter()
        .filter(|effect| !structural(**effect))
        .map(|effect| effect.as_str())
        .filter(|effect| !lane.allowed_effects.iter().any(|allowed| allowed == effect))
        .collect();
    if !outside.is_empty() {
        problems.push(format!("범주가 허용하지 않은 영향이 있습니다: {}", outside.join(", ")));
    }
    let claim =
        assessment.and_then(|assessment| assessment.fast_lane.as_ref()).filter(|claim| claim.name == lane.name);
    if claim.and_then(|claim| claim.purpose_matches) != Some(true) {
        problems.push("리뷰가 범주의 목적과 일치함을 확인하지 않았습니다.".to_owned());
    }
    if claim.and_then(|claim| claim.change_type_matches) != Some(true) {
        problems.push("리뷰가 범주의 변경 유형과 일치함을 확인하지 않았습니다.".to_owned());
    }
    problems
}

/// The effects the review found; none without a review.
pub fn effects(assessment: Option<&PullReview>) -> &[ReviewEffect] {
    assessment.map_or(&[], |assessment| assessment.effects.as_slice())
}
