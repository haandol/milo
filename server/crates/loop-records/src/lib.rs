//! The records of the factory loop, the loop that improves a project's software factory itself, as far as other features
//! read them. The services that run the loop, its evolutions and its improvement batches, build on this crate, and the
//! projects feature asks it what a batch holds.
//!
//! - What an improvement batch changes of the project's definitions: [`is_definition_held`], [`batch_pulls_to_read`],
//!   [`record_deactivations`].
//! - What of the loop is in progress and which findings it holds: [`improvement_progress`], [`improvement_batch_of`],
//!   [`unsettled_publications`].
//! - [`FactoryLoopDefinitions`] observes and activates the loop's own definition; [`active_definition`] is the one in
//!   effect.
//! - [`EvaluationCases`] keeps the scenarios of merged pull requests; [`kept_cases`] are those a comparison replays.
//! - What the loop's services share: the [`Runs`] port, [`ci_passed_first`], [`owned`], [`pull_standings`],
//!   [`workflow_object`] and [`check_object`].

mod batches;
mod ci;
mod definition_candidate;
#[cfg(test)]
mod definition_candidate_tests;
mod definition_hold;
mod definitions;
mod evaluation_cases;
mod ports;
mod progress;
mod reads;
mod workflow;

pub use batches::{
    ProfileSwitch, batch_pulls_to_read, improvement_batch_of, record_deactivations, unsettled_publications,
};
pub use ci::ci_passed_first;
pub use definition_hold::is_definition_held;
pub use definitions::{FactoryLoopDefinitions, active_definition};
pub use evaluation_cases::{EvaluationCases, KeptCases, kept_cases};
pub use ports::{ReviewWork, Runs};
pub use progress::{Holder, InProgress, Progress, improvement_progress};
pub use reads::{owned, pull_standings};
pub use workflow::{check_object, workflow_object};
