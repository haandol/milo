//! The conductors that advance admitted runs.

use std::collections::HashSet;

use async_trait::async_trait;
use base::Result;
use ctx::Ctx;

/// The conductors that advance admitted runs step by step, one per claimed run: on AWS one Step Functions execution
/// each, named by the conductor's identity. The control service records the identity in the run's claim; the conductor
/// itself is only the path its steps take, never canonical state.
#[async_trait]
pub trait ConductorPort: Send + Sync {
    /// Starts the conductor for a run. Starting the same conductor again neither fails nor starts a second one, so a
    /// start whose answer was lost can simply be repeated.
    async fn start(&self, ctx: &Ctx, run_id: &str, conductor: &str) -> Result<()>;

    /// The identities of the conductors still running; None when that cannot be established now.
    async fn live(&self, ctx: &Ctx) -> Result<Option<HashSet<String>>>;

    /// How long a conductor this port starts may take, once recorded, to take its first step, which is when it stops
    /// the work it follows.
    fn first_step_ms(&self) -> i64 {
        CONDUCTOR_FIRST_STEP_MS
    }
}

/// What a conductor does after a step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepOutcome {
    /// It takes the next step after a short wait.
    Continue,
    /// It waits until a time, in milliseconds since the epoch (a retry's due time), before the next step.
    Wait { until: i64 },
    /// It ends: the run no longer needs it.
    End,
}

impl StepOutcome {
    /// The name the state machine reads what comes next by.
    pub const fn next(self) -> &'static str {
        match self {
            StepOutcome::Continue => "continue",
            StepOutcome::Wait { .. } => "wait",
            StepOutcome::End => "end",
        }
    }
}

/// How long, at most, a step follows the run's work before it ends and leaves the work running: a step ends as soon as
/// the work answered that it runs on, and follows it this long only while it ends, stops, stalls or goes unanswered.
pub const STEP_SLICE_MS: i64 = 30_000;

/// How long a recorded conductor may be not running before a new one replaces it.
pub const CONDUCTOR_TAKEOVER_MS: i64 = 120_000;

/// How long a new conductor may take, once recorded, to take its first step, which is when it stops the work it
/// follows: a state machine execution's start and the first invocation of the conductor step, which may have to start a
/// container. Work whose stop deadline is closer than this gets no new conductor: it is marked as having an unconfirmed
/// end by its deadline instead.
pub const CONDUCTOR_FIRST_STEP_MS: i64 = 10_000;

/// How soon work that has to stop, and that a conductor the running executions list is left to, is judged again: the
/// list may lag behind that conductor's end when the notice of the end was lost.
pub const LISTED_REJUDGE_MS: i64 = 10_000;

/// How long ago an admitted external write must have been last recorded to belong to an invocation that has ended: no
/// entry that admits one (the API, a conductor step, a dispatcher pass) runs longer than 15 minutes, the Lambda limit,
/// so a minute more leaves no invocation that could still send it.
pub const STOPPED_ADMISSION_MS: i64 = 16 * 60_000;

/// The source of the event that announces a committed change and starts a dispatcher pass. The event carries no data
/// beyond the installation's namespace, and no authority.
pub const CONTROL_EVENT_SOURCE: &str = "milo.control";

/// The type of that event.
pub const CONTROL_EVENT_TYPE: &str = "Milo state changed";
