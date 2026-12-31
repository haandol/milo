//! The control loop, which coordinates the work of every project, and the controller of the resident worker that runs it.
//!
//! - [`Loop`] makes the periodic pass: [`Loop::pass`] reconciles running work, polls the connections due, admits each
//!   request's due work and starts the reviews signals ask for; [`Loop::remote`] reads back what writes with an unclear
//!   answer left and reconciles the pull requests; [`Loop::beside`] starts what must not delay a pass, and
//!   [`Loop::settled`] waits for it.
//! - The loop drives the other features through [`LoopServices`], one narrow port each, which the features' own types
//!   implement here. The rules it only reads are called directly.
//! - [`WorkerController`] owns the durable controller lease of a resident worker: it recovers and ticks its
//!   [`ControllerWork`] only while it holds the lease, and its guard on the store refuses every guarded write otherwise.

mod admission;
mod control_loop;
mod ports;
mod pulls;
mod recovery;
mod remote;
mod understanding;
mod worker_controller;

#[doc(hidden)]
pub use control_loop::LoopState;
pub use control_loop::{Loop, PassOptions, REMOTE_POLL_MS};
pub use ports::{
    LoopAutomation, LoopBaselines, LoopBenchmarks, LoopDefinitions, LoopDelivery, LoopEvolutions, LoopIntake,
    LoopLanding, LoopPatternPeriods, LoopReconciliation, LoopServices, LoopTelemetry, LoopWriteBack,
};
pub use remote::RemoteOptions;
#[doc(hidden)]
pub use worker_controller::ControllerSeams;
pub use worker_controller::{
    ControllerStore, ControllerTimes, ControllerWork, LEASE_NAME, Status, WorkerController,
};
