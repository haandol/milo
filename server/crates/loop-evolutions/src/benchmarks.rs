//! The comparison of an improvement batch's profile candidate with the active profile: how it starts and which replay is
//! next.

use std::sync::{Arc, OnceLock, Weak};

use async_trait::async_trait;
use base::{Error, Result};
use cstore::{
    Benchmark, BenchmarkArmResult, BenchmarkCase, BenchmarkResult, BenchmarkStatus, Evolution, EvolutionStatus,
    EvolutionTargetKind, Profile, Project, ProjectStatus, Review, ReviewKind, Role, Run, RunBenchmarkArm,
};
use ctx::Ctx;
use domain::{Code, ensure, fail};
use factory_loop_domain::{ACTIVE_STATUSES, improvement_of};
use jsjson::{Object, Value, arr, obj};
use loop_records::improvement_batch_of;
use platform::{Context, StateStore, ensure_active, hash};
use records::{Entry, listed, object, put, required, stored};
use rules::budget::run_budget;
use store::Kind;

use crate::benchmark_cases::{Case, benchmark_id, fixed_cases, origin_cases};

/// How often each replay may repair, as a request's change would; the whole comparison shares one time allowance.
const REPLAY_ROUNDS: usize = 3;

/// The profiles of a comparison in the order a case is replayed under them.
const ARMS: [RunBenchmarkArm; 2] = [RunBenchmarkArm::Current, RunBenchmarkArm::Candidate];

const ALLOWANCE_SPENT_REASON: &str = "비교 한도가 소진되어 남은 사례는 미확인입니다.";
const REMOVED_CHECK: &str = "등록 검사 제거·변경: ";
const REMOVED_REQUIRED_CI: &str = "필수 외부 CI 제거: ";

/// Continues what waits on a comparison, such as an improvement batch's draft decision, once it ended. Its failure is
/// left for the next control pass, which looks at the finished comparison again.
#[async_trait]
pub trait ComparisonObserver: Send + Sync {
    async fn comparison_ended(&self, ctx: &Ctx, benchmark: &Benchmark) -> Result<()>;
}

/// The comparisons of improvement batches' profile candidates with the active profile.
///
/// The case set is the probes the grouped requests fixed plus the kept evaluation cases the batch fixed when its
/// improvement run started, and the allowance is the batch's own; neither is anyone's input, and a comparison's set and
/// digest never change once it started. Each case is replayed once under each profile from the same source version and
/// inputs, and scored by the same fixed probe and the active profile's registered checks; a case whose two replays ran on
/// different model or tool versions is not scored. Replays never publish, and start only while no request work of the
/// project is queued or running.
///
/// Activation reads only the comparison the batch started and needs no regression and no weakening; the effect is shown
/// (see [`Benchmarks::activation_problems`]).
pub struct Benchmarks {
    pub(crate) context: Arc<Context>,
    observer: OnceLock<Weak<dyn ComparisonObserver>>,
}

/// How a comparison starts.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StartOptions<'a> {
    /// An earlier comparison whose replays under the active profile stand for this one's when it compared the same cases
    /// under that same profile.
    pub reuse: Option<&'a str>,
    /// What the improvement request has left of its active-time allowance; the whole allowance without it.
    pub remaining_ms: Option<f64>,
}

/// The one replay of a case under one of the profiles.
struct Replay<'a> {
    benchmark: &'a Benchmark,
    case: &'a BenchmarkCase,
    /// The case's fixed probe as the comparison records it.
    probe: &'a Value,
    arm: RunBenchmarkArm,
    /// What the comparison has left of its active-time allowance.
    remaining_ms: f64,
}

impl Benchmarks {
    pub fn new(context: Arc<Context>) -> Benchmarks {
        Benchmarks { context, observer: OnceLock::new() }
    }

    /// Tells the observer of every comparison that ends from now on; only the first observer is kept. The comparisons do
    /// not keep it alive: whoever connects the services holds it.
    pub fn observe(&self, observer: Weak<dyn ComparisonObserver>) {
        self.observer.get_or_init(|| observer);
    }

