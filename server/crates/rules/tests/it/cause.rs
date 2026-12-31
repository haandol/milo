use cstore::Cause;
use jsjson::{Object, Value, obj};
use rules::cause::*;

use crate::support::recorded;

#[test]
fn the_causes_and_what_they_let_change_are_the_recorded_ones() {
    let names = |causes: &[Cause]| -> Value { causes.iter().map(|cause| cause.as_str()).collect() };
    let targets_of = |cause: Cause| -> Value { targets(cause).iter().map(|target| target.as_str()).collect() };
    let targets: Object = FAILURE_CAUSES.iter().map(|cause| (cause.as_str(), targets_of(*cause))).collect();
    let rules = obj! {
        "failureCauses" => names(&FAILURE_CAUSES),
        "causeTargets" => targets,
        "patternCauses" => names(&PATTERN_CAUSES),
        "patternMinRequests" => PATTERN_MIN_REQUESTS,
        "meaningCauses" => names(&MEANING_CAUSES),
    };
    assert_eq!(rules.to_json(), recorded("causes.json").to_json());
    assert!(Cause::ALL.iter().all(|cause| FAILURE_CAUSES.contains(cause)), "a cause is not one a review assigns");
}

#[test]
fn a_cause_allows_exactly_its_targets() {
    assert!(allows(Cause::KnowledgeGap, ProposalTarget::Baseline));
    assert!(allows(Cause::RequirementUnclear, ProposalTarget::Decision));
    assert!(allows(Cause::WorkflowInefficient, ProposalTarget::Profile));
    assert!(!allows(Cause::KnowledgeGap, ProposalTarget::Profile));
    assert!(!allows(Cause::EvaluationInaccurate, ProposalTarget::Profile));
    assert!(!allows(Cause::Incidental, ProposalTarget::Decision));
}
