//! The runtime worker: the child process the runtime task starts for each round, probe and cached workspace removal.
//!
//! It speaks the worker's side of the task's channel ([`rt_task::CHANNEL_FD`]): it says that it booted, takes one launch
//! and probes its isolation. Then it answers the probe, removes the cached workspace after its `before_remove` hook, or
//! waits for the loopback model gateway and runs the round through the runner, reporting its start, steps, model process
//! events and outcome. A cancel order, the channel's end and the end of its context stop the work; once the operation
//! ended, the worker closes the channel and returns.
//!
//! The launch carries only operation data and image tool paths; keys and signed object grants never enter it.

mod channel;
mod launch;
mod operation;
mod order;
mod worker;

pub use worker::serve;

#[cfg(test)]
mod operation_tests;
#[cfg(test)]
mod order_tests;
#[cfg(test)]
mod worker_tests;
