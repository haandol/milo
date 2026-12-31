//! The evaluation of an improvement request's build: the benchmark comparison of the definition it wrote.

use base::Result;
use cstore::{
    Benchmark, BenchmarkStatus, FactoryGoal, FactorySource, Profile, Project, Review, Run, RunPhase, RunStatus,
};
use ctx::Ctx;
use domain::{Code, FACTORY_PATH};
use factory_loop_domain::{built_definition, improvement_of};
use jsjson::{Object, Value};
use loop_evolutions::StartOptions;
use profile_domain::{content_digest, parse_definition};
use records::{Entry, listed, put, required, stored};
use rules::budget::{ended_active_ms, ended_active_time, run_budget};
use schemaset::Nullable;
use store::atomic;

use crate::Improvements;
use crate::held_definition::{defined_candidate, renamed_candidate};
use crate::improvements::{bundle_id, comparison_id};
use crate::judgement::{Rebuild, awaits_comparison};

const REBUILT_REASON: &str = "다시 빌드한 정의로 비교합니다.";
const ALLOWANCE_SPENT: &str = "개선 요청의 활성 시간 한도를 다 써서 비교하지 못했습니다.";
const COMPARISON_UNFINISHED: &str = "정의 비교를 마치지 못했습니다.";
const REGRESSIONS: &str = "회귀 사례가 있습니다: ";
const WEAKENING: &str = "약화 변경이 있습니다: ";

impl Improvements {
    /// Evaluates the request's latest build by the benchmark comparison of the definition it wrote with the active profile,
    /// on the cases the request fixed.
    ///
    /// A build whose `MILO.md` is the one the last comparison already judged is judged by that comparison again, without
    /// replaying anything. Otherwise the definition's bundle is prepared, that of an earlier build ends with that reason, and
    /// the comparison starts: it replays the active profile only where an earlier comparison of the request has no result
    /// for it yet. The run then waits for the comparison without a worker or active time, as for external CI.
    ///
    /// A run that is no improvement request in evaluation is `invalid_input`; a project without an administrator is
    /// `forbidden`.
    pub async fn evaluate(&self, ctx: &Ctx, run_id: &str) -> Result<()> {
        let context = &*self.context;
        let store = &*context.store;
        let run = required::<Run>(ctx, store, run_id).await?.value;
        let improvement = improvement_of(&run).filter(|_| run.phase == Some(RunPhase::Evaluating));
        let improvement = improvement.ok_or(Code::InvalidInput)?;
        let administrator = context.administrator(ctx, &run.project_id).await?.ok_or(Code::Forbidden)?;
        // A build that left MILO.md as it was is compared on the base's definition, which is what a merge leaves.
        let built = match built_definition(&run) {
            Some(built) => Some(built),
            None => self.base_definition(ctx, &run).await?,
        };
        let built = built.as_deref();
        let previous = match comparison_id(improvement) {
            Some(id) => stored::<Benchmark>(ctx, store, id).await?.map(|benchmark| benchmark.value),
            None => None,
        };
        if improvement.compared_round != Some(run.rounds) {
            let judged = previous.as_ref().filter(|previous| {
                previous.status != BenchmarkStatus::Running && is_same_content(&improvement.compared_content, built)
            });
            if let Some(judged) = judged {
                self.record_compared_round(ctx, &run).await?;
                self.park(ctx, run_id).await?;
                return self.compared(ctx, judged).await;
            }
            if !self.start_comparison(ctx, &administrator.id, &run, built, previous.as_ref()).await? {
                return Ok(());
            }
        }
        self.park(ctx, run_id).await?;
        self.benchmarks.advance(ctx, Some(&run.project_id)).await
    }

    /// Starts the comparison of the definition the latest build wrote; false when the build was judged without one, because
    /// its `MILO.md` is no valid definition or the request's allowance is spent.
    async fn start_comparison(
        &self,
        ctx: &Ctx,
        administrator_id: &str,
        run: &Run,
        built: Option<&str>,
        previous: Option<&Benchmark>,
    ) -> Result<bool> {
        let context = &*self.context;
        let store = &*context.store;
        let project_id = run.project_id.as_str();
        let improvement = improvement_of(run).ok_or(Code::InvalidInput)?;
        let project = required::<Project>(ctx, store, project_id).await?.value;
        let review = required::<Review>(ctx, store, &improvement.review_id).await?.value;
        let active = required::<Profile>(ctx, store, &project.profile_id).await?;
        let candidate = match built_candidate(&active, run, built)? {
            Ok(candidate) => candidate,
            Err(problem) => {
                self.record_compared_round(ctx, run).await?;
                self.park(ctx, &run.id).await?;
                self.judge(ctx, &run.id, &[problem], Rebuild::Possible).await?;
                return Ok(false);
            }
        };
        let bundle = self.prepare_bundle(ctx, administrator_id, project_id, &review, &candidate).await?.value.id;
        if let Some(earlier) = bundle_id(improvement).filter(|earlier| *earlier != bundle) {
            self.end_bundle(ctx, project_id, earlier, REBUILT_REASON).await?;
        }
        self.change_improvement(ctx, &run.id, |improvement| {
            improvement.delete("benchmarkId");
            improvement
                .set("evolutionId", &bundle)
                .set("comparedRound", run.rounds)
                .set("comparedContent", Value::or_null(built));
        })
        .await?;
        // The comparison spends what the request has left of its one allowance, its earlier comparisons included.
        let latest = required::<Run>(ctx, store, &run.id).await?.value;
        let spent_ms = self.comparison_spend(ctx, &latest).await?;
        let used_ms = ended_active_ms(&latest, context.now() as f64);
        let remaining_ms = run_budget(&latest).limits.active_ms - used_ms - spent_ms;
        if remaining_ms <= 0.0 {
            self.park(ctx, &run.id).await?;
            self.judge(ctx, &run.id, &[ALLOWANCE_SPENT.to_owned()], Rebuild::Useless).await?;
            return Ok(false);
        }
        let reuse = previous.map(|previous| previous.id.as_str());
        let options = StartOptions { reuse, remaining_ms: Some(remaining_ms) };
        let benchmark = self.benchmarks.start(ctx, administrator_id, project_id, &bundle, options).await?.value.id;
        let mut comparisons = latest.improvement.and_then(|batch| batch.comparison_ids).unwrap_or_default();
        if !comparisons.contains(&benchmark) {
            comparisons.push(benchmark.clone());
        }
        self.change_improvement(ctx, &run.id, |improvement| {
            improvement.set("benchmarkId", &benchmark).set("comparisonIds", comparisons.as_slice());
        })
        .await?;
        Ok(true)
    }

