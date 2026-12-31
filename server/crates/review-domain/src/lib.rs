//! The rules a pull request is reviewed by.
//!
//! - [`review_facts()`]: what the control service itself establishes about a change from its diff and the fixed commits: the
//!   dependencies it brings in, the tests and checks it weakens, the units and business boundaries it touches, and the
//!   existing code the review cited.
//! - [`verify_business_change`] and [`business_verification_passed`]: whether a change does what the business scope its
//!   request fixed says, and whether a run's stored proof of that still holds.
//! - [`activation_problems`], [`revalidation`], [`rubric_content`] and [`derive_rubric`]: the rules of a tier rubric.
//! - [`tier_comment_body`] and the other comment bodies: the one Milo comment on a pull request.
//!
//! Nothing here does I/O; the YAML and factory definition parsers the facts need are passed in ([`Readers`]). Values whose
//! digests are compared with stored ones are taken as JSON in its stored key order.

mod block;
mod boundaries;
mod business_proof;
mod business_verification;
mod check_changes;
mod code_dependencies;
mod declarations;
mod digest;
mod formats;
mod inline_declarations;
mod pull_rules;
mod reasons;
mod review_facts;
mod rubric;
mod rubric_draft;
mod similar;
mod source;
mod test_changes;
mod test_regions;
mod text;
mod tier_comment;
mod weakening;

#[cfg(test)]
mod check_changes_tests;
#[cfg(test)]
mod dependencies_tests;
#[cfg(test)]
mod fixtures;
#[cfg(test)]
mod test_regions_tests;

pub use boundaries::{Boundaries, business_boundaries};
pub use business_proof::business_verification_passed;
pub use business_verification::{BusinessChange, verify_business_change};
pub use check_changes::Readers;
pub use digest::evidence_payload;
pub use pull_rules::*;
pub use reasons::*;
pub use review_facts::{FactInput, review_facts};
pub use rubric::*;
pub use rubric_draft::*;
pub use tier_comment::*;
