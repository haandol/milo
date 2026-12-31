use std::collections::HashSet;

use cstore::PullTierLabel;
use domain::tier_above;

/// One product-evaluation case: the review tier its assignee confirmed before the evaluation and the judged tier.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClassificationObservation {
    pub id: String,
    pub expected: PullTierLabel,
    /// None for a case without an evidence-backed judgment: the review stopped, or an unknown perspective alone made it
    /// high.
    pub judged: Option<PullTierLabel>,
    pub used_for_training: bool,
    pub human_confirmed: bool,
}

/// The product evaluation's measurement of a population of cases.
#[derive(Clone, Debug, PartialEq)]
pub struct ClassificationEvaluation {
    pub population: usize,
    /// The cases confirmed as each tier.
    pub low: usize,
    pub medium: usize,
    pub high: usize,
    /// The cases judged below and above their confirmed tier, and those without a judgment.
    pub under: usize,
    pub over: usize,
    pub unknown: usize,
    /// Whether the population is the one the evaluation requires.
    pub valid: bool,
    /// The share of the 20 low cases judged low.
    pub low_recall: f64,
    /// The share of all 40 cases judged above their confirmed tier.
    pub over_rate: f64,
    pub required_met: bool,
    pub improvement_target_met: bool,
}

const LOW_CASES: usize = 20;
const CASES: usize = 40;

/// Measures review tiers on the product evaluation's 40 human-confirmed cases kept apart from derivation: 20 low and
/// 20 medium or high with at least one of each, every id distinct. It passes only with no case judged too low and at
/// least one low case judged low, so judging everything high fails. Cases without a judgment stay in both
/// denominators. The improvement target is a low recall of at least 0.6.
pub fn evaluate_classification(observations: &[ClassificationObservation]) -> ClassificationEvaluation {
    let count =
        |holds: &dyn Fn(&ClassificationObservation) -> bool| observations.iter().filter(|row| holds(row)).count();
    let low = count(&|row| row.expected == PullTierLabel::Low);
    let medium = count(&|row| row.expected == PullTierLabel::Medium);
    let high = count(&|row| row.expected == PullTierLabel::High);
    let under = count(&|row| row.judged.is_some_and(|judged| tier_above(row.expected, judged)));
    let over = count(&|row| row.judged.is_some_and(|judged| tier_above(judged, row.expected)));
    let low_judged_low = count(&|row| row.expected == PullTierLabel::Low && row.judged == Some(PullTierLabel::Low));
    let ids: HashSet<&str> = observations.iter().map(|row| row.id.as_str()).collect();
    let valid = observations.len() == CASES
        && ids.len() == CASES
        && low == LOW_CASES
        && medium >= 1
        && high >= 1
        && observations.iter().all(|row| row.human_confirmed && !row.used_for_training);
    let low_recall = low_judged_low as f64 / LOW_CASES as f64;
    ClassificationEvaluation {
        population: observations.len(),
        low,
        medium,
        high,
        under,
        over,
        unknown: count(&|row| row.judged.is_none()),
        valid,
        low_recall,
        over_rate: over as f64 / CASES as f64,
        required_met: valid && under == 0 && low_judged_low >= 1,
        improvement_target_met: valid && low_recall >= 0.6,
    }
}
