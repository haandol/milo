//! What the replays of a comparison show: how each is scored, and how the whole is judged once it ended.

use std::collections::HashMap;

use base::Result;
use cstore::{
    Benchmark, BenchmarkArmResult, BenchmarkArmResultStatus, BenchmarkCase, BenchmarkEffect, BenchmarkResult,
    BenchmarkStatus, Cause, DevelopmentCheck, Profile, Run,
};
use ctx::Ctx;
use domain::{ProbeProof, probe_evidence, recorded_checks_passed};
use jsjson::{Object, Value, obj};
use records::{listed, put, required, stored};
use store::atomic;

use crate::Benchmarks;
use crate::benchmarks::{arm_result, is_active, replays};

const MIXED_VERSIONS_REASON: &str = "두 쪽 재실행의 모델·도구 버전이 다른 사례가 있어 그 사례는 미확인입니다.";

impl Benchmarks {
    /// Records what a replay that ended showed (see [`score`]); a run that is no replay, runs still or whose result is
    /// recorded changes nothing.
    pub async fn record(&self, ctx: &Ctx, run: &Run) -> Result<()> {
        let Some(replay) = run.benchmark.as_ref().filter(|_| !is_active(run)) else { return Ok(()) };
        let context = &*self.context;
        let store = &*context.store;
        let recorded = atomic(store, ctx, |ctx| async move {
            let ctx = &ctx;
            let Some(benchmark) = stored::<Benchmark>(ctx, store, &replay.id).await? else { return Ok(()) };
            let case = benchmark.value.cases.iter().find(|case| case.key == replay.case_key);
            let result = benchmark.value.results.iter().find(|result| result.key == replay.case_key);
            let (Some(case), Some(result)) = (case, result) else { return Ok(()) };
            let is_running = benchmark.value.status == BenchmarkStatus::Running;
            if !is_running || arm_result(result, replay.arm).is_some() {
                return Ok(());
            }
            let current = required::<Profile>(ctx, store, &benchmark.value.current.profile_id).await?.value;
            let tokens = run.usage.as_ref().map(|usage| usage.input_tokens + usage.output_tokens);
            let shown = obj! {
                "status" => score(run, case, &current)?.as_str(),
                "runId" => &run.id,
                "rounds" => run.attempts.len(),
                "activeMs" => run.active_ms,
                "tokens" => Value::or_null(tokens),
            };
            let mut record = benchmark.object().clone();
            for result in result_records(&mut record) {
                if result.string("key").is_some_and(|key| *key == replay.case_key) {
                    result.set(replay.arm.as_str(), &shown);
                }
            }
            record.set("updatedAt", context.now());
            put::<Benchmark>(ctx, store, record, benchmark.value.revision).await?;
            Ok(())
        });
        recorded.await
    }

    /// Ends a running comparison and judges it.
    ///
    /// A case whose two replays report different model or tool versions is no comparison of the profiles: both its arms
    /// stay unknown, it counts neither as a regression nor as an effect, and the comparison ends incomplete with that
    /// reason, so it does not allow activation.
    pub(crate) async fn judge(
        &self,
        ctx: &Ctx,
        id: &str,
        status: BenchmarkStatus,
        reason: Option<&str>,
    ) -> Result<()> {
        let context = &*self.context;
        let store = &*context.store;
        let judged = atomic(store, ctx, |ctx| async move {
            let ctx = &ctx;
            let benchmark = required::<Benchmark>(ctx, store, id).await?;
            if benchmark.value.status != BenchmarkStatus::Running {
                return Ok(());
            }
            let runs = listed::<Run>(ctx, store, Some(&benchmark.value.project_id)).await?;
            let replays: HashMap<&str, &Run> = runs
                .iter()
                .map(|run| &run.value)
                .filter(|run| replays(run, id))
                .map(|run| (run.id.as_str(), run))
                .collect();
            let mut record = benchmark.object().clone();
            let mut results = benchmark.value.results;
            let mut is_mixed = false;
            for (result, result_record) in results.iter_mut().zip(result_records(&mut record)) {
                if versions_differ(result, &replays) {
                    is_mixed = true;
                    mark_unknown(result, result_record);
                }
            }
            let regressions: Vec<String> = keys(results.iter().filter(|result| regressed(result)));
            let improved: Vec<String> = keys(results.iter().filter(|result| {
                let case = benchmark.value.cases.iter().find(|case| case.key == result.key);
                case.is_some_and(|case| has_improved(case, result))
            }));
            let reasons: Vec<&str> = reason.into_iter().chain(is_mixed.then_some(MIXED_VERSIONS_REASON)).collect();
            let status = if is_mixed { BenchmarkStatus::Incomplete } else { status };
            let has_effect = !improved.is_empty();
            let effect = if has_effect { BenchmarkEffect::Confirmed } else { BenchmarkEffect::Unconfirmed };
            record
                .set("status", status.as_str())
                .set("reason", Value::or_null((!reasons.is_empty()).then(|| reasons.join(" "))))
                .set("regressions", regressions)
                .set("improved", improved)
                .set("effect", effect.as_str())
                .set("updatedAt", context.now());
            put::<Benchmark>(ctx, store, record, benchmark.value.revision).await?;
            Ok(())
        });
        judged.await
    }
}

