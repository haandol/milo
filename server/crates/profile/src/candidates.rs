//! The profile candidate a repository definition yields, as a stored profile would hold it.

use base::Result;
use cruntime::{FactoryDefinition, Limits, Workflow};
use cstore::{Nullable, ProfileFactoryPreview};
use domain::{DevelopmentCheck, Failure, Stage, WorkflowDefinition, WorkflowProfile, validate_workflow};
use factory::PROBLEMS_MAX;
use jsjson::{Object, Value, obj};
use profile_candidate::{CandidateIssue, parse_candidate};
use profile_domain::canonical;
use serde::Deserialize;

/// A candidate the profile schema takes, its keys in the schema's order, with its validated workflow.
pub(crate) struct NormalizedCandidate {
    pub content: Object,
    pub workflow: Workflow,
}

/// The candidate as a stored profile holds it, or the problems that keep it from becoming one. They lie in the definition
/// together with the active profile it applies to, so they are recorded like the definition's own errors instead of
/// being read again and again.
pub(crate) fn normalized_candidate(
    candidate: &Object,
) -> Result<std::result::Result<NormalizedCandidate, Vec<String>>> {
    let content = match parse_candidate(&candidate.into()) {
        Ok(content) => content,
        Err(issues) => return Ok(Err(issues.iter().take(PROBLEMS_MAX).map(candidate_problem).collect())),
    };
    let workflow = match validated_workflow(&content) {
        Ok(workflow) => workflow,
        Err(error) => {
            let code = error.find::<Failure>().ok_or_else(|| error.clone())?.code.as_str();
            return Ok(Err(vec![format!("활성 워크플로우가 이 정의의 검사와 맞지 않습니다 ({code}).")]));
        }
    };
    let content = content.with("workflow", jsjson::to_value(&workflow)?);
    Ok(Ok(NormalizedCandidate { content, workflow }))
}

fn candidate_problem(issue: &CandidateIssue) -> String {
    let path = if issue.path.is_empty() { "(root)" } else { &issue.path };
    format!("프로파일 후보 {path}: {}", issue.message)
}

/// The workflow a profile, or a candidate the profile schema took, runs by: its explicit workflow validated against its
/// stages, checks and limits, or the one its stages and checks generate.
pub fn validated_workflow(profile: &Object) -> Result<WorkflowDefinition> {
    #[derive(Deserialize)]
    struct Judged {
        stages: Vec<Stage>,
        checks: Vec<DevelopmentCheck>,
        limits: Limits,
    }
    let Judged { stages, checks, limits } = jsjson::from_value(profile.into())?;
    let workflow = profile.get("workflow").filter(|workflow| !workflow.is_undefined()).cloned();
    validate_workflow(&WorkflowProfile { stages, checks, limits, workflow })
}

/// Whether a normalized candidate would change nothing that needs adoption compared with a stored profile: the same
/// checks, external CI, limits, stages, instructions and their template treatment, extensions, factory settings and
/// workflow, whatever their key order, and the definition names the profile's name or none.
pub(crate) fn same_adopted_content(profile: &Object, candidate: &Object, definition: &FactoryDefinition) -> bool {
    let is_named = definition.name.get().is_none_or(|name| profile.text("name") == *name);
    is_named && adopted_content(profile) == adopted_content(candidate)
}

/// The content of a profile that an administrator adopts, in one spelling.
fn adopted_content(profile: &Object) -> String {
    let present = |member: &str| profile.get(member).filter(|value| !value.is_nullish());
    let member = |name| Value::or_undefined(present(name));
    let content = obj! {
        "checks" => member("checks"),
        "requiredCi" => member("requiredCi"),
        "limits" => member("limits"),
        "stages" => member("stages"),
        "instructions" => member("harnessInstructions"),
        "isTemplate" => profile.bool("instructionsTemplate") == Some(true),
        "extensions" => member("extensions"),
        "factory" => present("factory").cloned().unwrap_or_else(|| Object::new().into()),
        "workflow" => Value::or_null(present("workflow")),
    };
    canonical(&content.into())
}

/// Writes a candidate's preview setting as the definition merges it over the active profile's, key by key: a key neither
/// gives is absent, which the contract's preview type cannot hold, so the candidate's validation names the missing part of
/// a preview left incomplete once merged.
pub(crate) fn merge_preview(
    candidate: &mut Object,
    definition: &FactoryDefinition,
    inherited: Option<&ProfileFactoryPreview>,
) {
    let Some(own) = definition.preview.get() else { return };
    let Some(settings) = candidate.object_mut("factory") else { return };
    let merged = [
        ("command", over(&own.command, inherited.map(|from| from.command.as_slice().into()))),
        ("port", over(&own.port, inherited.map(|from| from.port.into()))),
        ("routes", over(&own.routes, inherited.map(|from| from.routes.as_slice().into()))),
        ("readySeconds", over(&own.ready_seconds, inherited.and_then(|from| from.ready_seconds).map(Value::from))),
    ];
    let preview: Object = merged.into_iter().filter_map(|(key, value)| Some((key, value?))).collect();
    if preview.is_empty() {
        settings.delete("preview");
    } else {
        settings.set("preview", preview);
    }
}

/// A definition's value over the inherited one: left out it keeps the inherited value, null clears it.
fn over<T: Clone + Into<Value>>(own: &Nullable<T>, inherited: Option<Value>) -> Option<Value> {
    match own {
        Nullable::Absent => inherited,
        Nullable::Null => None,
        Nullable::Value(own) => Some(own.clone().into()),
    }
}
