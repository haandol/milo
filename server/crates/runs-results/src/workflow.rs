use cruntime::Limits;
use cstore::RunKind;
use domain::{DevelopmentCheck, Stage, WorkflowObservation, WorkflowProfile, validate_workflow_execution};
use jsjson::Value;
use serde::Deserialize;

use crate::values::read;

/// Whether the observations complete the workflow the run's profile has for its stage: a profile without one asks for
/// nothing. Observations or a profile that do not read as the contract's complete none.
pub(crate) fn completes_workflow(profile: &Value, kind: RunKind, observations: &Value) -> bool {
    if !profile.member("workflow").truthy() {
        return true;
    }
    let judged = || {
        let stage = Stage::parse(kind.as_str())?;
        let observed: Vec<WorkflowObservation> =
            if observations.is_nullish() { Vec::new() } else { read(observations)? };
        validate_workflow_execution(&workflow_profile(profile)?, stage, &observed).ok()
    };
    judged().is_some()
}

fn workflow_profile(profile: &Value) -> Option<WorkflowProfile> {
    #[derive(Deserialize)]
    struct Judged {
        #[serde(default)]
        stages: Vec<Stage>,
        #[serde(default)]
        checks: Vec<DevelopmentCheck>,
        #[serde(default)]
        limits: Limits,
    }
    let Judged { stages, checks, limits } = read(profile)?;
    Some(WorkflowProfile { stages, checks, limits, workflow: Some(profile.member("workflow").clone()) })
}
