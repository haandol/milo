//! How a change is published as a pull request, and how its writes are read back and settled.
//!
//! [`Delivery`] publishes checked work as the work branch and pull request of its logical change, adds Milo's own later
//! commits to it, and reads back what the provider did. Every write goes out once, under a receipt that keeps what it
//! intended; a write whose answer was lost is only read back, by the exact tree it intended on the pull request it was made
//! on, or settled by an administrator. The free functions are the rules of a pull request that landing, review and the
//! control loop share with it.

mod baselines;
mod batches;
mod change_runs;
mod delivery;
#[cfg(test)]
mod fixtures;
mod flights;
#[cfg(test)]
mod flights_tests;
mod integration;
mod observed;
#[cfg(test)]
mod observed_tests;
mod outcome;
mod publication;
mod publication_body;
#[cfg(test)]
mod publication_body_tests;
mod pull_work;
mod refresh;
mod repository;
mod settlement;
mod trees;
#[cfg(test)]
mod trees_tests;
mod writes;
#[cfg(test)]
mod writes_tests;

pub use delivery::{Delivery, DeliveryObserver};
pub use integration::{IntegrateInput, RepairInput};
pub use observed::{FLAKY_LEFT, fails_on_head, flaky_on, is_left_flaky, observe_flaky, reviewed_pull};
pub use pull_work::{
    HELD_PULL_WORK, PullWorkStop, REVIEWING_PULL_WORK, TicketWaits, UNADMITTED_PULL_WORK, head_key_prefix,
    pull_work_reason, pull_work_stops, stopped_or_unconfirmed,
};
pub use settlement::SettleWriteInput;
pub use trees::{
    CONFLICT_END, CONFLICT_MIDDLE, CONFLICT_START, TargetIntegration, conflict_workspace, integrate_target,
};
pub use writes::{unsettled_commit, unsettled_merges, unsettled_writes};
