use cstore::ReviewPerspective::{Business, Complexity, Novelty, Verification};
use cstore::{
    FileKind, FixedCategory, Importance, PerspectiveReview, PullReviewFixedCategory, PullTierBasis,
    PullTierJudgmentFixed, PullTierJudgmentStatus, ReviewEffect, SimilarLocation, TierFactsAddedTests,
    TierFactsBehaviors, TierFactsExtraHigh, TierFactsFixed, TierFactsSpecial, TierFloor, TierValidationRowOutcome,
};
use reviewtier::{PERSPECTIVES, Tier, built_in_fixed_categories, judge_tier, validation_outcome};

use crate::support::*;

fn floor(tier: Tier) -> TierFloor {
    TierFloor { actor_id: "u".to_owned(), at: 1.0, ..TierFloor::new(tier) }
}

#[test]
fn every_perspective_is_judged_with_the_reviews_reasons_and_evidence() {
    let judged = judge(facts(), review());
    for which in PERSPECTIVES {
        let result = perspective(&judged, which);
        assert_eq!(result.tier, Importance::Low, "{which}");
        assert_holds(&result.reasons, "review reason");
        assert_eq!(result.evidence, [evidence()]);
    }
    assert_tier(&judged, Tier::Low);
    assert_eq!(judged.fast_lane.as_deref(), Some("docs"));
}

#[test]
fn a_perspective_the_review_omitted_or_judged_twice_is_unknown() {
    let omitted = review_with(|review| review.perspectives.retain(|item| item.perspective != Complexity));
    let missing = judge(facts(), omitted);
    assert_perspective(&missing, Complexity, Importance::Unknown);
    assert_holds(&missing.perspectives.complexity.reasons, "리뷰 출력에 이 관점의 판정이 없습니다.");
    assert_tier(&missing, Tier::High);
    assert!(missing.unknown_only);

    let twice = review_with(|review| {
        review.perspectives.push(PerspectiveReview {
            reasons: texts(&["again"]),
            evidence: vec![evidence()],
            ..PerspectiveReview::new(Verification, Importance::Low)
        });
    });
    assert_perspective(&judge(facts(), twice), Verification, Importance::Unknown);
    assert_tier(&judge(facts(), None), Tier::High);
}

#[test]
fn the_rubrics_conditions_are_recorded_with_the_actual_values() {
    let judged = judge(facts_with(|facts| (facts.lines, facts.files) = (7.0, 2.0)), review());
    assert_eq!(
        judged.perspectives.complexity.conditions,
        [
            "변경 행 7 (low ≤ 10, medium ≤ 100)",
            "변경 파일 2 (low ≤ 2, medium ≤ 10)",
            "업무 경계 1 (low ≤ 1, medium ≤ 2)"
        ]
    );
    assert_eq!(judged.perspectives.business.conditions, ["닿는 업무 경계 orders · 중요도 low"]);
    assert_eq!(judged.perspectives.verification.conditions, ["같은 변경의 시나리오 실행 근거: s1"]);
    let mut cited = covered("docs/a.md");
    cited.verified = vec![SimilarLocation { end_line: 3.0, ..location("docs/a.md") }];
    let judged = judge(facts_with(|facts| facts.similar = cited), review_outside_lane());
    assert_eq!(judged.perspectives.novelty.conditions, ["확인된 유사 구현: docs/a.md:1-3"]);
}

#[test]
fn a_core_context_or_rule_makes_business_high() {
    for change in [
        facts_with(|facts| facts.boundaries.contexts = texts(&["orders", "payments"])),
        facts_with(|facts| facts.boundaries.rules = texts(&["refund-window"])),
        facts_with(|facts| facts.boundaries.contexts = texts(&["payments"])),
    ] {
        let judged = judge(change, review());
        assert_perspective(&judged, Business, Importance::High);
        assert_mentions(&judged.perspectives.business.reasons, "핵심 업무 경계·규칙을 바꿉니다");
        assert_tier(&judged, Tier::High);
    }
}

#[test]
fn an_adopted_term_that_states_no_importance_keeps_business_unknown() {
    // The review claims low importance with evidence; it cannot establish what the adopted model left open.
    let judged = judge(
        facts_with(|facts| {
            facts.boundaries.importance = Importance::Unknown;
            facts.boundaries.unconfirmed = Some(true);
            facts.ontology_ready = false;
        }),
        review(),
    );
    assert_perspective(&judged, Business, Importance::Unknown);
    assert_tier(&judged, Tier::High);
    assert_eq!(judged.fast_lane, None);
    let stated = facts_with(|facts| facts.boundaries.unconfirmed = Some(false));
    assert_perspective(&judge(stated, review()), Business, Importance::Low);
}

