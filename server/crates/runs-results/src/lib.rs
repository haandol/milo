//! What workers return for runs and what the server accepts of it.
//!
//! - [`CandidateResults`] records the answer of each kind of run in one canonical transaction:
//!   [`accept`](CandidateResults::accept) a baseline, a business model, an analysis, a decision, a review or a build of a
//!   change, [`accept_plan`](CandidateResults::accept_plan) the plan of a change run and
//!   [`accept_evaluation`](CandidateResults::accept_evaluation) the evaluation of its build. A candidate is a claim: the
//!   control service checks it against what it fixed for the run and decides what follows.
//! - [`ordered_candidate`] puts a candidate's members in the order its contract states them, which stored records keep.
//! - What the steps of a run also record of a round: [`round_usage`], [`usage_after`], [`rate_limits_after`],
//!   [`used_allowance`], [`reported_hooks`], [`verification_record`] and [`run_stall_limit`].

mod analysis;
mod baseline;
mod change;
mod decision;
mod evaluation;
mod hooks;
mod ontology;
mod phases;
mod plan;
mod results;
mod screens;
mod shape;
#[cfg(test)]
mod shape_tests;
mod ui_report;
mod usage;
mod values;
mod verification;
mod workflow;

pub use hooks::reported_hooks;
pub use phases::run_stall_limit;
pub use results::{CandidateResults, SCOPE_REVIEW};
pub use shape::ordered_candidate;
pub use ui_report::ui_test_report_id;
pub use usage::{rate_limits_after, round_usage, usage_after, used_allowance};
pub use verification::verification_record;
