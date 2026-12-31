//! Projects: their connection to a repository, their members and profiles, the approval of their decisions, and what
//! Milo writes to their providers.
//!
//! - [`Projects`] are the services: connecting and reconnecting, membership and reviewers, profile revisions and the
//!   selection of the active profile.
//! - [`DecisionApprovals`] are the rules approved decisions are used by.
//! - [`perform`] makes one external write under a receipt: once it is admitted it is sent at most once, and from then on
//!   only read back.
//! - [`project_operations`] are the operational settings applied to a project's work.

mod approvals;
mod connections;
mod members;
mod operations;
mod profiles;
mod project_input;
#[cfg(test)]
mod project_input_tests;
mod projects;
mod receipts;

pub use approvals::DecisionApprovals;
pub use members::{ReviewerInput, reviewer_id};
pub use operations::{factory_loop_operations, project_operations, projects_operations};
pub use projects::{FeedbackInput, Projects};
pub use receipts::{
    ExternalWrite, Receipt, may_have_applied, perform, read_back, receipt_id, release_unsent_operations, sequenced,
};
