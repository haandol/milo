//! The cases an improvement batch's comparison replays.

use std::collections::{BTreeSet, HashMap};

use base::Result;
use cstore::{EvaluationCase, ReviewEvidencePattern, Run, RunImprovement, RunKind};
use ctx::Ctx;
use domain::{Code, ensure};
use jsjson::{Object, Value, arr, obj};
use platform::{StateStore, hash};
use records::{Entry, required, unique};

/// One case of a comparison.
pub struct Case {
    pub key: String,
    /// The request whose change work a replay repeats.
    pub request_id: String,
    pub record: Object,
}

/// The probes the pattern's requests fixed: they show whether the candidate repairs what made the pattern. Each carries
/// the causes its request is evidence of, because an efficiency gain counts only for an inefficient procedure.
///
/// Work of those requests that ended after the improvement run was made adds no case when the batch names its
/// `originRunIds`, so every comparison of the batch replays the same set.
pub fn origin_cases(runs: &[Entry<Run>], pattern: &ReviewEvidencePattern, batch: &RunImprovement) -> Vec<Case> {
    let mut causes: HashMap<&str, BTreeSet<&str>> = HashMap::new();
    for finding in &pattern.findings {
        causes.entry(&finding.request_id).or_default().insert(finding.cause.as_str());
    }
    let is_origin = |run: &Run| {
        run.kind == RunKind::Change
            && run.benchmark.is_none()
            && batch.origin_run_ids.as_ref().is_none_or(|ids| ids.contains(&run.id))
    };
    let mut cases = Vec::new();
    for run in runs.iter().filter(|run| is_origin(&run.value)) {
        let request_id = run.value.request_id.as_deref().filter(|id| !id.is_empty());
        let Some(request_id) = request_id else { continue };
        let Some(causes) = causes.get(request_id) else { continue };
        for (scenario, probe) in probed_scenarios(run.object()) {
            let key = hash(obj! { "origin" => &run.value.id, "scenario" => scenario.member("id") });
            let record = obj! {
                "key" => &key,
                "origin" => true,
                "causes" => causes.iter().copied().collect::<Value>(),
                "evaluationCaseId" => Value::Null,
                "requestId" => request_id,
                "runId" => &run.value.id,
                "scenario" => scenario,
                "probe" => probe,
                "sourceSha" => &run.value.source_sha,
            };
            cases.push(Case { key, request_id: request_id.to_owned(), record });
        }
    }
    cases
}

/// The run's fixed probes, each with the scenario of its analysis it was fixed for; one without its scenario is left out.
fn probed_scenarios(run: &Object) -> Vec<(&Object, &Object)> {
    let scenarios = run.member("analysisSnapshot").member("workScope").member("scenarios");
    let scenario_of = |probe: &Object| {
        let scenarios = scenarios.as_array().unwrap_or_default().iter().filter_map(Value::as_object);
        scenarios.into_iter().find(|scenario| scenario.member("id") == probe.member("scenarioId"))
    };
    let probes = run.array("evaluationProbes").unwrap_or_default().iter().filter_map(Value::as_object);
    probes.filter_map(|probe| Some((scenario_of(probe)?, probe))).collect()
}

/// Exactly the kept cases the batch fixed when its improvement run started, also one archived since: archiving leaves a
/// case out of later batches only. One of another project is `invalid_input`.
pub async fn fixed_cases(
    ctx: &Ctx,
    store: &dyn StateStore,
    project_id: &str,
    batch: &RunImprovement,
) -> Result<Vec<Case>> {
    let mut cases = Vec::new();
    for id in unique(batch.case_ids.iter().cloned()) {
        let kept = required::<EvaluationCase>(ctx, store, &id).await?;
        ensure(kept.value.project_id == project_id, Code::InvalidInput)?;
        let record = obj! {
            "key" => &kept.value.id,
            "origin" => false,
            "evaluationCaseId" => &kept.value.id,
            "requestId" => &kept.value.request_id,
            "runId" => &kept.value.run_id,
            "scenario" => kept.object().member("scenario"),
            "probe" => kept.object().member("probe"),
            "sourceSha" => &kept.value.source_sha,
        };
        cases.push(Case { key: kept.value.id, request_id: kept.value.request_id, record });
    }
    Ok(cases)
}

/// The id of a comparison: it follows from the bundle, its profile candidate, the profile it is compared with and the
/// cases, so the same comparison is started once.
pub fn benchmark_id(evolution_id: &str, candidate: &Value, current: (&str, f64), cases_digest: &str) -> String {
    let (profile_id, revision) = current;
    hash(obj! {
        "benchmark" => evolution_id,
        "candidate" => candidate,
        "current" => arr![profile_id, revision],
        "casesDigest" => cases_digest,
    })
}
