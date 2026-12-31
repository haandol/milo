//! A rubric with one docs fast lane, the review revision it was validated with, facts of a small, fully mapped docs
//! change inside that lane whose scenarios ran, and a review judging every perspective low with evidence and claiming the
//! lane.

use cstore::*;
use reviewtier::{PERSPECTIVES, Tier, judge_tier, required_approvals};

pub fn texts(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

pub fn evidence() -> Evidence {
    Evidence { path: "docs/guide.md".to_owned(), digest: "d".to_owned(), quote: "guide".to_owned() }
}

pub fn rubric() -> TierRubric {
    TierRubric {
        business: TierRubricBusiness { core_contexts: texts(&["payments"]), core_rules: texts(&["refund-window"]) },
        complexity: TierRubricComplexity {
            low: TierBound { max_lines: 10.0, max_files: 2.0, max_contexts: 1.0 },
            medium: TierBound { max_lines: 100.0, max_files: 10.0, max_contexts: 2.0 },
        },
        fixed_paths: TierRubricFixedPaths {
            ci: texts(&[".github/**"]),
            contracts: texts(&["docs/adr/**"]),
            ..Default::default()
        },
        extra_high: Vec::new(),
        fast_lanes: vec![FastLane {
            name: "docs".to_owned(),
            max_lines: 10.0,
            max_files: 2.0,
            allowed_paths: texts(&["docs/**"]),
            excluded_paths: texts(&["docs/adr/**"]),
            purpose: "wording".to_owned(),
            change_type: "wording fix".to_owned(),
            allowed_effects: vec![FastLaneAllowedEffect::Documentation],
            ..FastLane::new(MaxImportance::Low)
        }],
    }
}

pub fn revision() -> ReviewRevision {
    ReviewRevision { profile_id: "p".to_owned(), profile_revision: 1.0, model: "m".to_owned() }
}

pub fn active_rubric() -> ActiveRubric {
    ActiveRubric { id: "r".to_owned(), revision: 1.0, rubric: rubric(), validated_review: Some(revision()) }
}

pub fn facts() -> TierFacts {
    TierFacts {
        complete: true,
        lines: 2.0,
        files: 1.0,
        paths: texts(&["docs/guide.md"]),
        similar: TierFactsSimilar {
            units: vec![unit("업무 경계 orders", TierFactsSimilarUnitStatus::Missing)],
            ..Default::default()
        },
        behaviors: TierFactsBehaviors {
            scenario_ids: texts(&["s1"]),
            covered: true,
            unexecuted: Some(Vec::new()),
            assumed: None,
        },
        ontology_ready: true,
        ..TierFacts::new(TierFactsBoundaries {
            contexts: texts(&["orders"]),
            source: Some(TierFactsBoundariesSource::Ontology),
            ..TierFactsBoundaries::new(Importance::Low)
        })
    }
}

/// [`facts`] with a change.
pub fn facts_with(change: impl FnOnce(&mut TierFacts)) -> TierFacts {
    let mut facts = facts();
    change(&mut facts);
    facts
}

pub fn unit(name: &str, status: TierFactsSimilarUnitStatus) -> TierFactsSimilarUnit {
    TierFactsSimilarUnit { unit: name.to_owned(), ..TierFactsSimilarUnit::new(status) }
}

pub fn location(path: &str) -> SimilarLocation {
    SimilarLocation { path: path.to_owned(), start_line: 1.0, end_line: 1.0, reason: "x".to_owned() }
}

/// Citation facts where the verified path covers the one unit the change touches, the orders boundary.
pub fn covered(path: &str) -> TierFactsSimilar {
    TierFactsSimilar {
        verified: vec![location(path)],
        units: vec![unit("업무 경계 orders", TierFactsSimilarUnitStatus::Verified)],
        ..Default::default()
    }
}

pub fn review() -> PullReview {
    PullReview {
        perspectives: PERSPECTIVES
            .map(|perspective| PerspectiveReview {
                reasons: texts(&["review reason"]),
                evidence: vec![evidence()],
                ..PerspectiveReview::new(perspective, Importance::Low)
            })
            .into(),
        new_structure: Some(false),
        new_integration: Some(false),
        new_dependency: Some(false),
        weakening: PullReviewWeakening {
            weakens: Some(false),
            reasons: texts(&["no weakening"]),
            evidence: vec![evidence()],
        },
        importance_evidence: vec![evidence()],
        effects: vec![ReviewEffect::Documentation],
        fast_lane: Some(PullReviewFastLane {
            name: "docs".to_owned(),
            purpose_matches: Some(true),
            change_type_matches: Some(true),
            reason: "lane".to_owned(),
        }),
        ..PullReview::new(Importance::Low)
    }
}

/// [`review`] with a change.
pub fn review_with(change: impl FnOnce(&mut PullReview)) -> PullReview {
    let mut review = review();
    change(&mut review);
    review
}

pub fn review_outside_lane() -> PullReview {
    review_with(|review| review.fast_lane = None)
}

/// [`review`] judging the perspective another tier.
pub fn review_judging(perspective: ReviewPerspective, tier: Importance) -> PullReview {
    review_with(|review| {
        for item in review.perspectives.iter_mut().filter(|item| item.perspective == perspective) {
            item.tier = tier;
        }
    })
}

/// The facts and the review under the active rubric and its validated review revision.
pub fn basis(facts: TierFacts, review: impl Into<Option<PullReview>>) -> PullTierBasis {
    PullTierBasis {
        rubric: Some(active_rubric()),
        review: Some(revision()),
        assessment: review.into(),
        ..PullTierBasis::new(facts)
    }
}

pub fn judge(facts: TierFacts, review: impl Into<Option<PullReview>>) -> PullTierJudgment {
    judge_tier(&basis(facts, review), None)
}

pub fn perspective(judgment: &PullTierJudgment, which: ReviewPerspective) -> &PerspectiveResult {
    match which {
        ReviewPerspective::Business => &judgment.perspectives.business,
        ReviewPerspective::Complexity => &judgment.perspectives.complexity,
        ReviewPerspective::Novelty => &judgment.perspectives.novelty,
        ReviewPerspective::Verification => &judgment.perspectives.verification,
    }
}

#[track_caller]
pub fn assert_tier(judgment: &PullTierJudgment, tier: Tier) {
    assert_eq!(judgment.tier, tier, "reasons {:?}", judgment.reasons);
    assert_eq!(judgment.required_approvals, f64::from(required_approvals(tier)));
}

#[track_caller]
pub fn assert_perspective(judgment: &PullTierJudgment, which: ReviewPerspective, tier: Importance) {
    let result = perspective(judgment, which);
    assert_eq!(result.tier, tier, "{which}: reasons {:?}", result.reasons);
}

#[track_caller]
pub fn assert_mentions(texts: &[String], part: &str) {
    assert!(texts.join(" ").contains(part), "{texts:?} does not mention {part:?}");
}

#[track_caller]
pub fn assert_holds(texts: &[String], text: &str) {
    assert!(texts.iter().any(|item| item == text), "{texts:?} does not hold {text:?}");
}