#[test]
fn a_review_establishes_importance_only_where_the_adopted_meaning_is_not_unconfirmed() {
    let mut facts = facts_with(|facts| {
        facts.lines = 1.0;
        facts.boundaries.importance = Importance::Unknown;
        facts.boundaries.unconfirmed = Some(true);
        facts.similar.units.clear();
        facts.behaviors = TierFactsBehaviors::default();
        facts.ontology_ready = false;
    });
    let assessment = review_with(|review| {
        review.perspectives = vec![PerspectiveReview {
            reasons: texts(&["Wording only."]),
            ..PerspectiveReview::new(Business, Importance::Low)
        }];
        review.effects.clear();
        review.fast_lane = None;
    });
    let judged = |facts| {
        let basis = PullTierBasis { rubric: None, review: None, ..basis(facts, assessment.clone()) };
        judge_tier(&basis, None)
    };
    assert_perspective(&judged(facts.clone()), Business, Importance::Unknown);
    facts.boundaries.unconfirmed = Some(false);
    assert_perspective(&judged(facts), Business, Importance::Low);
}

#[test]
fn complexity_compares_the_size_and_structural_effects_with_the_rubrics_bounds() {
    use Importance::{High, Low, Medium};
    let cases = [
        (facts_with(|facts| (facts.lines, facts.files) = (10.0, 2.0)), Low),
        (facts_with(|facts| facts.lines = 11.0), Medium),
        (facts_with(|facts| facts.files = 3.0), Medium),
        (facts_with(|facts| facts.lines = 101.0), High),
        (facts_with(|facts| facts.files = 11.0), High),
        (facts_with(|facts| facts.boundaries.contexts = texts(&["orders", "stock", "shipping"])), High),
        (
            facts_with(|facts| {
                facts.special = vec![TierFactsSpecial { path: "docs/logo.png".to_owned(), kind: FileKind::Binary }];
            }),
            Medium,
        ),
    ];
    for (facts, tier) in cases {
        assert_perspective(&judge(facts, review()), Complexity, tier);
    }
    let concurrent = review_with(|review| review.effects = vec![ReviewEffect::Concurrency]);
    assert_perspective(&judge(facts(), concurrent), Complexity, Medium);
    let unbounded = PullTierBasis { rubric: None, ..basis(facts(), review()) };
    assert_perspective(&judge_tier(&unbounded, None), Complexity, Importance::Unknown);
}

#[test]
fn a_review_that_did_not_finish_stops_the_judgment_at_high() {
    let judged = |reason: &str, floor: Option<&TierFloor>| {
        judge_tier(&PullTierBasis { stopped: Some(reason.to_owned()), ..basis(facts(), None) }, floor)
    };
    for floor in [None, Some(&floor(Tier::Low)), Some(&floor(Tier::High))] {
        let stopped = judged("중단되었습니다.", floor);
        assert_eq!(stopped.status, PullTierJudgmentStatus::Stopped);
        assert_eq!((stopped.judged, stopped.fast_lane.as_deref()), (Tier::High, None));
        assert_tier(&stopped, Tier::High);
        assert_eq!(stopped.reasons, ["중단되었습니다.", "수동 처리가 필요합니다."]);
        assert_eq!(stopped.floor.as_ref(), floor);
    }
    assert_eq!(judged("", None).status, PullTierJudgmentStatus::Judged);
}

#[test]
fn a_fixed_category_is_high_whatever_the_other_perspectives_say() {
    for (path, category) in [
        ("src/auth/session.ts", FixedCategory::Permissions),
        ("AGENTS.md", FixedCategory::Instructions),
        (".github/workflows/ci.yml", FixedCategory::Ci),
        ("config/policies/merge.yaml", FixedCategory::Policy),
        ("docs/adr/orders/0001-order.md", FixedCategory::Contracts),
        ("infra/main.tf", FixedCategory::Infrastructure),
        ("db/migrations/001.sql", FixedCategory::Storage),
    ] {
        assert!(built_in_fixed_categories(path).contains(&category), "{path} is not built-in {category}");
        // The review names no category and claims the fast lane; the designated location decides.
        let judged = judge(
            facts_with(|facts| {
                facts.paths = texts(&[path]);
                facts.fixed = vec![TierFactsFixed { category, paths: texts(&[path]) }];
            }),
            review(),
        );
        assert_eq!(judged.fixed.len(), 1, "{path}");
        assert_eq!((judged.fixed[0].category, judged.fast_lane.as_deref()), (category, None));
        assert_mentions(&judged.reasons, "고정 상향 범주");
        assert_tier(&judged, Tier::High);
    }
}

