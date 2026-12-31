//! Runs one round of the runtime's work, a readiness probe or a cached workspace's removal in a separate worker
//! process, and relays its readiness, start, steps, model process watch events and outcome.
//!
//! The worker leads its own session and process group, starts from the command environment alone and talks to the task
//! only over a private channel (see [`CHANNEL_FD`]). An outcome it reports is proof only once the worker exited normally
//! and its whole process group is gone; anything else is `outcome_unknown`. A message outside the protocol, or out of
//! its order, makes the round's later result untrusted.

mod channel;
mod discard;
mod protocol;
mod round;
mod task;
mod worker;

pub use channel::{CHANNEL_FD, CHANNEL_VARIABLE, SERIALIZATION_VARIABLE, read_line};
pub use protocol::{InvalidMessage, Launch, Message, Order};
pub use task::{DiscardResult, Options, Outcome, ProcessTask, RoundHooks, Task, Timing};
