//! The JSON of a decision's validated parts, in the member order decisions record them in.

use cstore::{BusinessScenario, DecisionScope, Evidence};
use jsjson::{Object, Value, obj};

pub(crate) fn evidence_list(items: &[Evidence]) -> Value {
    let evidence = |item: &Evidence| {
        obj! { "path" => &item.path, "digest" => &item.digest, "quote" => &item.quote }
    };
    items.iter().map(evidence).collect()
}

pub(crate) fn scenario_list(items: &[BusinessScenario]) -> Value {
    items.iter().map(scenario_object).collect()
}

fn scenario_object(scenario: &BusinessScenario) -> Object {
    let mut object = obj! {
        "id" => &scenario.id,
        "source" => scenario.source.as_str(),
        "criterion" => &scenario.criterion,
        "input" => &scenario.input,
        "expectedOutcome" => &scenario.expected_outcome,
    };
    if let Some(behavior) = scenario.behavior {
        object.set("behavior", behavior.as_str());
    }
    let verification = obj! {
        "source" => scenario.verification.source.as_str(),
        "kind" => scenario.verification.kind.as_str(),
        "detail" => &scenario.verification.detail,
        "evidence" => evidence_list(&scenario.verification.evidence),
    };
    object
        .with("ruleIds", scenario.rule_ids.as_slice())
        .with("handoffIds", scenario.handoff_ids.as_slice())
        .with("checkRefs", scenario.check_refs.as_slice())
        .with("evidence", evidence_list(&scenario.evidence))
        .with("verification", verification)
}

pub(crate) fn scope_object(scope: &DecisionScope) -> Object {
    let owner = &scope.owner;
    let owner = obj! {
        "path" => &owner.path,
        "question" => &owner.question,
        "boundary" => &owner.boundary,
        "mode" => owner.mode.as_str(),
        "rationale" => Value::or_null(owner.rationale.as_ref()),
        "branchOf" => Value::or_null(owner.branch_of.as_ref()),
    };
    obj! {
        "contextIds" => scope.context_ids.as_slice(),
        "ruleIds" => scope.rule_ids.as_slice(),
        "handoffIds" => scope.handoff_ids.as_slice(),
        "scenarioIds" => scope.scenario_ids.as_slice(),
        "owner" => owner,
    }
}
