//! Defects the review says were there before the change.

use cruntime::RuntimeSnapshot;
use cstore::{Evidence, Importance, PullTierJudgment, PullTierLabel, ReviewDefect};
use review_domain::tier_comment_body;

use crate::support::{Fixed, snapshot};

fn evidence(path: &str, content: &str, quote: &str) -> Evidence {
    Evidence { path: path.to_owned(), digest: format!("digest:{content}"), quote: quote.to_owned() }
}

fn defect(pre_existing: Option<bool>, evidence: &[&Evidence]) -> ReviewDefect {
    ReviewDefect {
        pre_existing,
        evidence: evidence.iter().map(|item| Evidence::clone(item)).collect(),
        ..ReviewDefect::default()
    }
}

/// The positions of the defects the facts of an otherwise empty change confirm as pre-existing.
fn confirmed(defects: &[ReviewDefect], base: &RuntimeSnapshot, head: &RuntimeSnapshot) -> Option<Vec<f64>> {
    let change = Fixed { defects: defects.to_vec(), ..Fixed::of(base.clone(), head.clone(), &[]) };
    change.plain_facts().pre_existing_defects
}

#[test]
fn a_pre_existing_claim_is_confirmed_only_when_every_quote_is_at_the_base_and_the_head() {
    let head_text = "func old() { return 1 }\nfunc added() { return 2 }\n";
    let head = snapshot(&[("app/orders.go", head_text), ("app/other.go", "other")]);
    let base = snapshot(&[("app/orders.go", "func old() { return 1 }\n")]);
    let old = evidence("app/orders.go", head_text, "func old() { return 1 }");
    let added = evidence("app/orders.go", head_text, "func added() { return 2 }");
    let only_head = evidence("app/other.go", "other", "other");
    let stale = evidence("app/orders.go", "stale", "func old() { return 1 }");
    let cases = [
        ("a quote at both", defect(Some(true), &[&old]), true),
        ("a quote the base lacks", defect(Some(true), &[&added]), false),
        ("one of two quotes the base lacks", defect(Some(true), &[&old, &added]), false),
        ("no quote", defect(Some(true), &[]), false),
        ("the change's own by the review", defect(Some(false), &[&old]), false),
        ("a file the base lacks", defect(Some(true), &[&only_head]), false),
        ("a digest the head does not have", defect(Some(true), &[&stale]), false),
        ("no claim", defect(None, &[&old]), false),
        ("another quote at both", defect(Some(true), &[&old]), true),
    ];
    let positions = cases.iter().enumerate().filter(|(_, (_, _, confirmed))| *confirmed);
    let expected: Vec<f64> = positions.map(|(position, _)| position as f64).collect();
    let defects = cases.map(|(_, defect, _)| defect);
    assert_eq!(confirmed(&defects, &base, &head), Some(expected));

    let unread = RuntimeSnapshot::default();
    assert_eq!(confirmed(&defects, &unread, &head), None);
    assert_eq!(confirmed(&defects, &base, &unread), None);
}

#[test]
fn the_comment_shows_confirmed_pre_existing_defects_apart_from_the_changes_own() {
    let named = |summary: &str, pre_existing| ReviewDefect {
        summary: summary.to_owned(),
        ..defect(Some(pre_existing), &[])
    };
    let perspective = || cstore::PerspectiveResult::new(Importance::Medium);
    let judgment = PullTierJudgment {
        required_approvals: 1.0,
        defects: vec![named("new bug", false), named("claimed old bug", true)],
        pre_existing_defects: Some(vec![ReviewDefect {
            path: Some("app/orders.go".to_owned()),
            ..named("old bug", true)
        }]),
        ..PullTierJudgment::new(
            PullTierLabel::Medium,
            cstore::PullTierJudgmentPerspectives {
                business: perspective(),
                complexity: perspective(),
                novelty: perspective(),
                verification: perspective(),
            },
            cstore::PullTierJudgmentStatus::Judged,
            PullTierLabel::Medium,
        )
    };
    let body = tier_comment_body(&judgment, None, None);
    for part in [
        "### 결함 의심\n- new bug\n- claimed old bug — 기존 결함 표시를 기준 커밋에서 확인하지 못했습니다.",
        "### 기존 결함\n이 변경 전부터 기준 커밋에 있던 결함입니다. 등급을 바꾸지 않습니다.\n- old bug (app/orders.go)",
    ] {
        assert!(body.contains(part), "no {part:?} in {body}");
    }
}
