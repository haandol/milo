//! What the features need of the platform: the runner of isolated work ([`Runner`]), what it is sent
//! ([`contract_work`] and its siblings), and the conductors that advance admitted runs ([`ConductorPort`]). The
//! canonical store's ports are the store's own.

mod conductors;
mod failures;
mod runner;
mod runner_input;

/// The round a [`Runner`] reports, which its agent trace describes.
pub use observability_domain::ModelCallRound;

pub use conductors::{
    CONDUCTOR_FIRST_STEP_MS, CONDUCTOR_TAKEOVER_MS, CONTROL_EVENT_SOURCE, CONTROL_EVENT_TYPE, ConductorPort,
    LISTED_REJUDGE_MS, STEP_SLICE_MS, STOPPED_ADMISSION_MS, StepOutcome,
};
pub use failures::{
    ClientFailure, INFRASTRUCTURE, InfrastructureFailure, StartRefused, Unsupported, WorkDetached,
    infrastructure_failure,
};
pub use runner::{
    Allowance, CheckedReadiness, CollectedRounds, Lifecycle, Observation, Recovery, Runner, Scope, StepCallbacks,
    ToolReadiness, WorkResult, WorkspaceOwner,
};
pub use runner_input::{
    contract_check, contract_discard_hook, contract_review, contract_runtime_input, contract_work,
};
