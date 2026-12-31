use cstore::ReviewPerspective::{Complexity, Novelty};
use cstore::{
    ActiveRubric, FastLaneAllowedEffect, FileKind, Importance, PullReview, PullReviewFastLane, PullTierBasis,
    ReviewEffect, ReviewRevision, TierFactsSpecial,
};
use reviewtier::Tier::{Low, Medium};
use reviewtier::{PERSPECTIVES, judge_tier};

use crate::support::*;

fn affecting(effects: &[ReviewEffect]) -> PullReview {
    review_with(|review| review.effects = effects.to_vec())
}

#[test]
fn an_all_low_change_that_misses_the_fast_lane_is_medium() {
    let outside = judge(
        facts_with(|facts| {
            facts.paths = texts(&["src/order.ts"]);
            facts.similar = covered("src/a.ts");
        }),
        review_outside_lane(),
    );
    assert_tier(&outside, Medium);
    assert_eq!(outside.fast_lane, None);

    let cited = facts_with(|facts| facts.similar = covered("docs/a.md"));
    let unconfirmed = judge(
        cited.clone(),
        review_with(|review| {
            review.fast_lane = Some(PullReviewFastLane {
                name: "docs".to_owned(),
                change_type_matches: Some(true),
                purpose_matches: None,
                reason: "x".to_owned(),
            });
        }),
    );
    for which in PERSPECTIVES {
        assert_perspective(&unconfirmed, which, Importance::Low);
    }
    assert_tier(&unconfirmed, Medium);
    assert_mentions(&unconfirmed.reasons, "리뷰가 범주의 목적과 일치함을 확인하지 않았습니다.");

    let mut without_lanes = active_rubric();
    without_lanes.rubric.fast_lanes.clear();
    let judged = judge_tier(&PullTierBasis { rubric: Some(without_lanes), ..basis(cited, review()) }, None);
    assert_perspective(&judged, Novelty, Importance::Medium);
    assert_tier(&judged, Medium);
}

#[test]
fn a_file_at_an_excluded_location_keeps_the_change_out_of_the_lane_whatever_its_name_holds() {
    let mut rubric = active_rubric();
    rubric.rubric.fast_lanes[0].allowed_paths = texts(&["docs/*", "docs/adr/*"]);
    let judged = |path: &str| {
        let facts = facts_with(|facts| {
            facts.paths = texts(&[path]);
            facts.similar = covered("docs/a.md");
        });
        judge_tier(&PullTierBasis { rubric: Some(rubric.clone()), ..basis(facts, review()) }, None)
    };
    assert_tier(&judged("docs/a\u{2028}b.md"), Low);
    for path in ["docs/adr/a.md", "docs/adr/a\u{2028}b.md", "docs/adr/\u{2029}.md"] {
        assert_tier(&judged(path), Medium);
    }
}

#[test]
fn another_review_revision_than_the_validated_one_never_judges_low() {
    let judged = |rubric: ActiveRubric, review_revision: Option<ReviewRevision>| {
        let basis = PullTierBasis { rubric: Some(rubric), review: review_revision, ..basis(facts(), review()) };
        judge_tier(&basis, None)
    };
    for other in [
        Some(ReviewRevision { profile_revision: 2.0, ..revision() }),
        Some(ReviewRevision { profile_id: "other".to_owned(), ..revision() }),
        Some(ReviewRevision { model: "other-model".to_owned(), ..revision() }),
        None,
    ] {
        assert_tier(&judged(active_rubric(), other), Medium);
    }
    let unvalidated = ActiveRubric { validated_review: None, ..active_rubric() };
    assert_tier(&judged(unvalidated.clone(), Some(revision())), Medium);
    assert_tier(&judged(unvalidated, None), Medium);
}

#[test]
fn an_effect_the_lane_does_not_allow_stays_above_low() {
    for effects in [&[ReviewEffect::Runtime][..], &[ReviewEffect::Documentation, ReviewEffect::Interface]] {
        let judged = judge(facts(), affecting(effects));
        assert_tier(&judged, Medium);
        assert_mentions(&judged.reasons, "범주가 허용하지 않은 영향");
    }
    assert_tier(&judge(facts(), review()), Low);
    let mut wider = active_rubric();
    wider.rubric.fast_lanes[0].allowed_effects =
        vec![FastLaneAllowedEffect::Documentation, FastLaneAllowedEffect::Runtime];
    let basis = PullTierBasis { rubric: Some(wider), ..basis(facts(), affecting(&[ReviewEffect::Runtime])) };
    assert_tier(&judge_tier(&basis, None), Low);
}

#[test]
fn a_structural_effect_stays_above_low_whatever_the_lane_says() {
    let judged = judge(facts(), affecting(&[ReviewEffect::Documentation, ReviewEffect::Storage]));
    assert_tier(&judged, Medium);
}

#[test]
fn a_rename_binary_or_generated_file_is_a_characteristic_of_its_own() {
    for (kind, path) in
        [(FileKind::Renamed, "docs/b.md"), (FileKind::Binary, "docs/logo.png"), (FileKind::Generated, "docs/b.md")]
    {
        let judged = judge(
            facts_with(|facts| {
                facts.lines = 0.0;
                facts.paths = texts(&[path]);
                facts.special = vec![TierFactsSpecial { path: path.to_owned(), kind }];
            }),
            review(),
        );
        assert_perspective(&judged, Complexity, Importance::Medium);
        assert_mentions(&judged.perspectives.complexity.reasons, &format!("특수 변경: {path} ({kind})"));
        assert_ne!(judged.tier, Low);
    }
}
