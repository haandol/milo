use std::fmt;

use base::{Error, Result};
use cruntime::RuntimeError;
use domain::Failure;
use rt_process::RuntimeFailure;

/// An expectation of the gate that did not hold, in the gate's own words. They are printed, so they never have the output
/// of a command, the provider or the model.
#[derive(Debug)]
pub struct Unmet(pub String);

impl fmt::Display for Unmet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Unmet {}

/// Fails with the expectation unless it holds.
pub fn ensure(holds: bool, expectation: impl Into<String>) -> Result<()> {
    expected(holds.then_some(()), expectation)
}

/// What there must be; fails with the expectation when there is none.
pub fn expected<T>(value: Option<T>, expectation: impl Into<String>) -> Result<T> {
    value.ok_or_else(|| Unmet(expectation.into()).into())
}

/// The runtime's code for a failure; None for one that has none, such as an unmet expectation or a file system error.
pub fn failure_code(error: &Error) -> Option<RuntimeError> {
    RuntimeFailure::code_of(error)
        .or_else(|| error.find::<Failure>().and_then(|failure| RuntimeError::parse(failure.code.as_str())))
}
