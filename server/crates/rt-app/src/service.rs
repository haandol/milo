//! What AgentCore calls: one session's runtime, or the development host of many.

use std::sync::Arc;

use async_trait::async_trait;
use base::{Result, system_now};
use cruntime::{RuntimeControl, RuntimeDiscard, RuntimeObservation, RuntimeProbe};
use serde::Serialize;

/// What the HTTP surface serves.
#[async_trait]
pub trait Service: Send + Sync {
    /// Runs one control operation of the session. A control for another revision is `not_ready`; a session other than the
    /// one a runtime is bound to conflicts; a status, cancel or stall must name the slot's exact job and input.
    ///
    /// The operation runs to its answer even when its caller went away, so this is awaited to its end.
    async fn invoke(self: Arc<Self>, control: RuntimeControl, session_id: &str) -> Result<Answer>;

    /// Answers whether a job runs, uploads or has not reached a final state, or a removal runs or was not collected yet,
    /// for which AgentCore keeps the session.
    async fn ping(&self) -> Ping;

    /// Refuses new work, stops probes and removals, cancels the job as a cancel does, and waits for the journal write in
    /// progress.
    async fn close(&self);
}

/// The answer to a control.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Answer {
    Observation(RuntimeObservation),
    Probe(RuntimeProbe),
    Discard(RuntimeDiscard),
}

/// The health answer AgentCore reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Ping {
    pub status: Health,
    /// The time of the answer, in Unix seconds.
    pub time_of_last_update: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Health {
    Healthy,
    /// A job or a removal of the session has not settled.
    HealthyBusy,
}

impl Ping {
    pub(crate) fn now(is_busy: bool) -> Ping {
        let status = if is_busy { Health::HealthyBusy } else { Health::Healthy };
        Ping { status, time_of_last_update: system_now().div_euclid(1000) }
    }
}
