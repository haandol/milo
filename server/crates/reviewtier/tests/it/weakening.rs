use cstore::{
    ActiveRubric, FixedCategory, Importance, PullReview, PullReviewWeakening, PullTierBasis,
    PullTierJudgmentWeakening, TierFacts, TierFactsFixed, TierFactsWeakening,
};
use reviewtier::Tier::High;
use reviewtier::{built_in_fixed_categories, judge_tier};

use crate::support::*;

const WEAKENS: &str = "약화 변경입니다. Milo는 병합하지 않으며 사람이 직접 병합해야 합니다.";
const CI: &str = ".github/workflows/ci.yml";

fn fixed(category: FixedCategory, path: &str) -> TierFactsFixed {
    TierFactsFixed { category, paths: texts(&[path]) }
}

/// A change of the CI definition with the weakening signals.
fn ci_change(signals: TierFactsWeakening) -> TierFacts {
    facts_with(|facts| {
        facts.paths = texts(&[CI]);
        facts.fixed = vec![fixed(FixedCategory::Ci, CI)];
        facts.weakening = signals;
    })
}

fn signals(change: impl FnOnce(&mut TierFactsWeakening)) -> TierFacts {
    facts_with(|facts| change(&mut facts.weakening))
}

/// A review that says nothing about weakening.
fn silent() -> PullReview {
    review_with(|review| review.weakening = PullReviewWeakening::default())
}

/// A review that says, with evidence, that the change does not weaken.
fn clearing(reason: &str) -> PullReview {
    review_with(|review| review.weakening.reasons = texts(&[reason]))
}

#[test]
fn a_fixed_category_is_cleared_only_with_matched_evidence() {
    let judged = |evidence_matched| {
        let signals = TierFactsWeakening { evidence_matched, ..Default::default() };
        judge(ci_change(signals), clearing("Only reorganises CI."))
    };
    for matched in [None, Some(false)] {
        let judged = judged(matched);
        assert!(judged.weakening.weakens, "an unmatched clearing cleared the presumption");
        assert_mentions(&judged.weakening.reasons, "고정 상향 범주를 바꾸었습니다.");
        assert_tier(&judged, High);
    }
    let cleared = judged(Some(true));
    assert!(!cleared.weakening.weakens, "{:?}", cleared.weakening.reasons);
    // The change still is a fixed category.
    assert_tier(&cleared, High);
}

#[test]
fn a_removed_required_check_weakens_whatever_the_review_says() {
    for removed in
        [".github/workflows/ci.yml test", "Jenkinsfile test (작업 단위로 판정하지 못함)", "MILO.md requiredCi lint"]
    {
        let signals = TierFactsWeakening {
            removed_checks: texts(&[removed]),
            evidence_matched: Some(true),
            ..Default::default()
        };
        let judged = judge(ci_change(signals), clearing("Only reorganises CI."));
        assert!(judged.weakening.weakens);
        assert_holds(&judged.weakening.reasons, &format!("등록 검사 또는 필수 CI 제거: {removed}"));
    }
}

#[test]
fn a_changed_assertion_weakens_until_matched_evidence_clears_it() {
    for path in ["tests/total.test.ts", "tests/order.test.ts"] {
        let mut changed = signals(|signals| signals.changed_assertions = Some(texts(&[path])));
        for unmatched in [review(), silent()] {
            let judged = judge(changed.clone(), unmatched);
            assert!(judged.weakening.weakens);
            assert_mentions(&judged.weakening.reasons, &format!("테스트 단언을 지우거나 바꿨습니다: {path}"));
        }
        changed.weakening.evidence_matched = Some(true);
        assert!(!judge(changed, clearing("Only renames.")).weakening.weakens);
    }
}

#[test]
fn removed_assertions_weaken_whatever_the_review_says() {
    let decreased = signals(|signals| {
        signals.removed_assertions = texts(&["src/lib.rs"]);
        signals.evidence_matched = Some(true);
    });
    assert_eq!(
        judge(decreased, clearing("Tests moved.")).weakening,
        PullTierJudgmentWeakening { weakens: true, reasons: texts(&["테스트 단언 삭제: src/lib.rs"]) }
    );
}

