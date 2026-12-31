//! The recorded calls of the comparisons, made again.

use std::sync::{Arc, LazyLock};

use async_trait::async_trait;
use base::Result;
use cstore::{Benchmark, BenchmarkEffect, BenchmarkStatus, Evolution, Run};
use ctx::Ctx;
use jsjson::{Object, Value, obj};
use loop_evolutions::{Benchmarks, ComparisonObserver, StartOptions};
use records::{Entry, required};
use replaytest::{Answer, Case, Fixture, HookCalls, World, replay};
use store::Kind;

use crate::review_rules::with_decision_basis;
use crate::support::{all, save};

/// The recording is that of all the loop's services; it is kept with the records they share.
static CALLS: LazyLock<Fixture> = LazyLock::new(|| {
    Fixture::read(include_bytes!("../../../loop-records/testdata/typescript-factory-loop-services.json.gz"))
});

const OWN: [&str; 5] = ["activationProblems", "advance", "comparisonOf", "record", "start"];

#[tokio::test(flavor = "multi_thread")]
async fn every_call_answers_and_writes_as_recorded() {
    let is_own = |case: &Case| OWN.contains(&case.call.as_str());
    let differences = replay(&CALLS, is_own, with_decision_basis, call).await;
    assert!(differences.is_empty(), "{} differences:\n{}", differences.len(), differences.join("\n"));
}

/// Notes the comparisons that ended.
struct Ended(HookCalls);

#[async_trait]
impl ComparisonObserver for Ended {
    async fn comparison_ended(&self, _: &Ctx, benchmark: &Benchmark) -> Result<()> {
        self.0.note("onFinished", &benchmark.id);
        Ok(())
    }
}

/// Makes one recorded call on the comparisons.
async fn call(case: &Case, world: &World) -> Result<Answer> {
    let World { ctx, store, context, .. } = world;
    let ended: Arc<dyn ComparisonObserver> = Arc::new(Ended(world.hooks.clone()));
    let benchmarks = Benchmarks::new(context.clone());
    benchmarks.observe(Arc::downgrade(&ended));
    let args = &case.args;
    let evolution_id = &args.text("evolutionId");
    let answer = match case.call.as_str() {
        "start" => {
            let options = args.member("options");
            let reuse = options.member("reuse").as_js().map(|id| id.to_string());
            let options =
                StartOptions { reuse: reuse.as_deref(), remaining_ms: options.member("remainingMs").as_number() };
            let project_id = &args.text("projectId");
            benchmarks.start(ctx, &case.actor_id(), project_id, evolution_id, options).await?.raw().into()
        }
        "advance" => {
            advance(&benchmarks, case, ctx).await?;
            Value::Null
        }
        "record" => {
            let run: Run = jsjson::from_value(args.member("run").clone())?;
            benchmarks.record(ctx, &run).await?;
            Value::Null
        }
        "comparisonOf" => match benchmarks.comparison_of(ctx, evolution_id).await? {
            Some(benchmark) => required::<Benchmark>(ctx, &**store, &benchmark.id).await?.raw().into(),
            None => Value::Null,
        },
        "activationProblems" => {
            let acknowledged = args.bool("acknowledged").unwrap_or_default();
            benchmarks.activation_problems(ctx, evolution_id, acknowledged).await?.into()
        }
        call => panic!("an unknown call {call}"),
    };
    Ok(Answer::Given(answer))
}

async fn advance(benchmarks: &Benchmarks, case: &Case, ctx: &Ctx) -> Result<()> {
    let project_id = case.args.string("projectId").map(|id| id.to_string());
    benchmarks.advance(ctx, project_id.as_deref()).await
}

/// An advance that did nothing but queue the first replay of a comparison.
fn queueing_advance() -> &'static Case {
    let runs = |state| CALLS.records(state).of(Kind::Runs).count();
    let queues_one = |case: &&Case| {
        let is_plain = case.call == "advance" && case.failure.is_none() && case.hooks.is_empty();
        is_plain && runs(case.after) == runs(case.before) + 1
    };
    CALLS.cases.iter().find(queues_one).expect("an advance that queued a replay")
}

/// The dispatcher's pass and the worker that ended a replay may advance a comparison at the same time.
#[tokio::test(flavor = "multi_thread")]
async fn two_advances_at_once_queue_one_replay() {
    let case = queueing_advance();
    let Some(world) = World::start(&CALLS, case, with_decision_basis).await else { return };
    let benchmarks = [Benchmarks::new(world.context.clone()), Benchmarks::new(world.context.clone())];
    let (one, other) =
        tokio::join!(advance(&benchmarks[0], case, &world.ctx), advance(&benchmarks[1], case, &world.ctx));
    one.and(other).expect("both advances");
    let kinds = [Kind::Runs, Kind::Benchmarks];
    let differences = world.records(&kinds).await.differences(&CALLS.records(case.after), &kinds);
    assert!(differences.is_empty(), "{}", differences.join("\n"));
}

fn results(benchmark: &Entry<Benchmark>) -> &[Value] {
    benchmark.object().array("results").expect("the results")
}

