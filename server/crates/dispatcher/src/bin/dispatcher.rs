//! The installation's scheduled dispatcher pass.
//!
//! In Lambda each invocation is one pass. EventBridge Scheduler starts it every minute with
//! `{"scheduledAt": "<its scheduled time>"}`, which only times the pass, and it answers `{"status":"dispatched"}` or
//! `{"status":"standby"}`. A failure is of the kind `ControlStepFailure` and states only its category, which the line
//! `milo_control_step_failed` logs; a provider's detail is in neither. Elsewhere it runs one pass against the local
//! installation, for development.
//!
//! Its settings are the leased controller's (see the crate `milo-config`) and `MILO_CONDUCTOR_STATE_MACHINE_ARN`, the state
//! machine whose executions are the conductors.

use std::process::ExitCode;
use std::sync::Arc;

use control::DispatcherFunction;
use persistence::Environment;

fn main() -> ExitCode {
    let log = program::log();
    let function = Arc::new(DispatcherFunction::new(Environment::of_process(), log.clone()));
    let local = || Ok(b"{}".to_vec());
    program::answer_events(&log, local, "The dispatcher pass failed", |ctx, event| {
        let function = function.clone();
        async move { function.answer(&ctx, &event).await }
    })
}