    async fn record_compared_round(&self, ctx: &Ctx, run: &Run) -> Result<()> {
        self.change_improvement(ctx, &run.id, |improvement| {
            improvement.set("comparedRound", run.rounds);
        })
        .await
    }

    /// Makes the request wait for its comparison, without a worker or active time.
    async fn park(&self, ctx: &Ctx, run_id: &str) -> Result<()> {
        let store = &*self.context.store;
        let parked = atomic(store, ctx, |ctx| async move {
            let current = required::<Run>(&ctx, store, run_id).await?;
            if current.value.status != RunStatus::Running {
                return Ok(());
            }
            let now = self.context.now();
            let record = ended_active_time(current.object().clone(), &current.value, now as f64)
                .with("status", "awaiting_external")
                .with("stage", "benchmark")
                .with("reason", Value::Null)
                .with("updatedAt", now);
            put::<Run>(&ctx, store, record, current.value.revision).await?;
            Ok(())
        });
        parked.await
    }

    /// Judges the request's latest build by the comparison that ended, when the build waits for it.
    ///
    /// The failures are the comparison's incompleteness, its regressions, and the weakening of both the definition it
    /// compared and the latest build's repository changes.
    pub async fn compared(&self, ctx: &Ctx, benchmark: &Benchmark) -> Result<()> {
        let runs = listed::<Run>(ctx, &*self.context.store, Some(&benchmark.project_id)).await?;
        let batches = runs.iter().filter_map(|run| Some((&run.value, improvement_of(&run.value)?)));
        let compared = batches.into_iter().find(|(_, batch)| comparison_id(batch) == Some(&benchmark.id));
        let Some((run, improvement)) = compared else { return Ok(()) };
        if !awaits_comparison(run) || improvement.compared_round != Some(run.rounds) {
            return Ok(());
        }
        let is_incomplete = benchmark.status == BenchmarkStatus::Incomplete;
        let mut failures = Vec::new();
        if is_incomplete {
            failures.push(benchmark.reason.as_deref().unwrap_or(COMPARISON_UNFINISHED).to_owned());
        }
        if !benchmark.regressions.is_empty() {
            failures.push(format!("{REGRESSIONS}{}", benchmark.regressions.join(", ")));
        }
        let weakening = [&benchmark.weakening[..], improvement.weakening.as_deref().unwrap_or_default()].concat();
        if !weakening.is_empty() {
            failures.push(format!("{WEAKENING}{}", weakening.join(", ")));
        }
        // An incomplete comparison spent the allowance or could not compare: building again cannot change that.
        let rebuild = if is_incomplete { Rebuild::Useless } else { Rebuild::Possible };
        self.judge(ctx, &run.id, &failures, rebuild).await
    }
}

/// Whether the content a comparison recorded, null for no `MILO.md`, is what was built; one it did not record never is.
fn is_same_content(recorded: &Nullable<String>, built: Option<&str>) -> bool {
    match recorded {
        Nullable::Absent => false,
        Nullable::Null => built.is_none(),
        Nullable::Value(recorded) => built == Some(recorded),
    }
}

/// The profile candidate the build's `MILO.md` yields over the active profile, or the active profile's settings when there
/// is none. A `MILO.md` that is no valid definition is the build's failure: the inner error is why.
fn built_candidate(active: &Entry<Profile>, run: &Run, built: Option<&str>) -> Result<Result<Object, String>> {
    let Some(text) = built else { return renamed_candidate(active, " · 개선 요청").map(Ok) };
    let parsed = match parse_definition(text, FactoryGoal::Product) {
        Ok(parsed) => parsed,
        Err(problems) => {
            let problems = problems.join(" ");
            return Ok(Err(format!("빌드한 {FACTORY_PATH}가 올바른 정의가 아닙니다: {problems}")));
        }
    };
    let digest = content_digest(text);
    let source = FactorySource {
        path: FACTORY_PATH.to_owned(),
        commit: run.source_sha.clone(),
        digest: digest.clone(),
        content_digest: Some(digest),
    };
    defined_candidate(active, &parsed, source).map(Ok)
}
