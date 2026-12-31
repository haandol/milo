//! The control side's client of the Code Runtime.
//!
//! [`AgentCoreRunner`] is the runner of isolated work: it records each execution before it is sent, sends its start
//! once, follows it by its exact identity and never guesses an outcome it cannot establish. It reaches the runtime
//! through a [`Transport`]: [`AwsTransport`] for AgentCore, [`LocalTransport`] for a development host.
//!
//! Beside it are the conductors that advance admitted runs ([`StepFunctionsConductors`]), the announcement of a committed
//! change ([`change_announcer`]), and how a deployment names its runtime ([`code_runtime_arn`]).

mod announcements;
mod aws_transport;
mod conductors;
mod deadline;
mod discovery;
mod executions;
mod failures;
mod jobs;
mod local_transport;
mod places;
mod protocol;
mod readiness;
mod records;
mod recovery;
mod runner;
mod sessions;
mod transport;

pub use announcements::{Announce, NotAnnounced, change_announcer};
pub use aws_transport::{AwsTransport, stop_token};
pub use conductors::StepFunctionsConductors;
pub use discovery::{ParameterReader, RecordReader, code_runtime_arn, recorded_setting};
pub use local_transport::LocalTransport;
pub use readiness::{READINESS_REFRESH_MS, record_readiness, recorded_readiness};
pub use records::ExecutionStore;
pub use runner::{AgentCoreRunner, Authorize, Clock, JobArtifacts, RunnerOptions};
pub use sessions::{change_session, process_of, session_for};
pub use transport::{
    CONTROL_MAX_BYTES, POLL_TIMEOUT_MS, PROBE_TIMEOUT_MS, Reply, SESSION_HEADER, TERMINATION_MS, Target, Transport,
    TransportFailure,
};

/// The longest allowance one execution may run for: the service's capacity, not an administrator's budget. A larger
/// allowance is refused before any work.
pub const MAX_ACTIVE_MS: i64 = domain::FACTORY_MAX_ACTIVE_MINUTES * 60 * 1000;