    /// Starts the comparison of an improvement batch's bundle, or finds the one already started. An administrator only.
    ///
    /// Its cases and its allowance are what the batch fixed. Neither is an input, so a comparison can never be started
    /// again with cases left out or an allowance chosen after its results were seen. Only the bundle prepared from an open
    /// batch's pull request head is compared (`not_ready`); a bundle that is decided or another project's is `not_found`.
    ///
    /// The comparison also keeps each case's request as it reads it then (its ticket and times, outside the case set and
    /// its digest), which every round of both arms renders from.
    pub async fn start(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        evolution_id: &str,
        options: StartOptions<'_>,
    ) -> Result<Entry<Benchmark>> {
        let context = &*self.context;
        let store = &*context.store;
        let project = context.project(ctx, actor_id, project_id, Role::Admin).await?;
        ensure_active(&project)?;
        let evolution = required::<Evolution>(ctx, store, evolution_id).await?;
        let is_proposed = evolution.value.status == EvolutionStatus::Proposed;
        ensure(evolution.value.project_id == project_id && is_proposed, Code::NotFound)?;
        let review = required::<Review>(ctx, store, &evolution.value.review_id).await?.value;
        let pattern = review.evidence.pattern.as_ref().filter(|_| review.kind == ReviewKind::Pattern);
        let pattern = pattern.ok_or(Code::NotReady)?;
        let batch = improvement_batch_of(ctx, store, project_id, evolution_id).await?;
        let batch = &batch.ok_or(Code::NotReady)?.value;
        let improvement = improvement_of(batch).filter(|batch| batch.ended.is_none()).ok_or(Code::NotReady)?;
        let target_records = evolution.object().array("targets").unwrap_or_default();
        let target = evolution.value.targets.iter().zip(target_records);
        let target = target.into_iter().find(|(target, _)| target.kind == EvolutionTargetKind::Profile);
        let (target, target_record) = target.ok_or(Code::NotReady)?;
        let candidate = &required::<Profile>(ctx, store, &target.id).await?.value;
        ensure(candidate.revision == target.revision, Code::Conflict)?;
        let current = &required::<Profile>(ctx, store, &project.profile_id).await?.value;

        let runs = listed::<Run>(ctx, store, Some(project_id)).await?;
        let mut cases = origin_cases(&runs, pattern, improvement);
        cases.extend(fixed_cases(ctx, store, project_id, improvement).await?);
        ensure(!cases.is_empty(), Code::NotReady)?;
        let cases = &cases;
        let case_records = &cases.iter().map(|case| &case.record).collect::<Value>();
        let cases_digest = &hash(case_records);
        let id = &benchmark_id(evolution_id, target_record, (&current.id, current.revision), cases_digest);
        let active_ms = options.remaining_ms.unwrap_or_else(|| run_budget(batch).limits.active_ms);

        let started = context.write_once(ctx, actor_id, project_id, "benchmark.started", id, |ctx| async move {
            let ctx = &ctx;
            context.project(ctx, actor_id, project_id, Role::Admin).await?;
            if let Some(started) = stored::<Benchmark>(ctx, store, id).await? {
                return Ok((started, false));
            }
            // The active profile's results of an earlier comparison stand, so a rebuild replays only the candidate.
            let earlier = match options.reuse.filter(|id| !id.is_empty()) {
                Some(id) => stored::<Benchmark>(ctx, store, id).await?,
                None => None,
            };
            let earlier = earlier.filter(|earlier| {
                earlier.value.current.profile_id == current.id
                    && earlier.value.current.revision == current.revision
                    && earlier.value.cases_digest == *cases_digest
            });
            let result = |case: &Case| {
                let current = earlier.as_ref().map_or(Value::Null, |earlier| current_result(earlier, &case.key));
                obj! { "key" => &case.key, "current" => current, "candidate" => Value::Null }
            };
            let limits = obj! { "activeMs" => active_ms, "rounds" => cases.len() * ARMS.len() * REPLAY_ROUNDS };
            let record = context
                .entity(project_id, id)
                .object()
                .with("evolutionId", evolution_id)
                .with("current", profile_reference(current))
                .with("candidate", profile_reference(candidate))
                .with("cases", case_records)
                .with("casesDigest", cases_digest)
                .with("caseRequests", case_requests(ctx, store, cases).await?)
                .with("budget", obj! { "id" => id, "limits" => limits })
                .with("status", BenchmarkStatus::Running.as_str())
                .with("reason", Value::Null)
                .with("results", cases.iter().map(result).collect::<Value>())
                .with("regressions", arr![])
                .with("improved", arr![])
                // The definition's own weakening. What the batch's repository changes weaken is read from its latest build
                // wherever the comparison is judged, so a rebuild that repaired it is not held by an earlier one.
                .with("weakening", weakening(current, candidate))
                .with("effect", Value::Null)
                .with("startedBy", actor_id);
            Ok((put::<Benchmark>(ctx, store, record, 0.0).await?, true))
        });
        Ok(started.await?.0)
    }

