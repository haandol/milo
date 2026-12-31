//! The steps a deployment runs as CloudFormation custom resources: the first operator, the installation agent, the
//! retention of the Code Runtime's logs and the Region's shared observability. Each runs in a function of its own, with
//! only that step's permissions, from the one `deploy-step` executable.
//!
//! A step answers CloudFormation its outcome and nothing else: of a failure only its name ([`Failure`]), so that what a
//! provider wrote, which may name resources or people, never reaches the stack's events.

mod agent;
mod cloudformation;
mod observability;
mod operator;
mod runtime_logs;
mod step;
mod users;

#[cfg(test)]
mod aws_double;
#[cfg(test)]
mod cloudformation_tests;
#[cfg(test)]
mod logs_tests;
#[cfg(test)]
mod users_tests;

use awsconf::SdkConfig;

pub use cloudformation::handle;
pub use step::{Data, Failure, Properties, Step};

/// The step of the name a function's `MILO_DEPLOY_STEP` gives, with clients of this configuration; None when no step has
/// the name.
pub fn step(name: &str, config: &SdkConfig) -> Option<Box<dyn Step>> {
    Some(match name {
        "runtime-logs" => Box::new(runtime_logs::RuntimeLogs::new(config)),
        "operator-bootstrap" => Box::new(operator::Operator::new(config)),
        "installation-agent" => Box::new(agent::Agent::new(config)),
        "shared-observability" => Box::new(observability::Observability::new(config)),
        _ => return None,
    })
}
