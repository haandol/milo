//! Rules for improving the factory: when a project's scheduled pattern review is due, and whether a later iteration
//! keeps the observable criteria an earlier one required.

mod scenarios;
mod schedule;

pub use scenarios::scenarios_preserved;
pub use schedule::{InvalidSchedule, Schedule, latest_slot, review_due};
