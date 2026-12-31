//! The work runtime's side of the signed object grants a start carries: a presigned GET of the job's input object and a
//! presigned POST policy for its output object.
//!
//! Before any object is read, [`validate_grants`] checks that both name exactly this job's private objects within their
//! limits. [`download_input`] reads the input once and verifies it before it can become work; [`upload_output`] uploads
//! the output once and never takes an ambiguous upload for a success.

mod form;
mod grants;
mod transfer;
pub mod urls;

pub use grants::{DevelopmentObjectStore, ObjectKind, Options, key, validate_grants};
pub use transfer::{download_input, upload_output};

#[cfg(test)]
mod grants_tests;
