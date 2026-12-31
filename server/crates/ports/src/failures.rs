//! How isolated work fails beyond the public failures.

use std::error::Error as StdError;
use std::fmt;

use base::Error;
use domain::{Code, Failure};

/// A failure of the runtime's own readiness, grants or start, or an execution that was never sent or lost its session
/// without a result: the work starts again from the same point. It is the public failure of its code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InfrastructureFailure {
    cause: Failure,
}

impl InfrastructureFailure {
    pub fn new(code: Code) -> InfrastructureFailure {
        InfrastructureFailure { cause: Failure { code } }
    }

    pub fn code(self) -> Code {
        self.cause.code
    }
}

impl fmt::Display for InfrastructureFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.cause, f)
    }
}

impl StdError for InfrastructureFailure {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        Some(&self.cause)
    }
}

/// The categories of the runtime's own readiness, grants and start that a later attempt may not meet.
pub const INFRASTRUCTURE: [Code; 3] = [Code::ProviderUnavailable, Code::ToolUnavailable, Code::NotReady];

/// The category of an infrastructure failure, one of [`INFRASTRUCTURE`]; None for every other error.
pub fn infrastructure_failure(error: &Error) -> Option<Code> {
    let failure = error.find::<InfrastructureFailure>()?;
    INFRASTRUCTURE.contains(&failure.code()).then_some(failure.code())
}

/// The end of a call whose step ended while its work kept running.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkDetached;

impl fmt::Display for WorkDetached {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the step ended while its work kept running")
    }
}

impl StdError for WorkDetached {}

/// Why a call sent nothing after recording its execution: the record was settled as never started meanwhile (a later
/// step following it, or a read of the run's executions), or the step or run no longer waits for it. It is a conflict;
/// the work never started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StartRefused;

static CONFLICT: Failure = Failure { code: Code::Conflict };

impl fmt::Display for StartRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the recorded execution is settled or no longer awaited; nothing was sent: {CONFLICT}")
    }
}

impl StdError for StartRefused {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        Some(&CONFLICT)
    }
}

/// An execution whose outcome is unresolved, which makes it unsafe to continue: it is an `outcome_unknown` failure that
/// keeps the category of what went wrong first, when there is one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClientFailure {
    pub primary: Option<Code>,
}

static OUTCOME_UNKNOWN: Failure = Failure { code: Code::OutcomeUnknown };

impl fmt::Display for ClientFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&OUTCOME_UNKNOWN, f)
    }
}

impl StdError for ClientFailure {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        Some(&OUTCOME_UNKNOWN)
    }
}

/// A runner's answer to what it cannot do at all, as opposed to what failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unsupported;

impl fmt::Display for Unsupported {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("unsupported operation")
    }
}

impl StdError for Unsupported {}
