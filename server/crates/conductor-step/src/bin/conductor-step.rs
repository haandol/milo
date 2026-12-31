//! One step of a run's conductor, which the run's Step Functions execution invokes, and the notifications that are served
//! at once: a change announcement and the end of a conductor execution each run a dispatcher pass of one tick.
//!
//! In Lambda a step event `{"runId", "conductor", "loop"}` answers the state machine's next state
//! `{"runId", "conductor", "loop", "next", "until"}`, where `next` is `continue`, `wait` or `end` and `until`, for a wait,
//! is when the next step comes as an ISO 8601 timestamp (null otherwise). A notification answers the pass's
//! `{"status": …}`. A failure is of the kind `ControlStepFailure` and states only its category, which the line
//! `milo_control_step_failed` logs; a provider's detail is in neither. The state machine retries it. Elsewhere it runs the
//! event it reads from the standard input against the local installation, for development.
//!
//! Its settings are those the crate `milo-config` lists and `MILO_CONDUCTOR_STATE_MACHINE_ARN`, the state machine whose
//! executions are the conductors.

use std::io::{self, Read};
use std::process::ExitCode;
use std::sync::Arc;

use control::ConductorFunction;
use persistence::Environment;

/// How much of the standard input is read; an event is far smaller.
const EVENT_LIMIT: u64 = 1 << 20;

fn main() -> ExitCode {
    let log = program::log();
    let function = Arc::new(ConductorFunction::new(Environment::of_process(), log.clone()));
    program::answer_events(&log, read_event, "The conductor step failed", |ctx, event| {
        let function = function.clone();
        async move { function.answer(&ctx, &event).await }
    })
}

fn read_event() -> io::Result<Vec<u8>> {
    let mut event = Vec::new();
    io::stdin().take(EVENT_LIMIT).read_to_end(&mut event)?;
    Ok(event)
}
