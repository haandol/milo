//! Workflows and checks as records hold them.

use cruntime::{Workflow, WorkflowReferences, WorkflowStep};
use cstore::DevelopmentCheck;
use domain::stored_check;
use jsjson::{Object, Value, obj};

/// A validated workflow as a stored profile holds it, in the record's order of members.
pub fn workflow_object(workflow: &Workflow) -> Object {
    let entries = workflow.entries.iter().map(|entry| {
        obj! { "stage" => entry.stage.as_str(), "stepId" => &entry.step_id }
    });
    let handoffs = workflow.handoffs.iter().map(|handoff| {
        obj! { "from" => &handoff.from, "to" => &handoff.to, "artifacts" => handoff.artifacts.as_slice() }
    });
    let mut object = obj! {
        "entries" => entries.collect::<Value>(),
        "steps" => workflow.steps.iter().map(step_object).collect::<Value>(),
        "handoffs" => handoffs.collect::<Value>(),
    };
    if let Some(references) = &workflow.references {
        object.set("references", references_object(references));
    }
    object
}

fn step_object(step: &WorkflowStep) -> Object {
    let preconditions = step.preconditions.iter().map(|condition| condition.as_str());
    let required_checks = step.required_checks.iter().map(|check| check_object(&stored_check(check)));
    let stop_rules = step.stop_rules.iter().map(|rule| rule.as_str());
    obj! {
        "id" => &step.id,
        "stage" => step.stage.as_str(),
        "purpose" => &step.purpose,
        "responsibility" => &step.responsibility,
        "inputs" => step.inputs.as_slice(),
        "outputs" => step.outputs.as_slice(),
        "preconditions" => preconditions.collect::<Value>(),
        "requiredChecks" => required_checks.collect::<Value>(),
        "stopRules" => stop_rules.collect::<Value>(),
        "contextIds" => step.context_ids.as_slice(),
        "ruleIds" => step.rule_ids.as_slice(),
        "adrPaths" => step.adr_paths.as_slice(),
        "decisionIds" => step.decision_ids.as_slice(),
    }
}

fn references_object(references: &WorkflowReferences) -> Object {
    let baseline = &references.baseline;
    let mut object = obj! {
        "baseline" => obj! {
            "id" => &baseline.id, "revision" => baseline.revision, "sourceSha" => &baseline.source_sha,
        },
    };
    if let Some(ontology) = &references.ontology {
        object.set("ontology", obj! { "id" => &ontology.id, "revision" => ontology.revision });
    }
    let adrs = references.adrs.iter().map(|adr| {
        obj! { "path" => &adr.path, "digest" => &adr.digest, "quote" => &adr.quote }
    });
    let decisions = references.decisions.iter().map(|decision| {
        obj! { "id" => &decision.id, "revision" => decision.revision, "digest" => &decision.digest }
    });
    object
        .with("contextIds", references.context_ids.as_slice())
        .with("ruleIds", references.rule_ids.as_slice())
        .with("adrs", adrs.collect::<Value>())
        .with("decisions", decisions.collect::<Value>())
}

/// A registered check as a stored profile holds it, its kind and time limit only where it has them.
pub fn check_object(check: &DevelopmentCheck) -> Object {
    let mut object = obj! { "name" => &check.name, "command" => check.command.as_slice() };
    if let Some(kind) = check.kind {
        object.set("kind", kind.as_str());
    }
    if let Some(limit) = check.timeout_ms {
        object.set("timeoutMs", limit);
    }
    object
}
