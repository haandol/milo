//! What becomes of finished work's reviews: which work is reviewed on what evidence, who may start a review, what a
//! review's answer may state, and when a write Milo sent to a pull request under review is read back.
//!
//! - [`sync_review_targets`] keeps one review per finished run and per processing iteration of a request, each with the
//!   evidence it is judged on, and records what a later change showed of an adopted evolution.
//! - [`ensure_review_admission`], [`review_owner`] and [`exact_target`] decide who may start one and what its proposals
//!   bind.
//! - [`accept_review`] takes a review run's answer: only what its frozen evidence holds may be cited, and what the evidence
//!   itself shows cannot be talked away.
//! - [`unsettled_tier_write`], [`unclear_merge`] and [`merge_stopped`] are the rules of the pull request writes that review
//!   processing sends.

mod acceptance;
mod admission;
mod evidence;
mod known_findings;
mod proposals;
mod pull_writes;
mod reflection;
mod signals;
mod targets;
mod values;

pub use acceptance::accept_review;
pub use admission::{ensure_review_admission, exact_target, review_owner};
pub use evidence::{iteration_id, review_evidence_digest};
pub use pull_writes::{merge_stopped, unclear_merge, unsettled_tier_write};
pub use targets::{is_reviewable, sync_review_targets};
