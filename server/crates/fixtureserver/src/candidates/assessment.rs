//! What the evaluation of a change answers.

use jsjson::{Object, Value, arr, obj};
use platform::hash_text;
use review_domain::evidence_payload;

use crate::tree::{items, text};

/// The candidate of a phase that builds nothing: the changes and checks the run already has.
pub fn evaluated(input: &Object, summary: &str) -> Object {
    let kept = |name: &str| match input.member("run").member(name) {
        value if value.is_nullish() => arr![],
        value => value.clone(),
    };
    obj! {
        "kind" => "change", "changes" => kept("changes"), "checks" => kept("checks"), "summary" => summary,
        "scopeChanged" => false,
    }
}

/// The evaluation of the candidate: a probe of each scenario with a behavior, which failed on the base and passed on the
/// candidate. None for work without a scope.
pub fn assessment(input: &Object, candidate: &Object) -> Option<Object> {
    let scope = input.member("analysis").member("workScope");
    scope.as_object()?;
    let digest = |value: &Value| hash_text(evidence_payload(value));
    let scenarios = items(scope.member("scenarios")).iter();
    let scenarios = scenarios.filter(|scenario| !scenario.member("behavior").is_nullish());
    let probes: Vec<Value> = scenarios.map(|scenario| probe(input, scenario.member("id"))).collect();
    let receipt = |probe: &Value| {
        obj! {
            "scenarioId" => probe.member("scenarioId"),
            "digest" => digest(probe),
            "base" => obj! {
                "status" => "failed", "exitCode" => 1, "output" => "expected the corrected wording",
            },
            "candidate" => obj! { "status" => "passed", "exitCode" => 0, "output" => "" },
        }
    };
    Some(obj! {
        "sourceSha" => input.member("snapshot").member("sha"),
        "scopeDigest" => digest(scope),
        "changeDigest" => digest(candidate.member("changes")),
        "checkDigest" => digest(candidate.member("checks")),
        "planRevision" => input.member("plan").member("revision").as_number().unwrap_or(1.0),
        "probes" => probes.as_slice(),
        "receipts" => probes.iter().map(receipt).collect::<Value>(),
    })
}

/// The scenario's probe: the one an earlier evaluation fixed, else one that always passes.
fn probe(input: &Object, scenario_id: &Value) -> Value {
    let fixed = items(input.member("evaluationProbes")).iter();
    let mut fixed = fixed.filter(|probe| probe.member("scenarioId") == scenario_id);
    if let Some(fixed) = fixed.next() {
        return fixed.clone();
    }
    let path = format!(".milo-evaluation/{}.mjs", text(scenario_id));
    let file = obj! { "path" => &path, "content" => "process.exit(0)\n" };
    obj! { "scenarioId" => scenario_id, "files" => arr![file], "command" => arr!["node", path] }.into()
}
