//! How controls reach the Code Runtime, whichever way it is reached.

use std::error::Error as StdError;
use std::fmt;

use async_trait::async_trait;
use base::Result;
use cruntime::{RuntimeControl, RuntimeDiscard, RuntimeObservation, RuntimeProbe};
use ctx::Ctx;
use domain::{Code, Failure};

/// How long a status, start or stall control may take.
pub const POLL_TIMEOUT_MS: u64 = 10_000;

/// How long a probe or a discard control may take, either of which may wait for a new compute to start.
pub const PROBE_TIMEOUT_MS: u64 = 90_000;

/// How long a cancel control and a session stop may take: the runtime's termination grace.
pub const TERMINATION_MS: u64 = 30_000;

/// The most bytes a control request's body and its answer have, as the runtime's control surface limits them.
pub const CONTROL_MAX_BYTES: usize = 64 * 1024;

/// The header that carries the AgentCore session a control belongs to.
pub const SESSION_HEADER: &str = "x-amzn-bedrock-agentcore-runtime-session-id";

/// The Code Runtime a transport calls.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub arn: String,
    /// The runtime's endpoint qualifier.
    pub qualifier: String,
    /// The image revision the runtime runs.
    pub revision: String,
}

/// The runtime's answer to one control: a probe's, a discard's, or the observation every other operation answers.
#[derive(Clone, Debug, PartialEq)]
pub enum Reply {
    Probe(RuntimeProbe),
    Discard(RuntimeDiscard),
    Observation(RuntimeObservation),
}

/// Sends controls to the Code Runtime.
#[async_trait]
pub trait Transport: Send + Sync {
    /// The runtime this transport calls. It never changes.
    fn target(&self) -> &Target;

    /// Sends one control in the session, once, and answers the runtime's validated reply. Each operation is bounded in
    /// time; a call that `ctx` ends fails with a cancelled [`TransportFailure`].
    async fn invoke(&self, ctx: &Ctx, session: &str, control: &RuntimeControl) -> Result<Reply>;

    /// Asks for the session's compute to stop. An accepted stop is no evidence that a task terminated or what it used.
    /// `stopped_use` names which use of a session that is used again ends (None for one used once): repeating the stop
    /// of one use is the same request, and the stop of the session's next use is another.
    async fn stop(&self, ctx: &Ctx, session: &str, stopped_use: Option<&str>) -> Result<()>;
}

/// A failed control call. Only an explicit rejection before anything ran (`is_rejection_confirmed`) establishes that a
/// start without an answer did not run. It is the public failure of its code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransportFailure {
    cause: Failure,
    is_rejection_confirmed: bool,
}

impl TransportFailure {
    /// A failure after which the control may have been carried out.
    pub fn uncertain(code: Code) -> TransportFailure {
        TransportFailure { cause: Failure { code }, is_rejection_confirmed: false }
    }

    /// A refusal of the control before anything ran.
    pub fn rejected(code: Code) -> TransportFailure {
        TransportFailure { cause: Failure { code }, is_rejection_confirmed: true }
    }

    pub fn code(self) -> Code {
        self.cause.code
    }

    /// Whether the control was surely not carried out.
    pub fn is_rejection_confirmed(self) -> bool {
        self.is_rejection_confirmed
    }
}

impl fmt::Display for TransportFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.cause, f)
    }
}

impl StdError for TransportFailure {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        Some(&self.cause)
    }
}
