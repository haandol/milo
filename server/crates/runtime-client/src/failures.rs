//! What the failures of a call mean to the runner.

use base::{Error, Result};
use cruntime::RuntimeError;
use ctx::Ctx;
use domain::{Code, Failure};
use ports::InfrastructureFailure;

use crate::transport::TransportFailure;

/// The category of a public failure; None for any other error.
pub fn public_code(error: &Error) -> Option<Code> {
    error.find::<Failure>().map(|failure| failure.code)
}

/// The category of an error the runtime reports, each of which is a public one.
pub fn code_of(error: RuntimeError) -> Code {
    Code::parse(error.as_str()).unwrap_or(Code::InternalError)
}

/// The error when it is a public failure, and an unavailable provider otherwise.
pub fn as_public(error: Error) -> Error {
    if error.has::<Failure>() { error } else { Code::ProviderUnavailable.error() }
}

/// A failure of the runtime's own readiness, grants or start, or of a session that was lost: the work starts again from
/// the same point.
pub fn infrastructure(code: Code) -> Error {
    InfrastructureFailure::new(code).into()
}

/// Whether reading an execution's result or status again would not overcome the failure.
pub fn is_follow_fatal(error: &Error) -> bool {
    matches!(
        public_code(error),
        Some(Code::Conflict | Code::ProviderDenied | Code::Forbidden | Code::InvalidInput | Code::NotReady)
    )
}

/// Whether the runtime refused a control before anything ran.
pub fn rejection(error: &Error) -> Option<Code> {
    error
        .find::<TransportFailure>()
        .filter(|failure| failure.is_rejection_confirmed())
        .map(|failure| failure.code())
}

/// Fails once the call was stopped.
pub fn live(ctx: &Ctx) -> Result<()> {
    domain::ensure(!ctx.is_ended(), Code::Cancelled)
}

/// Runs the work as a task and answers its result, or a cancellation as soon as `ctx` ends: work the caller stops
/// waiting for goes on to its own ending, and what it answers is not used.
pub async fn abortable<T: Send + 'static>(
    ctx: &Ctx,
    work: impl Future<Output = Result<T>> + Send + 'static,
) -> Result<T> {
    ctx.settle(work).await.map_err(|_| Code::Cancelled)?
}
