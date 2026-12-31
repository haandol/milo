use base::Error;
use domain::{Code, code_of, contended};
use ports::{
    ClientFailure, InfrastructureFailure, StartRefused, Unsupported, WorkDetached, infrastructure_failure,
};

#[test]
fn an_infrastructure_failure_is_its_public_failure_and_one_of_its_categories() {
    let failure = Error::from(InfrastructureFailure::new(Code::ToolUnavailable)).context("starting");
    assert_eq!(code_of(&failure), Code::ToolUnavailable);
    assert_eq!(infrastructure_failure(&failure), Some(Code::ToolUnavailable));
    // A category a later attempt meets again is no reason to start the work again.
    assert_eq!(infrastructure_failure(&InfrastructureFailure::new(Code::Conflict).into()), None);
    assert_eq!(infrastructure_failure(&Code::NotReady.error()), None);
}

#[test]
fn an_unresolved_execution_is_an_unknown_outcome_that_keeps_what_went_wrong() {
    let failure = Error::from(ClientFailure { primary: Some(Code::Cancelled) });
    assert_eq!(code_of(&failure), Code::OutcomeUnknown);
    assert_eq!(failure.find::<ClientFailure>().unwrap().primary, Some(Code::Cancelled));
    assert_eq!(failure.to_string(), Code::OutcomeUnknown.message());
}

#[test]
fn a_refused_start_is_a_conflict_and_no_lost_write() {
    let refused = Error::from(StartRefused);
    assert_eq!(code_of(&refused), Code::Conflict);
    assert!(refused.has::<StartRefused>() && !contended(&refused));
}

#[test]
fn a_detached_call_and_a_missing_capability_are_no_public_failures() {
    for error in [Error::from(WorkDetached), Error::from(Unsupported)] {
        assert_eq!(code_of(&error), Code::InternalError);
    }
}
