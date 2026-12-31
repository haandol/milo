//! Why a text is refused.

use std::fmt;

use crate::reader::Mark;

/// A text that is no YAML, or whose nodes nest deeper than the caller reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    /// The line the problem is reported for. A problem of the grammar names the line before the one it stands on;
    /// one of the first line or of the bytes themselves names none.
    pub line: Option<usize>,
    pub problem: String,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.line {
            Some(line) => write!(f, "yaml: line {line}: {}", self.problem),
            None => write!(f, "yaml: {}", self.problem),
        }
    }
}

impl std::error::Error for Error {}

/// A failure inside the crate, with the positions its line is derived from.
#[derive(Clone, Debug)]
pub(crate) struct Fault {
    problem: &'static str,
    /// Where the construct that failed begins.
    context: Option<Mark>,
    /// Where the problem is.
    at: Option<Mark>,
    /// How far the line the fault names is from the line of its mark, which counts from zero.
    offset: usize,
}

impl Fault {
    /// The bytes are no text YAML allows.
    pub(crate) fn of_bytes(problem: &'static str) -> Fault {
        Fault { problem, context: None, at: None, offset: 0 }
    }

    /// The characters form no token.
    pub(crate) fn of_token(problem: &'static str, context: Mark, at: Mark) -> Fault {
        Fault { problem, context: Some(context), at: Some(at), offset: 1 }
    }

    /// The tokens form no node.
    pub(crate) fn of_grammar(problem: &'static str, context: Option<Mark>, at: Mark) -> Fault {
        Fault { problem, context, at: Some(at), offset: 0 }
    }

    /// This fault, met after `earlier` had been put aside: it keeps the positions this one does not set.
    pub(crate) fn after(self, earlier: Option<Fault>) -> Fault {
        let Some(earlier) = earlier else { return self };
        Fault { context: self.context.or(earlier.context), at: self.at.or(earlier.at), ..self }
    }
}

impl From<Fault> for Error {
    fn from(fault: Fault) -> Error {
        let line = [fault.context, fault.at].into_iter().flatten().map(|mark| mark.line).find(|&line| line != 0);
        Error { line: line.map(|line| line + fault.offset), problem: fault.problem.to_owned() }
    }
}