/// The test file counts for no lane and no size bound, so without a category of its location the change is low.
#[test]
fn a_change_is_high_for_the_location_of_a_test_file_it_adds() {
    let test = "src/auth/guide.test.ts";
    let tested = facts_with(|facts| {
        (facts.lines, facts.files) = (42.0, 2.0);
        facts.paths = texts(&["docs/guide.md", test]);
        facts.added_tests = Some(TierFactsAddedTests { paths: texts(&[test]), lines: 40.0 });
    });
    assert_tier(&judge(tested.clone(), review()), Tier::Low);

    let category = FixedCategory::Permissions;
    let mut fixed = tested.clone();
    fixed.fixed = vec![TierFactsFixed { category, paths: texts(&[test]) }];
    let judged = judge(fixed, review());
    assert_tier(&judged, Tier::High);
    assert_eq!((judged.fixed[0].category, &judged.fixed[0].paths[..]), (category, &texts(&[test])[..]));

    let mut escalated = tested;
    escalated.extra_high = vec![TierFactsExtraHigh { name: "billing".to_owned(), paths: texts(&[test]) }];
    assert_tier(&judge(escalated, review()), Tier::High);
}

#[test]
fn a_fixed_category_the_review_found_applies() {
    let found = judge(
        facts(),
        review_with(|review| {
            review.fixed_categories = vec![PullReviewFixedCategory {
                reason: "widens access".to_owned(),
                evidence: vec![evidence()],
                ..PullReviewFixedCategory::new(FixedCategory::Permissions)
            }];
        }),
    );
    let expected = PullTierJudgmentFixed {
        category: FixedCategory::Permissions,
        paths: Vec::new(),
        reasons: texts(&["widens access"]),
    };
    assert_eq!(found.fixed, [expected]);
    assert_tier(&found, Tier::High);
}

#[test]
fn one_high_or_unknown_perspective_makes_the_tier_high() {
    for which in PERSPECTIVES {
        let high = judge(facts(), review_judging(which, Importance::High));
        assert_tier(&high, Tier::High);
        assert!(!high.unknown_only);
    }
    let unknown = judge(facts(), review_judging(Verification, Importance::Unknown));
    assert_tier(&unknown, Tier::High);
    assert!(unknown.unknown_only);
    assert_holds(&unknown.reasons, "미확인 관점이 있어 high입니다.");
}

#[test]
fn a_diff_that_was_not_read_completely_leaves_the_diff_based_perspectives_unknown() {
    for unread in [None, Some("변경 조회에 실패했습니다.")] {
        let judged = judge(
            facts_with(|facts| {
                facts.complete = false;
                facts.unread = unread.map(str::to_owned);
            }),
            review(),
        );
        for which in [Business, Complexity, Novelty] {
            assert_perspective(&judged, which, Importance::Unknown);
            let reason = unread.unwrap_or("변경 전체를 확인하지 못했습니다.");
            assert_holds(&perspective(&judged, which).reasons, reason);
        }
        if let Some(reason) = unread {
            assert_holds(&judged.reasons, reason);
        }
        assert_tier(&judged, Tier::High);
        assert_eq!(judged.status, PullTierJudgmentStatus::Judged);
        assert!(judged.unknown_only);
        assert_eq!(validation_outcome(&judged, Tier::Low), TierValidationRowOutcome::Unknown);
    }
}

#[test]
fn a_human_floor_raises_and_never_lowers() {
    let judged = |facts, tier| judge_tier(&basis(facts, review()), Some(&floor(tier)));
    let raised = judged(facts(), Tier::Medium);
    assert_eq!(raised.judged, Tier::Low);
    assert_tier(&raised, Tier::Medium);
    assert_holds(&raised.reasons, "사람이 medium로 올렸습니다.");
    let kept = judged(facts_with(|facts| facts.lines = 101.0), Tier::Low);
    assert_tier(&kept, Tier::High);
    assert_eq!(kept.floor, Some(floor(Tier::Low)));
}
