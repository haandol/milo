//! What a round's failures mean to the step that meets them. A failure with a runtime error code is a
//! [`RuntimeFailure`]; any other one, such as a malformed answer or a file that could not be read, has no code, and the
//! round it ends is `invalid_input`.

use base::Error;
use cruntime::RuntimeError;
use rt_process::RuntimeFailure;

pub(crate) fn failure(code: RuntimeError) -> Error {
    RuntimeFailure(code).into()
}

/// Whether the failure is an unconfirmed end, which no step ever turns into a result.
pub(crate) fn is_fatal(error: &Error) -> bool {
    RuntimeFailure::code_of(error) == Some(RuntimeError::OutcomeUnknown)
}

/// Whether the failure ends the round rather than only the step or model output that met it.
pub(crate) fn is_stopping(error: &Error) -> bool {
    use RuntimeError::{BudgetExhausted, Cancelled, OutcomeUnknown};
    matches!(RuntimeFailure::code_of(error), Some(OutcomeUnknown | Cancelled | BudgetExhausted))
}
