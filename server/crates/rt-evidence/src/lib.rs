//! The evidence of a work task: the artifacts its workflow steps pass on, and the files of its independent evaluation.

pub mod evaluationfiles;
pub mod workflowartifacts;

use base::Error;
use cruntime::RuntimeError;
use rt_process::RuntimeFailure;

fn invalid_input() -> Error {
    RuntimeFailure(RuntimeError::InvalidInput).into()
}