    /// Records what the replays of every running comparison of the project showed, every project's for None, and starts the
    /// next replay of each, or ends it when none is left.
    pub async fn advance(&self, ctx: &Ctx, project_id: Option<&str>) -> Result<()> {
        for benchmark in listed::<Benchmark>(ctx, &*self.context.store, project_id).await? {
            if benchmark.value.status == BenchmarkStatus::Running {
                self.advance_one(ctx, &benchmark.value).await?;
            }
        }
        Ok(())
    }

    /// Advances one running comparison. It waits while its project has no administrator or is not active.
    async fn advance_one(&self, ctx: &Ctx, benchmark: &Benchmark) -> Result<()> {
        let context = &*self.context;
        let store = &*context.store;
        let project_id = benchmark.project_id.as_str();
        let Some(administrator) = context.administrator(ctx, project_id).await? else { return Ok(()) };
        let project = required::<Project>(ctx, store, project_id).await?.value;
        if project.status != ProjectStatus::Active {
            return Ok(());
        }
        let runs = listed::<Run>(ctx, store, Some(project_id)).await?;
        let runs = || runs.iter().map(|run| &run.value);
        let replays: Vec<&Run> = runs().filter(|run| replays(run, &benchmark.id)).collect();
        for replay in &replays {
            self.record(ctx, replay).await?;
        }

        let benchmark = required::<Benchmark>(ctx, store, &benchmark.id).await?;
        let is_running = benchmark.value.status == BenchmarkStatus::Running;
        if !is_running || replays.iter().any(|run| is_active(run)) {
            return Ok(());
        }
        let id = &benchmark.value.id;
        let spent_ms: f64 = replays.iter().map(|run| run.active_ms).sum();
        let allowed_ms = benchmark.value.budget.limits.active_ms;
        if spent_ms >= allowed_ms {
            return self.finish(ctx, id, BenchmarkStatus::Incomplete, Some(ALLOWANCE_SPENT_REASON)).await;
        }
        let remaining_ms = allowed_ms - spent_ms;
        let Some(replay) = next_replay(&benchmark, &replays, remaining_ms) else {
            return self.finish(ctx, id, BenchmarkStatus::Completed, None).await;
        };
        // Request work of the project goes first. The improvement request that waits for this very comparison is no such
        // work.
        let awaits_comparison = |run: &Run| {
            let named = run.improvement.as_ref().and_then(|batch| batch.benchmark_id.as_ref());
            named == Some(id) && run.stage == "benchmark"
        };
        if runs().any(|run| run.benchmark.is_none() && is_active(run) && !awaits_comparison(run)) {
            return Ok(());
        }
        self.queue(ctx, &administrator.id, &replay).await
    }

