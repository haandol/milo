use cstore::{
    BusinessVerification, BusinessVerificationScenario, BusinessVerificationSharedScope,
    BusinessVerificationWorkUnit, ProbeReceipt,
};
use jsjson::{Object, Value, obj};

use crate::values::{is_text, items, text};

/// A business verification as a run keeps it, with the assessment it judged when there is one (null or undefined: none).
///
/// A scenario keeps the results of its checks as `checks` lists them, and the receipt of its probe as the assessment lists
/// it: what the runner returned is kept whole.
pub fn verification_record(verification: &BusinessVerification, checks: &Value, assessment: &Value) -> Object {
    let receipts = items(assessment.member("receipts"));
    let scenarios =
        verification.scenarios.iter().map(|scenario| scenario_record(scenario, items(checks), receipts));
    let mut record = obj! {
        "sourceSha" => &verification.source_sha,
        "scopeDigest" => &verification.scope_digest,
        "changeDigest" => &verification.change_digest,
        "checkDigest" => &verification.check_digest,
        "profileDigest" => &verification.profile_digest,
        "verdict" => verification.verdict.as_str(),
        "reasons" => verification.reasons.as_slice(),
        "workUnits" => verification.work_units.iter().map(work_unit_record).collect::<Value>(),
        "sharedScope" => verification.shared_scope.iter().map(shared_scope_record).collect::<Value>(),
        "scenarios" => scenarios.collect::<Value>(),
    };
    if assessment.truthy() {
        record.set("assessment", assessment);
    }
    record
}

fn work_unit_record(unit: &BusinessVerificationWorkUnit) -> Object {
    obj! {
        "id" => &unit.id,
        "contextId" => &unit.context_id,
        "paths" => unit.paths.as_slice(),
        "ruleIds" => unit.rule_ids.as_slice(),
        "handoffIds" => unit.handoff_ids.as_slice(),
    }
}

fn shared_scope_record(shared: &BusinessVerificationSharedScope) -> Object {
    obj! {
        "id" => &shared.id,
        "contextIds" => shared.context_ids.as_slice(),
        "responsibility" => &shared.responsibility,
        "paths" => shared.paths.as_slice(),
        "ruleIds" => shared.rule_ids.as_slice(),
    }
}

fn scenario_record(scenario: &BusinessVerificationScenario, checks: &[Value], receipts: &[Value]) -> Object {
    let is_of_scenario = |check: &&Value| scenario.check_refs.contains(&text(check.member("name")));
    let mut record = obj! {
        "id" => &scenario.id,
        "criterion" => &scenario.criterion,
        "input" => &scenario.input,
        "expectedOutcome" => &scenario.expected_outcome,
    };
    if let Some(behavior) = scenario.behavior {
        record.set("behavior", behavior.as_str());
    }
    record
        .set("ruleIds", scenario.rule_ids.as_slice())
        .set("handoffIds", scenario.handoff_ids.as_slice())
        .set("checkRefs", scenario.check_refs.as_slice())
        .set("status", scenario.status.as_str())
        .set("checks", checks.iter().filter(is_of_scenario).collect::<Value>());
    if let Some(evidence) = scenario.evidence {
        record.set("evidence", evidence.as_str());
    }
    if let Some(probe) = &scenario.probe {
        let returned = receipts.iter().find(|receipt| is_receipt_of(receipt, probe)).cloned();
        record.set("probe", returned.unwrap_or_else(|| jsjson::to_value(probe).unwrap_or_default()));
    }
    record
}

fn is_receipt_of(receipt: &Value, probe: &ProbeReceipt) -> bool {
    is_text(receipt.member("scenarioId"), &probe.scenario_id) && is_text(receipt.member("digest"), &probe.digest)
}
