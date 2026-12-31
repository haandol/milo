use std::fmt;

use base::Error;
use cruntime::RuntimeError;

/// A failure of the runtime with the runtime contract's error code. Its text is the code alone, so it never carries
/// command output or provider detail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RuntimeFailure(pub RuntimeError);

impl RuntimeFailure {
    /// The failure with what caused it, which is found among the error's causes and never meant for logs.
    pub fn caused_by(self, cause: impl Into<Error>) -> Error {
        Error::because(self.0.as_str(), [self.into(), cause.into()])
    }

    /// The code of the first failure of the runtime among the error and its causes, outermost first.
    pub fn code_of(error: &Error) -> Option<RuntimeError> {
        error.find::<RuntimeFailure>().map(|failure| failure.0)
    }
}

impl fmt::Display for RuntimeFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0.as_str())
    }
}

impl std::error::Error for RuntimeFailure {}
