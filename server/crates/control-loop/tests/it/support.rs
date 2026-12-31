//! What the tests of the loop and of the controller share.

use std::fmt;

use base::Result;
use domain::{Code, code_of};

/// A failure that says nothing public.
#[derive(Debug)]
pub struct Broken;

impl fmt::Display for Broken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("broken")
    }
}

impl std::error::Error for Broken {}

/// The public code a call failed with; None when it succeeded.
pub fn code<T>(ended: Result<T>) -> Option<Code> {
    ended.err().map(|error| code_of(&error))
}
