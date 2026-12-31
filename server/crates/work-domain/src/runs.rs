//! The rules of runs: the order in which waiting work starts and the limits it starts under, what each round of a run
//! adds to its record, and the texts a candidate's judgment gives.

mod candidate_rules;
mod claim_policy;
mod round_progress;
mod usage;

pub use candidate_rules::{
    FIXED_SCENARIOS_CHANGED, GUIDANCE_FILES, HARNESS_FILES, MISSING_TEST_REASON, UNSTATED_QUESTION, consumed,
    is_harness_path, other_repository_question, repeated_failure_reason,
};
pub use claim_policy::{QueuedWork, claim_order, concurrency_capped, is_factory_loop_run};
pub use round_progress::{Progress, changed_paths, changes_digest, round_progress};
pub use usage::{added_usage, replaces_rate_limits};

/// The review a review or guided run works from; the default names none.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReviewWork {
    pub review_id: String,
    /// The review's revision the caller saw. No review has revision 0, so 0 names none and is refused where a revision
    /// is needed.
    pub review_revision: f64,
}