/// The judged comparison of two cases, of which the first passed only under the candidate and the second only under the
/// active profile. The replays under the active profile and under the candidate reported these models. None skips the
/// test.
async fn judged([current, candidate]: [&str; 2]) -> Option<Entry<Benchmark>> {
    let case = queueing_advance();
    let world = World::start(&CALLS, case, with_decision_basis).await?;
    let is_replay = |run: &Object| !run.member("benchmark").is_null();
    let replay = CALLS.records(case.after).objects(Kind::Runs).into_iter().find(is_replay).expect("the replay");
    let benchmarks = all::<Benchmark>(&world).await;
    let [benchmark] = &benchmarks[..] else { panic!("one comparison") };
    let [repaired, broken] = &benchmark.value.cases[..] else { panic!("two cases") };
    let arms = [
        (repaired, "current", current, "failed"),
        (repaired, "candidate", candidate, "passed"),
        (broken, "current", current, "passed"),
        (broken, "candidate", candidate, "failed"),
    ];
    let mut record = benchmark.object().clone();
    for (case, arm, model, status) in arms {
        let id = &format!("{arm} of {}", case.key);
        let of_case = obj! { "id" => &benchmark.value.id, "caseKey" => &case.key, "arm" => arm };
        let replay = replay.clone().with("id", id).with("revision", 0).with("benchmark", of_case);
        save(&world, Kind::Runs, &replay.with("status", "completed").with("model", model)).await;
        let shown =
            obj! { "status" => status, "runId" => id, "rounds" => 1, "activeMs" => 5, "tokens" => Value::Null };
        let results = record.get_mut("results").and_then(Value::as_array_mut).expect("the results");
        let of_case = results.iter_mut().find(|result| *result.member("key") == Value::from(&case.key));
        of_case.and_then(Value::as_object_mut).expect("the case").set(arm, shown);
    }
    save(&world, Kind::Benchmarks, &record).await;

    advance(&Benchmarks::new(world.context.clone()), case, &world.ctx).await.expect("an advance");
    Some(required::<Benchmark>(&world.ctx, &*world.store, &benchmark.value.id).await.expect("the comparison"))
}

#[tokio::test]
async fn a_comparison_whose_replays_all_ended_names_what_was_repaired_and_what_broke() {
    let Some(benchmark) = judged(["a model", "a model"]).await else { return };
    let Benchmark { cases, status, reason, regressions, improved, effect, .. } = &benchmark.value;
    assert_eq!((*status, *effect), (BenchmarkStatus::Completed, Some(BenchmarkEffect::Confirmed)));
    assert_eq!(*reason, None);
    assert_eq!((&improved[..], &regressions[..]), (&[cases[0].key.clone()][..], &[cases[1].key.clone()][..]));
}

#[tokio::test]
async fn cases_replayed_with_two_models_count_neither_as_an_effect_nor_as_a_regression() {
    let Some(benchmark) = judged(["a model", "another model"]).await else { return };
    let arms = results(&benchmark).iter().flat_map(|result| [result.member("current"), result.member("candidate")]);
    assert!(arms.map(|arm| arm.member("status")).all(|status| *status == Value::from("unknown")));
    let Benchmark { status, reason, regressions, improved, effect, .. } = &benchmark.value;
    assert_eq!((*status, *effect), (BenchmarkStatus::Incomplete, Some(BenchmarkEffect::Unconfirmed)));
    assert_eq!(reason.as_deref(), Some("두 쪽 재실행의 모델·도구 버전이 다른 사례가 있어 그 사례는 미확인입니다."));
    assert!(improved.is_empty() && regressions.is_empty());
}

/// A rebuilt candidate is compared anew. What the active profile showed stands for it only when the earlier comparison
/// replayed the same cases.
#[tokio::test]
async fn a_comparison_is_started_once_and_a_rebuild_replays_only_the_candidate() {
    let comparisons = |state| CALLS.records(state).of(Kind::Benchmarks).count();
    let starts_one = |case: &&Case| case.call == "start" && comparisons(case.after) == comparisons(case.before) + 1;
    let case = CALLS.cases.iter().find(starts_one).expect("a started comparison");
    let Some(world) = World::start(&CALLS, case, with_decision_basis).await else { return };
    let (ctx, store) = (&world.ctx, &*world.store);
    let benchmarks = Benchmarks::new(world.context.clone());
    let (actor_id, project_id) = (&case.actor_id(), &case.args.text("projectId"));
    let evolution_id = &case.args.text("evolutionId");
    let start = async |reuse: Option<&str>| {
        let options = StartOptions { reuse, remaining_ms: None };
        benchmarks.start(ctx, actor_id, project_id, evolution_id, options).await.expect("a comparison")
    };
    let first = start(None).await;
    assert_eq!(start(None).await.raw(), first.raw());
    let audits = world.audits().await;
    assert_eq!(audits.iter().filter(|entry| entry.contains(" benchmark.started ")).count(), 1, "started once");

    let shown = &obj! {
        "status" => "passed",
        "runId" => "an earlier replay",
        "rounds" => 1,
        "activeMs" => 5,
        "tokens" => Value::Null,
    };
    let mut earlier = first.object().clone();
    for result in earlier.get_mut("results").and_then(Value::as_array_mut).expect("the results") {
        result.as_object_mut().expect("a result").set("current", shown);
    }
    save(&world, Kind::Benchmarks, &earlier).await;
    let rebuild = async |digest: &str| {
        let bundle = required::<Evolution>(ctx, store, evolution_id).await.expect("the bundle");
        let mut record = bundle.object().clone();
        for target in record.get_mut("targets").and_then(Value::as_array_mut).expect("the targets") {
            target.as_object_mut().expect("a target").set("digest", digest);
        }
        save(&world, Kind::Evolutions, &record).await;
        start(Some(&first.value.id)).await
    };
    let rebuilt = rebuild("rebuilt").await;
    assert_ne!(rebuilt.value.id, first.value.id);
    for result in results(&rebuilt) {
        assert_eq!((result.member("current"), result.member("candidate")), (&shown.into(), &Value::Null));
    }

    let earlier = required::<Benchmark>(ctx, store, &first.value.id).await.expect("the comparison");
    save(&world, Kind::Benchmarks, &earlier.object().clone().with("casesDigest", "of other cases")).await;
    let rebuilt = rebuild("rebuilt again").await;
    assert!(results(&rebuilt).iter().all(|result| result.member("current").is_null()));
}
