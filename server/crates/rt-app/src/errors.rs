//! What a failure tells the runtime's caller: a code of the runtime contract and nothing else.

use base::Error;
use cruntime::{ProbeFailure, RuntimeError};
use domain::Failure;
use http::StatusCode;
use rt_process::RuntimeFailure;
use rt_sandbox::sandbox::FailedStep;

/// The code of a failure that the runtime or one of its parts reported with one; None for any other. Provider errors,
/// URLs, command output and validation details never become a code.
pub fn code_of(error: &Error) -> Option<RuntimeError> {
    let public = || error.find::<Failure>().and_then(|failure| RuntimeError::parse(failure.code.as_str()));
    RuntimeFailure::code_of(error).or_else(public)
}

/// The readiness step the failure names.
pub(crate) fn failed_step(error: &Error) -> Option<ProbeFailure> {
    error.find::<FailedStep>().map(|step| step.0.clone())
}

/// The status a refused control answers with: malformed input 400, no such job 404, a refusal the caller can reconcile
/// 409, and anything else 503.
pub(crate) fn status_of(code: RuntimeError) -> StatusCode {
    match code {
        RuntimeError::InvalidInput => StatusCode::BAD_REQUEST,
        RuntimeError::NotFound => StatusCode::NOT_FOUND,
        RuntimeError::Unauthenticated => StatusCode::UNAUTHORIZED,
        RuntimeError::Conflict | RuntimeError::NotReady | RuntimeError::OutcomeUnknown => StatusCode::CONFLICT,
        RuntimeError::BudgetExhausted
        | RuntimeError::Cancelled
        | RuntimeError::InternalError
        | RuntimeError::ProviderUnavailable
        | RuntimeError::ToolUnavailable => StatusCode::SERVICE_UNAVAILABLE,
    }
}
