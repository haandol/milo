//! The control plane over the composed services of the API.
//!
//! - [`dispatch_pass`] is a dispatcher pass: a run of ticks, each of which judges the work that has to stop, gives waiting
//!   work its conductors and reconciles what happened remotely.
//! - [`conductor_step`] is one step of the conductor that follows a run.
//! - [`Jobs`] are the control jobs: the long remote and model operations a request asked for.
//! - [`DispatcherFunction`] and [`ConductorFunction`] are the Lambda functions of both. [`Worker`] does their work in one
//!   resident process of a local installation.
//!
//! Every write of the control plane is made under a lease the process holds in the canonical store, or under the fence of a
//! run:
//!
//! | Who writes | Under |
//! | --- | --- |
//! | a tick, and the resident worker | [`CONTROLLER_LEASE`] |
//! | the control jobs, definition reads and ticket write-back beside the ticks | [`BACKGROUND_LEASE`] |
//! | what the tracker reads beside the ticks of a scheduled pass landed | [`READS_LEASE`] |
//! | a conductor step | the fence of its run |
//!
//! Tests of a pass run on tokio's paused clock with the runtime of one thread. The clock of their context is that same
//! clock, and the calls of a test store hold it still, so time passes only while everything waits. `control-testkit` holds
//! the world they run in.

mod events;
mod flight;
mod functions;
mod jobs;
mod pass;
mod ports;
mod recovery;
mod repeating;
mod schedule;
mod step;
mod sweep;
mod times;
mod worker;

pub use events::{MalformedEvent, StepEvent, ended_conductor, is_announcement, scheduled_for};
#[doc(hidden)]
pub use functions::answered;
pub use functions::{ConductorFunction, Dispatcher, DispatcherFunction, Stepper};
#[doc(hidden)]
pub use jobs::own_pass_waits;
pub use jobs::{Admission, JobActions, Jobs, PROCESS_SLOTS};
pub use pass::{Application, PassOptions, Status, dispatch_pass};
pub use ports::{ControlTelemetry, LeaseStore, PassRuns, StepRuns};
pub use schedule::{ProjectTicks, ScheduledTick};
pub use step::{StepAnswer, StepLimits, conductor_step, record_conductor_end};
#[doc(hidden)]
pub use sweep::sweep;
pub use times::{
    ANNOUNCE_WAIT, BACKGROUND_LEASE, BUSY_JUDGE_MS, CONTROLLER_LEASE, DISPATCH_PASS_MS, HANDOFF_MS, HANDOVER_STEPS,
    LANDING_WAIT, LEASE_MS, LEASE_RETRY_MS, LEASE_WAIT_MS, ORPHAN_AGE_MS, READS_LEASE, RENEW_EVERY, SCHEDULE_MS,
    TERMINATION_GRACE_MS,
};
pub use worker::{Worker, WorkerParts, WorkerWork};

#[cfg(test)]
mod repeating_tests;
