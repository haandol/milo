//! Why the profile candidate of a bundle is not activated yet.

use base::Result;
use cstore::{
    Benchmark, BenchmarkEffect, BenchmarkStatus, Evolution, EvolutionTarget, EvolutionTargetKind,
    FactoryDefinitionRecord, Profile, Project, Pull, RemotePullState, Review, ReviewKind, Run, RunImprovement,
};
use ctx::Ctx;
use factory_loop_domain::improvement_of;
use loop_records::{improvement_batch_of, unsettled_publications};
use platform::StateStore;
use profile::factory_definition_record_id;
use records::{Entry, listed, required, stored};

use crate::Benchmarks;

const NO_BATCH: &str = "개선 묶음 PR 없이 만든 후보는 활성화할 수 없습니다.";
const BATCH_ENDED: &str = "끝난 개선 묶음의 후보는 활성화할 수 없습니다.";
const NO_COMPARISON: &str = "벤치마크 비교가 없습니다.";
const COMPARISON_RUNNING: &str = "벤치마크 비교가 진행 중입니다.";
const PUBLICATION_UNSETTLED: &str = "결과가 불명확한 개선 묶음 게시가 있어 활성화할 수 없습니다. 다음 조회나 관리자의 결과 확정으로 그 게시를 정리하거나, 번들을 거절하고 묶음을 끝내야 합니다.";
const COMPARISON_UNFINISHED: &str = "벤치마크 비교를 마치지 못했습니다.";
const OTHER_CURRENT_PROFILE: &str = "비교한 현재 프로파일이 지금의 활성 프로파일이 아닙니다.";
const OTHER_CASES: &str = "비교한 사례가 개선 묶음이 고정한 사례와 다릅니다.";
const REGRESSIONS: &str = "회귀 사례가 있습니다: ";
const WEAKENING: &str = "약화 변경이 있습니다: ";
const EFFECT_UNCONFIRMED: &str = "효과 미확인 표시를 확인해야 활성화할 수 있습니다.";
const NOT_MERGED: &str = "개선 묶음 PR이 아직 병합되지 않았습니다.";
const OTHER_DEFINITION: &str = "병합한 정의가 비교한 개정과 다릅니다. 다시 비교해야 합니다.";

impl Benchmarks {
    /// The comparison of exactly the bundle's profile candidate that its improvement batch started and names; None when
    /// there is none. No other comparison of the bundle, however recent, stands for it.
    pub async fn comparison_of(&self, ctx: &Ctx, evolution_id: &str) -> Result<Option<Benchmark>> {
        let store = &*self.context.store;
        let evolution = required::<Evolution>(ctx, store, evolution_id).await?.value;
        let Some(target) = profile_target(&evolution) else { return Ok(None) };
        let batch = improvement_batch_of(ctx, store, &evolution.project_id, evolution_id).await?;
        let named = batch.as_ref().and_then(|batch| improvement_of(&batch.value)?.benchmark_id.as_deref());
        let Some(id) = named.filter(|id| !id.is_empty()) else { return Ok(None) };
        let benchmark = stored::<Benchmark>(ctx, store, id).await?.map(|benchmark| benchmark.value);
        Ok(benchmark.filter(|benchmark| {
            benchmark.evolution_id == evolution_id
                && benchmark.candidate.profile_id == target.id
                && benchmark.candidate.revision == target.revision
        }))
    }

    /// Why activating the bundle's profile candidate is refused, for people to read; none when its comparison allows it
    /// or it needs none. `acknowledged` says that the caller knows the effect is unconfirmed.
    ///
    /// A publication of its batch whose outcome is still unclear refuses it until a read or an administrator's settlement
    /// clears that publication; rejecting the bundle instead lets the administrator end the batch with it.
    pub async fn activation_problems(
        &self,
        ctx: &Ctx,
        evolution_id: &str,
        acknowledged: bool,
    ) -> Result<Vec<String>> {
        let store = &*self.context.store;
        let one = |problem: &str| Ok(vec![problem.to_owned()]);
        let evolution = required::<Evolution>(ctx, store, evolution_id).await?.value;
        let project_id = evolution.project_id.as_str();
        let review = required::<Review>(ctx, store, &evolution.review_id).await?.value;
        let target = profile_target(&evolution).filter(|_| review.kind == ReviewKind::Pattern);
        let Some(target) = target else { return Ok(Vec::new()) };
        let batch = improvement_batch_of(ctx, store, project_id, evolution_id).await?.map(|batch| batch.value);
        let Some((batch, improvement)) = batch.as_ref().and_then(|run| Some((run, improvement_of(run)?))) else {
            return one(NO_BATCH);
        };
        if improvement.ended.is_some() {
            return one(BATCH_ENDED);
        }
        let Some(benchmark) = self.comparison_of(ctx, evolution_id).await? else { return one(NO_COMPARISON) };
        if benchmark.status == BenchmarkStatus::Running {
            return one(COMPARISON_RUNNING);
        }
        let mut problems = Vec::new();
        if !unsettled_publications(ctx, store, batch).await?.is_empty() {
            problems.push(PUBLICATION_UNSETTLED.to_owned());
        }
        problems.extend(comparison_problems(ctx, store, improvement, &benchmark, project_id).await?);
        let is_unconfirmed = benchmark.effect == Some(BenchmarkEffect::Unconfirmed);
        if is_unconfirmed && !acknowledged {
            problems.push(EFFECT_UNCONFIRMED.to_owned());
        }
        problems.extend(merge_problem(ctx, store, batch, target).await?.map(str::to_owned));
        Ok(problems)
    }
}

