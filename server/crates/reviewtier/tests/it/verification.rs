use cstore::ReviewPerspective::Verification;
use cstore::{
    CheckKind, DevelopmentCheck, Importance, TierFacts, TierFactsBehaviors, VerificationGap, VerificationStrength,
};
use reviewtier::Tier;

use crate::support::*;

/// The strength of checks declaring the kinds, None declaring none, as the facts fix it.
fn strength(kinds: &[Option<CheckKind>]) -> VerificationStrength {
    let checks: Vec<DevelopmentCheck> = kinds
        .iter()
        .map(|kind| DevelopmentCheck {
            name: "check".to_owned(),
            command: texts(&["x"]),
            kind: *kind,
            ..Default::default()
        })
        .collect();
    domain::verification_strength(&checks)
}

fn facts_of(strength: VerificationStrength) -> TierFacts {
    facts_with(|facts| facts.verification_strength = Some(strength))
}

/// The strength is shown, and everything else is judged as without it.
#[track_caller]
fn assert_only_shown(strength: VerificationStrength) {
    let plain = judge(facts(), review());
    assert_tier(&plain, Tier::Low);
    assert_eq!(plain.verification_strength, None);
    let mut judged = judge(facts_of(strength.clone()), review());
    assert_eq!(judged.verification_strength.take(), Some(strength));
    assert_eq!(judged, plain);
}

#[test]
fn a_strength_fixed_before_declarations_were_recorded_is_only_shown() {
    let both = [VerificationGap::Static, VerificationGap::Test];
    for (kinds, missing) in
        [(&[CheckKind::Other][..], &both[..]), (&[], &both), (&[CheckKind::Type, CheckKind::Test], &[])]
    {
        assert_only_shown(VerificationStrength {
            declared: None,
            kinds: kinds.to_vec(),
            missing: missing.to_vec(),
        });
    }
    // A medium judgment keeps its tier too.
    let mut unexecuted = facts_with(|facts| facts.behaviors.unexecuted = Some(texts(&["s1"])));
    assert_tier(&judge(unexecuted.clone(), review()), Tier::Medium);
    unexecuted.verification_strength = Some(VerificationStrength { missing: both.to_vec(), ..Default::default() });
    assert_tier(&judge(unexecuted, review()), Tier::Medium);
}

#[test]
fn a_complete_or_undeclared_strength_is_only_shown() {
    for kinds in [
        &[Some(CheckKind::Type), Some(CheckKind::Test)][..],
        &[Some(CheckKind::Lint), Some(CheckKind::Test), None],
        &[None, None],
        &[],
    ] {
        assert_only_shown(strength(kinds));
    }
}

#[test]
fn a_declared_kind_keeps_a_verification_gap_above_low() {
    let plain = judge(facts(), review());
    for (kinds, gap) in [
        (&[Some(CheckKind::Lint)][..], "테스트(test)"),
        (&[Some(CheckKind::Test), None], "정적 검사(type 또는 lint)"),
        // `other` is a declaration: the project has told Milo what its check is, and it is neither.
        (&[Some(CheckKind::Other)], "정적 검사(type 또는 lint)와 테스트(test)"),
    ] {
        let judged = judge(facts_of(strength(kinds)), review());
        assert_tier(&judged, Tier::Medium);
        assert_perspective(&judged, Verification, Importance::Medium);
        assert_holds(
            &judged.perspectives.verification.reasons,
            &format!("검사 종류를 선언한 프로젝트의 등록 검사에 {gap}가 없어 low가 아닙니다."),
        );
        // Only the verification perspective moves.
        assert_eq!(judged.perspectives.business, plain.perspectives.business);
        assert_eq!(judged.perspectives.complexity, plain.perspectives.complexity);
        assert_eq!(judged.perspectives.novelty, plain.perspectives.novelty);
    }
}

#[test]
fn a_verification_gap_joins_what_else_the_perspective_is_judged_by() {
    let lint_only = strength(&[Some(CheckKind::Lint)]);
    // A rubric validation case judges as a live judgment does.
    let validation = facts_with(|facts| {
        facts.behaviors = TierFactsBehaviors { assumed: Some(true), ..Default::default() };
        facts.verification_strength = Some(lint_only.clone());
    });
    assert_perspective(&judge(validation, review()), Verification, Importance::Medium);
    // A perspective another rule already holds above low keeps that rule's reason and adds the gap.
    let unexecuted = facts_with(|facts| {
        facts.behaviors.unexecuted = Some(texts(&["s1"]));
        facts.verification_strength = Some(lint_only.clone());
    });
    let judged = judge(unexecuted, review());
    assert_perspective(&judged, Verification, Importance::Medium);
    let reasons = &judged.perspectives.verification.reasons;
    assert!(reasons[0].starts_with("평가가 실행 근거 없이"), "{reasons:?}");
    assert_mentions(&reasons[1..], "등록 검사에 테스트(test)가 없어");
    // A review that judges the perspective high keeps it high.
    let high = judge(facts_of(lint_only), review_judging(Verification, Importance::High));
    assert_perspective(&high, Verification, Importance::High);
}