/// What the replay showed of the case. Both arms are scored alike: by the same fixed probe, and by the registered checks
/// of the active profile the comparison started with that the scenario names. A candidate that changed or dropped such a
/// check proved nothing about it, so that case stays unknown.
fn score(run: &Run, case: &BenchmarkCase, current: &Profile) -> Result<BenchmarkArmResultStatus> {
    let mut verified = run.business_verification.iter().flat_map(|verification| &verification.scenarios);
    let Some(scenario) = verified.find(|scenario| scenario.id == case.scenario.id) else {
        return Ok(BenchmarkArmResultStatus::Unknown);
    };
    let proof = match &scenario.probe {
        Some(receipt) => {
            let behavior = case.scenario.behavior.and_then(|behavior| behavior.as_str().parse().ok());
            let receipt = jsjson::from_value(jsjson::to_value(receipt)?)?;
            probe_evidence(behavior, Some(&receipt))
        }
        None => ProbeProof::None,
    };
    let named = &case.scenario.check_refs;
    let checks: Vec<DevelopmentCheck> =
        current.checks.iter().filter(|check| named.contains(&check.name)).cloned().collect();
    let is_registered = |name: &String| checks.iter().any(|check| check.name == *name);
    let checks_passed = named.iter().all(is_registered) && recorded_checks_passed(&checks, &scenario.checks);
    Ok(match scenario.status {
        BenchmarkArmResultStatus::Passed if proof == ProbeProof::Executed && checks_passed => {
            BenchmarkArmResultStatus::Passed
        }
        BenchmarkArmResultStatus::Failed => BenchmarkArmResultStatus::Failed,
        _ if proof == ProbeProof::Failed => BenchmarkArmResultStatus::Failed,
        _ => BenchmarkArmResultStatus::Unknown,
    })
}

/// The results of a comparison's record, one to a case.
fn result_records(record: &mut Object) -> impl Iterator<Item = &mut Object> {
    let results = record.get_mut("results").and_then(Value::as_array_mut);
    results.into_iter().flatten().filter_map(Value::as_object_mut)
}

/// Whether the two replays of the case both report a model, or both a tool version, and it is not the same one.
fn versions_differ(result: &BenchmarkResult, replays: &HashMap<&str, &Run>) -> bool {
    let replay_of = |result: &Option<BenchmarkArmResult>| {
        let run_id = result.as_ref()?.run_id.as_deref()?;
        replays.get(run_id).copied()
    };
    let (Some(current), Some(candidate)) = (replay_of(&result.current), replay_of(&result.candidate)) else {
        return false;
    };
    let differ = |a: &Option<String>, b: &Option<String>| a.is_some() && b.is_some() && a != b;
    differ(&current.model, &candidate.model) || differ(&current.tool_version, &candidate.tool_version)
}

/// Makes both arms of the case unknown, in its result and in the record of it.
fn mark_unknown(result: &mut BenchmarkResult, record: &mut Object) {
    for arm in [&mut result.current, &mut result.candidate].into_iter().flatten() {
        arm.status = BenchmarkArmResultStatus::Unknown;
    }
    for arm in ["current", "candidate"] {
        if let Some(arm) = record.object_mut(arm) {
            arm.set("status", BenchmarkArmResultStatus::Unknown.as_str());
        }
    }
}

fn passed(result: &Option<BenchmarkArmResult>) -> Option<&BenchmarkArmResult> {
    result.as_ref().filter(|result| result.status == BenchmarkArmResultStatus::Passed)
}

/// Whether the case passed under the active profile and does not under the candidate.
fn regressed(result: &BenchmarkResult) -> bool {
    passed(&result.current).is_some() && passed(&result.candidate).is_none()
}

/// Whether the candidate repaired a case of the grouped requests: it passes only under the candidate, or, for a request
/// that is evidence of an inefficient procedure, under both with less work.
fn has_improved(case: &BenchmarkCase, result: &BenchmarkResult) -> bool {
    let Some(candidate) = passed(&result.candidate).filter(|_| case.origin) else { return false };
    let Some(current) = passed(&result.current) else { return true };
    let is_inefficient = case.causes.as_ref().is_some_and(|causes| causes.contains(&Cause::WorkflowInefficient));
    is_inefficient && (candidate.rounds < current.rounds || candidate.active_ms < current.active_ms)
}

fn keys<'a>(results: impl Iterator<Item = &'a BenchmarkResult>) -> Vec<String> {
    results.map(|result| result.key.clone()).collect()
}
