use base::{Error, err};
use cruntime::RuntimeError;
use domain::Code;
use rt_process::RuntimeFailure;

use crate::expectation::{Unmet, ensure, failure_code};

#[test]
fn a_failure_keeps_only_a_code_of_the_runtime() {
    let unknown = || RuntimeFailure(RuntimeError::OutcomeUnknown);
    for (error, code) in [
        (unknown().into(), Some(RuntimeError::OutcomeUnknown)),
        (Error::from(unknown()).context("probe"), Some(RuntimeError::OutcomeUnknown)),
        (unknown().caused_by(err!("a signal")), Some(RuntimeError::OutcomeUnknown)),
        (Error::because("both", [err!("other"), unknown().into()]), Some(RuntimeError::OutcomeUnknown)),
        (Code::NotReady.error(), Some(RuntimeError::NotReady)),
        // A public failure that the runtime's contract does not know.
        (Code::ProviderDenied.error(), None),
        (ensure(false, "It must hold.").unwrap_err(), None),
        (err!("a file"), None),
    ] {
        assert_eq!(failure_code(&error), code, "{error:?}");
    }
}

#[test]
fn an_unmet_expectation_is_known_by_its_own_words() {
    assert!(ensure(true, "It must hold.").is_ok());
    let error = ensure(false, "It must hold.").unwrap_err();
    assert_eq!(error.find::<Unmet>().unwrap().to_string(), "It must hold.");
}
