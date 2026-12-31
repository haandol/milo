//! The runs of a change request, from their admission to their recorded end.
//!
//! [`Runs`] owns the state machine: people, features and the control service ask it, and it alone writes the runs' records.
//!
//! - **Admission**: [`enqueue`](Runs::enqueue) and [`PullTaskQueue`](pull_tasks::PullTaskQueue) fix what a run works from and
//!   queue it. [`cancel`](Runs::cancel), [`resume`](Runs::resume) and the holds of its request
//!   ([`RunControl`](tickets::RunControl)) stop and continue it.
//! - **Claims**: [`tick`](Runs::tick) claims queued work for a process that executes it itself, and
//!   [`dispatch`](Runs::dispatch) for conductors, whose steps [`advance`](Runs::advance) the run. Only the latest step of the
//!   run's current conductor may write.
//! - **Execution**: a run's rounds go to the runner one after another, each admitted again; what it answers is judged by
//!   `runs_results`. Work asked to stop has a termination grace, after which its end is unconfirmed.
//! - **Ends**: [`judge_stops`](Runs::judge_stops) stops work nobody follows, [`confirm_ends`](Runs::confirm_ends) and
//!   [`settle_end`](Runs::settle_end) establish an unconfirmed end, and [`recover`](Runs::recover) continues after a restart.
//!
//! [`discard_ended_workspaces`] removes the cached workspaces of requests that ended. What follows a run's outcome in other
//! features is told through [`RunFollower`].

mod admission;
mod admission_checks;
mod allowance_timer;
mod callbacks;
mod claims;
mod dispatch;
mod execution;
mod lifecycle;
mod observation;
mod publication;
mod pull_admission;
mod pull_task_execution;
mod readiness;
mod recovery;
mod round_ends;
mod round_input;
mod round_results;
mod rounds;
mod runner_run;
mod runs;
mod snapshot_cache;
mod steps;
mod stops;
mod support;
mod unclear_ends;
mod workspace_discard;

#[cfg(test)]
mod fixtures;
#[cfg(test)]
mod round_input_tests;
#[cfg(test)]
mod runner_run_tests;
#[cfg(test)]
mod support_tests;

#[doc(hidden)]
pub use allowance_timer::MAX_TIMER_MS;
pub use claims::ClaimPicks;
#[doc(hidden)]
pub use runs::{Execution, Seams};
pub use runs::{ExecutionEnd, RunFollower, Runs};
pub use support::{CollectedRound, Collecting, ExecutionStep, STEP_CHECK_MS, Stop};
pub use unclear_ends::Settlement;
pub use workspace_discard::discard_ended_workspaces;

pub(crate) use runs::{is_active, values};
