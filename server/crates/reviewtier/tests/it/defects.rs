use cstore::{PullReview, ReviewDefect, TierFacts};
use reviewtier::Tier::{Low, Medium};

use crate::support::*;

fn defect(summary: &str, pre_existing: bool) -> ReviewDefect {
    ReviewDefect {
        summary: summary.to_owned(),
        title: Some(summary.to_owned()),
        pre_existing: Some(pre_existing),
        evidence: vec![evidence()],
        path: None,
    }
}

fn finding(defects: &[ReviewDefect]) -> PullReview {
    review_with(|review| review.defects = defects.to_vec())
}

fn confirming(position: f64) -> TierFacts {
    facts_with(|facts| facts.pre_existing_defects = Some(vec![position]))
}

/// A confirmed pre-existing defect changes no tier and is shown apart; an unconfirmed claim and the change's own defect
/// keep the pull request above low.
#[test]
fn only_the_changes_own_defects_keep_a_pull_request_above_low() {
    assert_tier(&judge(facts(), review()), Low);
    let (old, new) = (defect("old", true), defect("new", false));

    let confirmed = judge(confirming(0.0), finding(std::slice::from_ref(&old)));
    assert_tier(&confirmed, Low);
    assert_eq!(confirmed.defects, []);
    assert_eq!(confirmed.pre_existing_defects.as_deref(), Some([old.clone()].as_slice()));
    assert_mentions(&confirmed.reasons, "기존 결함 1건은 등급을 바꾸지 않습니다");

    let unconfirmed = judge(facts(), finding(std::slice::from_ref(&old)));
    assert_tier(&unconfirmed, Medium);
    assert_eq!(unconfirmed.defects, std::slice::from_ref(&old));
    assert_eq!(unconfirmed.pre_existing_defects, None);

    let mixed = judge(confirming(1.0), finding(&[new.clone(), old.clone()]));
    assert_tier(&mixed, Medium);
    assert_eq!(mixed.defects, [new]);
    assert_eq!(mixed.pre_existing_defects, Some(vec![old]));
}

/// Facts recorded before the confirmation existed confirm nothing, so every defect of such a basis stays the change's
/// own.
#[test]
fn a_basis_without_confirmed_positions_keeps_every_defect() {
    let recorded =
        ReviewDefect { summary: "recorded".to_owned(), evidence: vec![evidence()], ..Default::default() };
    let judged = judge(facts(), finding(std::slice::from_ref(&recorded)));
    assert_tier(&judged, Medium);
    assert_eq!(judged.defects, [recorded]);
    assert_eq!(judged.pre_existing_defects, None);
}
