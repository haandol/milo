//! The review tiers of Milo pull requests, and what the server does to a pull request by itself.
//!
//! - Rubrics: people mark the tier of example pull requests ([`Automation::mark`]), a rubric is drafted from them,
//!   validated against further ones, and activated, paused or archived by an administrator.
//! - Judgment: [`Automation::process`] has the pull request reviewed, synthesizes its tier from the review and the control
//!   service's own facts, shows it on the provider and requests its reviewers. A member may raise the tier.
//! - Merge: [`Automation::merge`] merges a pull request once qualified people approved the head and every condition holds.
//! - The project's processing mode says how much of this reaches the provider ([`Automation::set_review_mode`]).
//!
//! Model output and provider data are evidence only: they never decide who may act or what is sent. Every remote write is
//! receipted and read back.

mod approvals;
mod automation;
mod display;
mod eligibility;
mod examples;
mod facts;
mod floors;
mod holds;
mod inputs;
mod judgement;
mod merge;
mod merge_queue;
mod merge_record;
mod mode;
mod policies;
mod reconciler;
mod record;
mod review_requests;
mod settlement;
mod tasks;
mod under_tier;
mod validation;
mod waits;
mod withdrawals;
mod writes;
mod written;

#[cfg(test)]
mod tests;

pub use automation::{Automation, Deliveries, PolicyRef, ValidationObserver};
pub use validation::{ProgressRecorder, ValidationProgress, ValidationStep};