/// What the ended comparison itself shows against the candidate.
async fn comparison_problems(
    ctx: &Ctx,
    store: &dyn StateStore,
    batch: &RunImprovement,
    benchmark: &Benchmark,
    project_id: &str,
) -> Result<Vec<String>> {
    let mut problems = Vec::new();
    if benchmark.status == BenchmarkStatus::Incomplete {
        problems.push(benchmark.reason.clone().unwrap_or_else(|| COMPARISON_UNFINISHED.to_owned()));
    }
    let project = required::<Project>(ctx, store, project_id).await?.value;
    let current = required::<Profile>(ctx, store, &project.profile_id).await?.value;
    if benchmark.current.profile_id != current.id || benchmark.current.revision != current.revision {
        problems.push(OTHER_CURRENT_PROFILE.to_owned());
    }
    if !replays_fixed_cases(benchmark, batch) {
        problems.push(OTHER_CASES.to_owned());
    }
    if !benchmark.regressions.is_empty() {
        problems.push(format!("{REGRESSIONS}{}", benchmark.regressions.join(", ")));
    }
    let batch_weakening = batch.weakening.as_deref().unwrap_or_default();
    let weakening = [&benchmark.weakening, batch_weakening].concat();
    if !weakening.is_empty() {
        problems.push(format!("{WEAKENING}{}", weakening.join(", ")));
    }
    Ok(problems)
}

/// Whether the comparison holds exactly the kept cases the batch fixed, so that no case was left out after results.
fn replays_fixed_cases(benchmark: &Benchmark, batch: &RunImprovement) -> bool {
    let kept = benchmark.cases.iter().filter(|case| !case.origin);
    let mut kept: Vec<Option<&str>> = kept.map(|case| case.evaluation_case_id.as_deref()).collect();
    let mut fixed: Vec<Option<&str>> = batch.case_ids.iter().map(|id| Some(id.as_str())).collect();
    kept.sort_unstable();
    fixed.sort_unstable();
    kept == fixed
}

/// A batch's definition activates only once its pull request merged, and only while the default branch holds exactly the
/// definition that was compared.
async fn merge_problem(
    ctx: &Ctx,
    store: &dyn StateStore,
    batch: &Run,
    target: &EvolutionTarget,
) -> Result<Option<&'static str>> {
    let pulls = listed::<Pull>(ctx, store, Some(&batch.project_id)).await?;
    let pull = pulls.iter().map(|pull| &pull.value).find(|pull| pull.run_id == batch.id);
    if pull.is_none_or(|pull| pull.remote.state != RemotePullState::Merged) {
        return Ok(Some(NOT_MERGED));
    }
    let candidate = required::<Profile>(ctx, store, &target.id).await?;
    let id = factory_definition_record_id(&batch.project_id);
    let observed = stored::<FactoryDefinitionRecord>(ctx, store, &id).await?;
    let is_compared = observed.is_some_and(|observed| holds_definition(&observed, &candidate));
    Ok((!is_compared).then_some(OTHER_DEFINITION))
}

/// Whether the observed definition is the one the candidate was made from. The text's own digest decides where both have
/// it, because the provider's digest of the same text differs by provider. A candidate without a source was made without a
/// definition, and none is observed then.
fn holds_definition(observed: &Entry<FactoryDefinitionRecord>, candidate: &Entry<Profile>) -> bool {
    let observed = &observed.value;
    let Some(source) = candidate.value.source.get() else { return observed.digest.is_none() };
    let observed_content = observed.content_digest.get().filter(|digest| !digest.is_empty());
    let compared_content = source.content_digest.as_ref().filter(|digest| !digest.is_empty());
    match (observed_content, compared_content) {
        (Some(observed), Some(compared)) => observed == compared,
        _ => observed.digest.as_ref() == Some(&source.digest),
    }
}

fn profile_target(evolution: &Evolution) -> Option<&EvolutionTarget> {
    evolution.targets.iter().find(|target| target.kind == EvolutionTargetKind::Profile)
}
