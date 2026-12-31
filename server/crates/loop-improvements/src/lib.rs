//! The improvement batches of the factory loop and the schedule of its pattern reviews.
//!
//! - [`Improvements`] turns a finished pattern review into one improvement request, a change run on the product loop's
//!   kernel. The evaluation of what it built is a benchmark comparison, and what it built is presented as one pull request.
//!   An administrator compares it again, with or without some of its points, or ends it.
//! - [`PatternPeriods`] opens the periods whose ended requests a pattern review looks back on, scheduled ones and those an
//!   administrator starts, and records what came of each.
//!
//! The bundles and comparisons themselves are the services of [`loop_evolutions`].

mod actions;
mod batch_run;
#[cfg(test)]
mod batch_run_tests;
mod claims;
mod comparison;
mod ending;
#[cfg(test)]
mod ending_tests;
mod evaluation;
mod held_definition;
mod improvements;
mod judgement;
mod pattern_periods;
mod pending;
mod period_evaluation;
mod recompare;
mod recurrences;

pub use actions::ImprovementActions;
pub use improvements::Improvements;
pub use pattern_periods::PatternPeriods;