#[test]
fn a_deleted_test_line_of_any_language_weakens() {
    for path in ["tests/OrderTests.cs", "orders/order_test.go", "src/test/kotlin/OrderTest.kt", "src/lib.rs"] {
        let removed = signals(|signals| signals.removed_assertions = texts(&[path]));
        let changed = signals(|signals| signals.changed_assertions = Some(texts(&[path])));
        for facts in [removed, changed] {
            let judged = judge(facts, silent());
            assert!(judged.weakening.weakens && judged.fast_lane.is_none(), "{path}");
            assert_tier(&judged, High);
            assert_holds(&judged.reasons, WEAKENS);
        }
    }
    assert!(!judge(facts(), silent()).weakening.weakens, "a change without a signal weakened");
}

#[test]
fn a_deleted_test_weakens() {
    for path in [
        "Tests/AppTests/OrderTests.swift",
        "orders/tests.py",
        "src/lib.rs",
        "src/snapshots/orders__total.snap",
        "tests/order.test.ts",
    ] {
        let judged = judge(signals(|signals| signals.deleted_tests = texts(&[path])), silent());
        assert!(judged.weakening.weakens);
        assert_mentions(&judged.weakening.reasons, &format!("테스트를 지웠습니다: {path}."));
        assert_tier(&judged, High);
        assert_holds(&judged.reasons, WEAKENS);
    }
}

#[test]
fn a_review_clears_only_by_stating_no_weakening_with_a_reason_and_evidence() {
    let claims = [
        PullReviewWeakening::default(),
        PullReviewWeakening { weakens: Some(false), evidence: vec![evidence()], ..Default::default() },
        PullReviewWeakening { weakens: Some(false), reasons: texts(&["fine"]), ..Default::default() },
    ];
    for claim in claims {
        // The evidence matches, so only what the claim lacks keeps the presumption.
        let ci = ci_change(TierFactsWeakening { evidence_matched: Some(true), ..Default::default() });
        let judged = judge(ci, review_with(|review| review.weakening = claim.clone()));
        assert!(judged.weakening.weakens, "{claim:?} cleared the presumption");
    }
}

#[test]
fn the_factory_definition_is_instructions_and_ci() {
    let path = domain::FACTORY_PATH;
    assert_eq!(path, "MILO.md");
    assert_eq!(built_in_fixed_categories(path), [FixedCategory::Instructions, FixedCategory::Ci]);
    let mut changed = facts_with(|facts| {
        facts.paths = texts(&[path]);
        facts.fixed = vec![fixed(FixedCategory::Instructions, path), fixed(FixedCategory::Ci, path)];
        facts.weakening.evidence_matched = Some(true);
    });
    for rubric in [Some(active_rubric()), None] {
        let basis = PullTierBasis { rubric, ..basis(changed.clone(), clearing("Only rewords the prompt.")) };
        let judged = judge_tier(&basis, None);
        assert_tier(&judged, High);
        // A prompt change keeps every gate, so matched evidence clears the presumption.
        assert_eq!(judged.weakening, PullTierJudgmentWeakening::default());
    }
    changed.weakening.evidence_matched = Some(false);
    assert!(judge(changed, review()).weakening.weakens);
}

#[test]
fn a_repair_round_that_changed_checks_weakens_whatever_the_review_says() {
    let assessment = PullReview {
        weakening: PullReviewWeakening {
            weakens: Some(false),
            reasons: texts(&["Only reorganises CI jobs."]),
            evidence: vec![evidence()],
        },
        ..PullReview::new(Importance::Unknown)
    };
    let repaired = TierFactsWeakening { repaired_checks: Some(texts(&[CI])), ..Default::default() };
    let removed =
        TierFactsWeakening { removed_checks: texts(&[".github/workflows/ci.yml test"]), ..Default::default() };
    for signals in [repaired, removed] {
        let facts = facts_with(|facts| {
            facts.weakening = TierFactsWeakening { evidence_matched: Some(true), ..signals };
        });
        let basis =
            PullTierBasis { rubric: None::<ActiveRubric>, review: None, ..basis(facts, assessment.clone()) };
        assert!(judge_tier(&basis, None).weakening.weakens);
    }
}