    /// Queues the replay: a copy of the case's change work under the arm's profile, from its fixed source version.
    ///
    /// Its id follows from the comparison, the case and the arm, so an arm has one replay: one already queued, by a
    /// dispatcher tick and a replay's conductor deciding from the same comparison at once, is left as it is.
    async fn queue(&self, ctx: &Ctx, administrator_id: &str, replay: &Replay<'_>) -> Result<()> {
        let Replay { benchmark, case, probe, arm, remaining_ms } = *replay;
        let context = &*self.context;
        let store = &*context.store;
        let project_id = benchmark.project_id.as_str();
        let replayed = &object(&store.require(ctx, Kind::Runs, &case.run_id).await?)?;
        let (profile_id, revision) = match arm {
            RunBenchmarkArm::Current => (&benchmark.current.profile_id, benchmark.current.revision),
            RunBenchmarkArm::Candidate => (&benchmark.candidate.profile_id, benchmark.candidate.revision),
        };
        let profile = &required::<Profile>(ctx, store, profile_id).await?;
        ensure(profile.value.revision == revision, Code::Conflict)?;
        let project = &required::<Project>(ctx, store, project_id).await?.value;
        let identity = &hash(obj! { "replay" => &benchmark.id, "case" => &case.key, "arm" => arm.as_str() });
        let id = &identity[..32];
        if store.get(ctx, Kind::Runs, id).await?.is_some() {
            return Ok(());
        }
        let action = "benchmark.replay_queued";
        let queued = context.write(ctx, administrator_id, project_id, action, &benchmark.id, |ctx| async move {
            let ctx = &ctx;
            if store.get(ctx, Kind::Runs, id).await?.is_some() {
                return fail(Code::Conflict);
            }
            let basis = context.basis(ctx, project, None).await?;
            // Each replay repairs at most like a request's change and spends only what the comparison has left.
            let limits = obj! { "activeMs" => js::max(1.0, remaining_ms), "rounds" => REPLAY_ROUNDS };
            let snapshot = |member: &str| Value::or_null(replayed.get(member));
            let mut record = context
                .entity(project_id, id)
                .object()
                .with("kind", "change")
                .with("benchmark", obj! { "id" => &benchmark.id, "arm" => arm.as_str(), "caseKey" => &case.key })
                .with("requestId", Value::Null)
                .with("logicalKey", format!("benchmark:{}:{}:{}", benchmark.id, case.key, arm.as_str()))
                .with("actorId", administrator_id)
                .with("originalActorId", administrator_id)
                .with("resumedBy", arr![])
                .with("status", "queued")
                .with("stage", "queued")
                .with("reason", Value::Null)
                .with("sourceSha", &case.source_sha)
                .with("baselineId", Value::or_null(project.baseline_id.as_ref()))
                .with("ontologyId", replayed.member("ontologyId"))
                .with("profile", profile.object())
                .with("decisionIds", replayed.member("decisionIds"))
                .with("decisionRevisions", replayed.member("decisionRevisions"))
                .with("basis", basis)
                .with("budget", obj! { "id" => identity, "limits" => limits })
                .with("requestSnapshot", snapshot("requestSnapshot"))
                .with("analysisSnapshot", snapshot("analysisSnapshot"));
            if replayed.truthy("requiredScenarios") {
                record.set("requiredScenarios", replayed.member("requiredScenarios"));
            }
            let record = record
                .with("evaluationProbes", arr![probe])
                .with("activeMs", 0)
                .with("rounds", 0)
                .with("activeSince", Value::Null)
                .with("cancelRequested", false)
                .with("predecessorId", Value::Null)
                .with("changes", arr![])
                .with("checks", arr![])
                .with("attempts", arr![])
                .with("model", Value::Null)
                .with("toolVersion", Value::Null)
                .with("usage", Value::Null)
                .with("resultId", Value::Null);
            put::<Run>(ctx, store, record, 0.0).await
        });
        let Err(error) = queued.await else { return Ok(()) };
        // Another advance may have queued it meanwhile: the arm keeps that one replay.
        match store.get(ctx, Kind::Runs, id).await {
            Ok(Some(_)) => Ok(()),
            Ok(None) => Err(error),
            Err(unread) => Err(Error::join([error.clone(), unread]).unwrap_or(error)),
        }
    }

