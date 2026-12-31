use cruntime::{
    TicketReviewOutput, TicketReviewOutputGoal, TicketReviewOutputIntent, TicketReviewOutputKpi,
    TicketReviewOutputSource, TicketReviewOutputTension,
};
use cstore::TicketTicketReviewStatus::{Failed, Passed};
use cstore::{
    BusinessScenario, Evidence, RequestKind, ScenarioVerification, TicketReviewItems, TicketReviewRequiredItem,
};
use workscope::ticket::*;

use super::{scenario, texts};

fn passing_report() -> TicketReviewOutput {
    let source = TicketReviewOutputSource::Supplemented;
    TicketReviewOutput {
        intent: TicketReviewOutputIntent { present: true, text: "Customers stop abandoning checkout.".into() },
        goal: TicketReviewOutputGoal { present: true, text: "Checkout completes in one step.".into() },
        kpi: TicketReviewOutputKpi { source, text: "Checkout completion rate rises by 5 points.".into() },
        tension: TicketReviewOutputTension { source, text: "Refund requests must not rise.".into() },
    }
}

#[test]
fn a_verdict_fails_on_a_missing_item_or_on_clarification() {
    let mut report = passing_report();
    report.intent = TicketReviewOutputIntent { present: false, text: "made up".into() };
    let (items, missing) = review_items(Some(&report));
    assert_eq!(items.intent, None);
    assert_eq!(missing, [TicketReviewRequiredItem::Intent]);

    let asked = texts(&["q"]);
    assert_eq!(verdict(&missing, RequestKind::Bug, &asked), (Failed, asked.clone()));
    assert_eq!(verdict(&[], RequestKind::Clarification, &texts(&["q", "q"])), (Failed, asked));
    assert_eq!(verdict(&[], RequestKind::ContractChange, &[]), (Passed, vec![]));
}

#[test]
fn no_report_decides_nothing() {
    assert!(report_readable(Some(&passing_report())));
    assert!(!report_readable(None));
    assert_eq!(review_items(None), (TicketReviewItems::default(), vec![]));
}

#[test]
fn a_later_analysis_keeps_a_fixed_reviews_scenarios_only_unchanged() {
    let fixed = [scenario()];
    assert!(scenarios_kept(&fixed, &fixed));
    let mut unmarked = scenario();
    unmarked.behavior = None;
    let mut other_check = scenario();
    other_check.verification.detail = "e".into();
    for changed in [vec![unmarked], vec![other_check], vec![scenario(), scenario()], vec![]] {
        assert!(!scenarios_kept(&fixed, &changed), "{changed:?}");
    }
}

#[test]
fn a_review_keeps_an_analysiss_scenarios_without_their_evidence() {
    let kept = scenario();
    let evidence = vec![Evidence { path: "p".into(), ..Default::default() }];
    let analysed = BusinessScenario {
        id: kept.id.clone(),
        criterion: kept.criterion.clone(),
        input: kept.input.clone(),
        expected_outcome: kept.expected_outcome.clone(),
        behavior: kept.behavior,
        source: kept.source,
        verification: ScenarioVerification {
            source: kept.verification.source,
            kind: kept.verification.kind,
            detail: kept.verification.detail.clone(),
            evidence: evidence.clone(),
        },
        evidence,
        rule_ids: vec![],
        handoff_ids: vec![],
        check_refs: vec![],
    };
    assert_eq!(review_scenarios(&[analysed]), [kept]);
}
