//! What the product evaluation may claim of the review tiers.

use cstore::PullTierLabel::{High, Low, Medium};
use workscope::baseline::{ClassificationEvaluation, ClassificationObservation, evaluate_classification};

/// The forty fixed cases: 20 low, 10 medium and 10 high, every one judged as confirmed.
fn population() -> Vec<ClassificationObservation> {
    (0..40)
        .map(|index| {
            let expected = match index {
                0..20 => Low,
                20..30 => Medium,
                _ => High,
            };
            ClassificationObservation {
                id: index.to_string(),
                expected,
                judged: Some(expected),
                used_for_training: false,
                human_confirmed: true,
            }
        })
        .collect()
}

/// The population after a change of its cases.
fn evaluated(change: impl FnOnce(&mut Vec<ClassificationObservation>)) -> ClassificationEvaluation {
    let mut cases = population();
    change(&mut cases);
    evaluate_classification(&cases)
}

#[test]
fn low_recall_and_the_over_tier_ratio_keep_unknown_cases_in_their_denominators() {
    let mut cases = population();
    for case in &mut cases[12..20] {
        case.judged = Some(Medium);
    }
    cases[20].judged = Some(High);
    cases[0].judged = None;
    let expected = ClassificationEvaluation {
        population: 40,
        low: 20,
        medium: 10,
        high: 10,
        under: 0,
        over: 9,
        unknown: 1,
        valid: true,
        low_recall: 11.0 / 20.0,
        over_rate: 9.0 / 40.0,
        required_met: true,
        improvement_target_met: false,
    };
    assert_eq!(evaluate_classification(&cases), expected);
    cases[0].judged = Some(Low);
    let improved = evaluate_classification(&cases);
    assert_eq!(improved.low_recall, 0.6);
    assert!(improved.improvement_target_met);
}

#[test]
fn any_case_judged_too_low_fails() {
    for (index, judged) in [(35, Medium), (25, Low)] {
        let evaluation = evaluated(|cases| cases[index].judged = Some(judged));
        assert_eq!(evaluation.under, 1);
        assert!(!evaluation.required_met);
    }
}

#[test]
fn judging_every_case_high_fails() {
    let mut cases = population();
    for case in &mut cases {
        case.judged = Some(High);
    }
    let evaluation = evaluate_classification(&cases);
    assert_eq!((evaluation.under, evaluation.over), (0, 30));
    assert_eq!((evaluation.low_recall, evaluation.over_rate), (0.0, 30.0 / 40.0));
    assert!(!evaluation.required_met);
    cases[0].judged = Some(Low);
    assert!(evaluate_classification(&cases).required_met);
}

#[test]
fn a_sample_without_every_tier_or_with_reused_unconfirmed_or_repeated_cases_is_invalid() {
    for (missing, instead) in [(High, Medium), (Medium, High)] {
        let evaluation = evaluated(|cases| {
            for case in cases.iter_mut().filter(|case| case.expected == missing) {
                (case.expected, case.judged) = (instead, Some(instead));
            }
        });
        assert_eq!(if missing == High { evaluation.high } else { evaluation.medium }, 0);
        assert!(!evaluation.valid && !evaluation.required_met, "{missing:?}");
    }
    let reused = evaluated(|cases| cases[0].used_for_training = true);
    assert!(!reused.valid && !reused.required_met);
    assert!(!evaluated(|cases| cases[39].human_confirmed = false).required_met);
    assert!(!evaluated(|cases| cases[1].id = "0".into()).required_met);

    let short = evaluated(|cases| drop(cases.remove(0)));
    assert_eq!(short.population, 39);
    assert!(!short.valid && !short.required_met);
    let empty = evaluate_classification(&[]);
    assert_eq!((empty.low_recall, empty.over_rate, empty.required_met), (0.0, 0.0, false));
}