    /// Ends the comparison and judges it (see [`Benchmarks::judge`]), then tells the observer.
    async fn finish(&self, ctx: &Ctx, id: &str, status: BenchmarkStatus, reason: Option<&str>) -> Result<()> {
        self.judge(ctx, id, status, reason).await?;
        let benchmark = required::<Benchmark>(ctx, &*self.context.store, id).await?.value;
        let observer = self.observer.get().and_then(Weak::upgrade);
        if let Some(observer) = observer.filter(|_| benchmark.status != BenchmarkStatus::Running) {
            // The next control pass looks at the finished comparison again.
            let _ = observer.comparison_ended(ctx, &benchmark).await;
        }
        Ok(())
    }
}

/// Whether the run is a replay of the comparison.
pub(crate) fn replays(run: &Run, benchmark_id: &str) -> bool {
    run.benchmark.as_ref().is_some_and(|replay| replay.id == benchmark_id)
}

pub(crate) fn is_active(run: &Run) -> bool {
    ACTIVE_STATUSES.contains(&run.status)
}

/// What the case's replay under the arm showed; None until it is recorded.
pub(crate) fn arm_result(result: &BenchmarkResult, arm: RunBenchmarkArm) -> Option<&BenchmarkArmResult> {
    match arm {
        RunBenchmarkArm::Current => result.current.as_ref(),
        RunBenchmarkArm::Candidate => result.candidate.as_ref(),
    }
}

/// The replay of the first case and arm that has neither a result nor a replay yet; None when all have.
fn next_replay<'a>(benchmark: &'a Entry<Benchmark>, replays: &[&Run], remaining_ms: f64) -> Option<Replay<'a>> {
    let Benchmark { cases, results, .. } = &benchmark.value;
    let is_done = |case: &BenchmarkCase, arm: RunBenchmarkArm| {
        let result = results.iter().find(|result| result.key == case.key);
        let is_replay = |run: &&Run| {
            run.benchmark.as_ref().is_some_and(|replay| replay.case_key == case.key && replay.arm == arm)
        };
        result.and_then(|result| arm_result(result, arm)).is_some() || replays.iter().any(is_replay)
    };
    let cases = cases.iter().zip(benchmark.object().array("cases").unwrap_or_default());
    let (case, record, arm) = cases
        .flat_map(|(case, record)| ARMS.map(|arm| (case, record, arm)))
        .find(|(case, _, arm)| !is_done(case, *arm))?;
    Some(Replay { benchmark: &benchmark.value, case, probe: record.member("probe"), arm, remaining_ms })
}

fn profile_reference(profile: &Profile) -> Object {
    obj! { "profileId" => &profile.id, "revision" => profile.revision }
}

/// What the case's replay under the active profile showed in the earlier comparison; null when it recorded nothing.
fn current_result(earlier: &Entry<Benchmark>, key: &str) -> Value {
    let mut results = earlier.object().array("results").unwrap_or_default().iter().filter_map(Value::as_object);
    let result = results.find(|result| result.string("key").is_some_and(|held| held == key));
    Value::or_null(result.and_then(|result| result.get("current")))
}

/// Each case's ticket and request times by its key, read once so that both arms render the same request.
async fn case_requests(ctx: &Ctx, store: &dyn StateStore, cases: &[Case]) -> Result<Object> {
    let mut requests = Object::new();
    for case in cases {
        let request = object(&store.require(ctx, Kind::Requests, &case.request_id).await?)?;
        let read = obj! {
            "ticket" => Value::or_null(request.get("ticket")),
            "createdAt" => request.member("createdAt"),
            "updatedAt" => request.member("updatedAt"),
        };
        requests.set(&case.key, read);
    }
    Ok(requests)
}

/// The registered checks and required external CI of the active profile that the candidate drops or changes.
fn weakening(current: &Profile, candidate: &Profile) -> Vec<String> {
    let is_kept = |name: &str, command: &[String]| {
        candidate.checks.iter().any(|check| check.name == name && check.command == command)
    };
    let checks = current.checks.iter().filter(|check| !is_kept(&check.name, &check.command));
    let ci = current.required_ci.iter().filter(|name| !candidate.required_ci.contains(name));
    let checks = checks.map(|check| format!("{REMOVED_CHECK}{}", check.name));
    checks.chain(ci.map(|name| format!("{REMOVED_REQUIRED_CI}{name}"))).collect()
}
