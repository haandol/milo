//! The API's objects outside the canonical store's rows: the canonical bodies too large for a row and each runtime job's
//! input and output, in one versioned S3 bucket.

mod artifacts;
mod grants;

pub use artifacts::{Artifacts, GRANT_LIFETIME, Options, Prepared};
