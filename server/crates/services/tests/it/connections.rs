//! What each feature leaves to the composition reaches the feature that acts on it.

use std::any::Any;
use std::collections::BTreeMap;
use std::sync::{Arc, Weak};

use base::Result;
use cruntime::ModelCall;
use cstore::{
    Benchmark, BenchmarkCase, BenchmarkCurrent, BenchmarkResult, BenchmarkStatus, ControlAction, ControlJob,
    ControlJobState, Document, EvaluationCase, EventReceipt, Pull, Run, RunBenchmark, RunBenchmarkArm,
    RunImprovement, RunKind, RunPullTask, RunStatus, User, WorkRequest,
};
use delivery::DeliveryObserver;
use domain::{Code, code_of};
use jsjson::{Object, Value, obj};
use observability_domain::validation_trace_id;
use ports::{ModelCallRound, StepOutcome};
use records::Entry;
use replaytest::ports::sorted_json;
use rules::telemetry::{run_root_span_id, run_trace_id};
use runs::{Collecting, ExecutionEnd, RunFollower};
use serde::Serialize;
use store::Kind;
use telemetry::Attributes;

use crate::recording::RECORDING;
use crate::world::World;

/// The conductor that this test's runs name.
const CONDUCTOR: &str = "conductor";

const MERGED: &str = "milo.pulls.merged";
const FINISHED: &str = "milo.runs.finished";

/// How long a step may follow its work, in milliseconds. No test's step runs any.
const SLICE_MS: i64 = 1_000;

fn code<T>(ended: Result<T>) -> Option<Code> {
    ended.err().map(|error| code_of(&error))
}

/// Fails unless both records have the same JSON, or nothing, at each key.
fn assert_same(got: &Object, recorded: &Object, keys: &[&str]) {
    let json = |record: &Object, key: &str| record.get(key).map(Value::to_json);
    for key in keys {
        assert_eq!(json(got, key), json(recorded, key), "{key}");
    }
}

/// A number's attributes as the recording has them.
fn texts(attributes: &Attributes) -> BTreeMap<String, String> {
    attributes.iter().map(|(key, value)| ((*key).to_owned(), value.clone())).collect()
}

/// Fails unless both pull requests show the same remote state. The order of its members is the provider's.
fn assert_same_remote(got: &Object, recorded: &Object) {
    assert_eq!(sorted_json(got.member("remote")), sorted_json(recorded.member("remote")));
}

/// The one record of the kind that the step left.
fn only_after<T: Document>(step: &str) -> Object {
    let mut records = RECORDING.after(step).objects(Kind::of::<T>());
    assert_eq!(records.len(), 1, "{} after the {step}", T::NAME);
    records.pop().expect("a record")
}

async fn only<T: Document>(world: &World) -> Entry<T> {
    let mut records = world.all().await;
    assert_eq!(records.len(), 1, "{}", T::NAME);
    records.pop().expect("a record")
}

/// Each feature holds its observer weakly: the runs, delivery and review automation the followers, the benchmarks the
/// improvements, and the context the factory telemetry. The runs execute pull request tasks through review automation's
/// executor.
#[tokio::test]
async fn every_observer_is_connected() {
    let Some(world) = World::start("publish").await else { return };
    let services = &world.services;
    assert_eq!(Arc::weak_count(&services.followers), 3);
    assert_eq!(Arc::weak_count(&services.improvements), 1);
    assert_eq!(Arc::weak_count(&services.factory_telemetry), 1);
    assert_eq!(Arc::strong_count(&services.automation.pull_tasks), 2);
}

/// No feature keeps another alive in a circle.
#[tokio::test]
async fn dropped_services_are_freed() {
    let Some(world) = World::start("publish").await else { return };
    let World { services, .. } = world;
    let context = services.context.clone();
    let features: Vec<Weak<dyn Any + Send + Sync>> = vec![
        Arc::downgrade(&(services.followers.clone() as _)),
        Arc::downgrade(&(services.runs.clone() as _)),
        Arc::downgrade(&(services.delivery.clone() as _)),
        Arc::downgrade(&(services.landing.clone() as _)),
        Arc::downgrade(&(services.automation.clone() as _)),
        Arc::downgrade(&(services.evolutions.clone() as _)),
        Arc::downgrade(&(services.improvements.clone() as _)),
        Arc::downgrade(&(services.benchmarks.clone() as _)),
        Arc::downgrade(&(services.intake.clone() as _)),
        Arc::downgrade(&(services.ticket_reconciliation.clone() as _)),
        Arc::downgrade(&(services.factory_telemetry.clone() as _)),
        Arc::downgrade(&(services.control_loop.clone() as _)),
    ];
    assert!(features.iter().all(|feature| feature.strong_count() > 0));
    drop(services);
    let kept: Vec<usize> = features.iter().map(Weak::strong_count).collect();
    assert_eq!(kept, vec![0; features.len()]);
    assert_eq!(Arc::strong_count(&context), 1, "a feature still holds the context");
}

/// It becomes the pull request it was recorded as, with one write to the provider.
#[tokio::test]
async fn an_ended_change_run_is_published() {
    let Some(world) = World::start("publish").await else { return };
    let run_id = RECORDING.id("change");
    world.conduct(run_id).await;
    let outcome = world.advance(run_id).await;
    assert_eq!(outcome, StepOutcome::End);
    assert_eq!(world.source().differences(), Vec::<String>::new());

    let (pull, recorded) = (only::<Pull>(&world).await, only_after::<Pull>("publish"));
    assert_same(pull.object(), &recorded, &["projectId", "runId", "requestId", "publishedHeadSha", "mergeState"]);
    assert_same_remote(pull.object(), &recorded);
    let run = world.stored::<Run>(run_id).await;
    assert_same(run.object(), &RECORDING.after("publish").object(Kind::Runs, run_id), &["status", "stage"]);
    assert_eq!(run.value.result_id.as_ref(), Some(&pull.value.id));
}

/// The factory loop presents it. It never becomes the pull request of a change run.
#[tokio::test]
async fn an_ended_improvement_run_is_presented_and_not_published() {
    let Some(world) = World::start("publish").await else { return };
    let mut run = world.run("change").await;
    run.improvement = Some(RunImprovement::default());
    world.services.followers.change_ended(&world.recorded.ctx, &run).await.expect("a presented run");
    assert_eq!(world.source().made(), 0);
    assert!(world.all::<Pull>().await.is_empty());
}

/// The performer's account is read again at the end of the run.
#[tokio::test]
async fn an_ended_change_run_of_a_disabled_performer_is_not_published() {
    let Some(world) = World::start("publish").await else { return };
    let run = world.run("change").await;
    world.edit::<User>(&run.actor_id, |user| user.with("enabled", false)).await;
    let ended = world.services.followers.change_ended(&world.recorded.ctx, &run).await;
    assert_eq!(code(ended), Some(Code::Unauthenticated));
    assert_eq!(world.source().made(), 0);
}

/// Reads the pull request again from the provider, which merged it.
async fn read_merge(world: &World) {
    let [project_id, pull_id] = ["project", "pull"].map(|name| RECORDING.id(name));
    let delivery = &world.services.delivery;
    let read = delivery.refresh(&world.recorded.ctx, &world.operator().await, project_id, pull_id).await;
    read.expect("the merged pull request");
}

/// A person merged it at the provider: the factory telemetry counts it, review automation records who merged it, and its
/// executed scenario is kept as an evaluation case.
#[tokio::test]
async fn a_merge_reaches_the_telemetry_the_merge_record_and_the_evaluation_cases() {
    let Some(world) = World::start("merge").await else { return };
    read_merge(&world).await;
    let pull = world.stored::<Pull>(RECORDING.id("pull")).await;
    let (pull, recorded) = (pull.object(), only_after::<Pull>("merge"));
    assert_same(pull, &recorded, &["mergeState", "mergeReasons", "mergedBy"]);
    assert_same_remote(pull, &recorded);
    assert_eq!(pull.member("mergedBy").member("by"), &Value::from("person"));

    let (case, recorded) = (only::<EvaluationCase>(&world).await, only_after::<EvaluationCase>("merge"));
    let keys =
        ["id", "projectId", "status", "requestId", "runId", "pullId", "sourceSha", "scenario", "probe", "receipt"];
    assert_same(case.object(), &recorded, &keys);

    let (merged, recorded) = (world.exported.points(MERGED), RECORDING.points("merge", MERGED));
    assert_eq!((merged.len(), recorded.len()), (1, 1));
    assert_eq!((texts(&merged[0].attributes), merged[0].value), (recorded[0].attributes.clone(), 1.0));
}

/// It was counted when it was first recorded, and its evaluation case is kept once.
#[tokio::test]
async fn a_merge_that_is_read_again_is_not_counted_again() {
    let Some(world) = World::start("again").await else { return };
    let pull_id = RECORDING.id("pull");
    let before = world.stored::<Pull>(pull_id).await;
    read_merge(&world).await;
    assert_eq!(world.exported.points(MERGED), []);
    only::<EvaluationCase>(&world).await;
    assert_same(world.stored::<Pull>(pull_id).await.object(), before.object(), &["mergeState", "mergedBy"]);
}

/// The removal is the newest word on the ticket, so its work is held at once, as when a read no longer finds the ticket.
#[tokio::test]
async fn a_removed_ticket_holds_its_work() {
    let Some(world) = World::start("removal").await else { return };
    let intake = &world.services.intake;
    let received = intake.receive(&world.recorded.ctx, RECORDING.id("connection"), &RECORDING.removed).await;
    received.expect("the taken event");
    let (after, ticket) = (RECORDING.after("removal"), RECORDING.id("ticket"));
    let request = world.stored::<WorkRequest>(ticket).await;
    let (request, recorded) = (request.object(), after.object(Kind::Requests, ticket));
    let reason = |request: &Object| request.member("hold").member("reason").clone();
    assert!(reason(&recorded).truthy());
    assert_eq!(reason(request), reason(&recorded));
    assert_same(request, &recorded, &["state"]);
    assert_eq!(world.all::<EventReceipt>().await.len(), after.objects(Kind::EventReceipts).len());
    let queued = RECORDING.id("queued");
    let run = world.stored::<Run>(queued).await;
    assert_same(run.object(), &after.object(Kind::Runs, queued), &["status", "cancelRequested"]);
}

impl World {
    /// The run of the recorded steps with this name.
    async fn run(&self, name: &str) -> Run {
        self.stored(RECORDING.id(name)).await.value
    }

    /// Gives the run its confirmed conductor.
    async fn conduct(&self, run_id: &str) {
        let conductor = obj! { "id" => CONDUCTOR, "since" => 1, "confirmed" => true, "step" => Value::Null };
        self.edit::<Run>(run_id, |run| run.with("conductor", conductor)).await;
    }

    /// Runs the next step of the run's conductor.
    async fn advance(&self, run_id: &str) -> StepOutcome {
        self.services.runs.advance(&self.recorded.ctx, run_id, CONDUCTOR, SLICE_MS).await.expect("the step")
    }

    /// The queued run, which waits for a retry that is due. Its ticket shows as at a tracker that reports what it is like.
    async fn retrying(&self) -> Run {
        let now = RECORDING.step("removal").now;
        let ticket = obj! {
            "identifier" => "#42", "state" => "open", "labels" => Vec::<Value>::new(), "priority" => Value::Null,
            "createdAt" => Value::Null, "observedAt" => now,
        };
        self.edit::<WorkRequest>(RECORDING.id("ticket"), |request| request.with("ticket", ticket)).await;
        let run_id = RECORDING.id("queued");
        self.conduct(run_id).await;
        let retry = obj! { "dueAt" => now, "failures" => 1 };
        self.edit(run_id, |run| run.with("stage", "retry_waiting").with("retry", retry)).await
    }
}

/// The retry of work whose ticket cannot be read waits for its next attempt; after a read that succeeds it may start.
#[tokio::test]
async fn a_retry_reads_its_ticket_first() {
    let Some(world) = World::start("removal").await else { return };
    let run = world.retrying().await;
    let may_start = world.services.followers.before_retry(&world.recorded.ctx, &run).await;
    assert!(may_start.expect("a read ticket"));
    assert_eq!(world.trackers.reads(), [["42"]]);

    let Some(world) = World::start("removal").await else { return };
    let run = world.retrying().await;
    world.trackers.fail();
    let outcome = world.advance(&run.id).await;
    assert!(matches!(outcome, StepOutcome::Wait { .. }), "{outcome:?}");
    assert_eq!(world.trackers.reads(), [["42"]]);
    assert_eq!(world.run("queued").await.status, RunStatus::Queued);
}

/// Queued work ends without an execution when it is cancelled, and is counted once.
#[tokio::test]
async fn a_cancelled_run_is_counted() {
    let Some(world) = World::start("cancel").await else { return };
    let run = world.run("queued").await;
    let runs = &world.services.runs;
    let [actor_id, project_id] = ["actor", "project"].map(|name| RECORDING.id(name));
    let cancelled = runs.cancel(&world.recorded.ctx, actor_id, project_id, &run.id, run.revision).await;
    cancelled.expect("the cancelled run");
    let (finished, recorded) = (world.exported.points(FINISHED), RECORDING.points("cancel", FINISHED));
    assert_eq!((finished.len(), recorded.len()), (1, 1));
    assert_eq!(texts(&finished[0].attributes), recorded[0].attributes);
    assert_eq!(finished[0].value, recorded[0].value);
}

/// A run that waited for its publication ends with the write that records it. It is counted once and its trace gets its root
/// alone, since no execution stopped there; one that stops is a segment under that root.
#[tokio::test]
async fn a_run_ended_by_its_publication_is_counted_without_an_execution() {
    let Some(world) = World::start("merge").await else { return };
    let run_id = RECORDING.id("change");
    let run = world.stored::<Run>(run_id).await;
    let followers = &world.services.followers;
    followers.run_ended(&run);
    let finished = world.exported.points(FINISHED);
    let of_run =
        [("milo.outcome", "completed"), ("milo.project.id", RECORDING.id("project")), ("milo.run.kind", "change")];
    assert_eq!(finished.len(), 1);
    assert_eq!(
        texts(&finished[0].attributes),
        of_run.map(|(key, value)| (key.to_owned(), value.to_owned())).into()
    );
    let root = run_root_span_id(run_id);
    let spans = world.exported.spans();
    assert_eq!(spans.len(), 1);
    assert_eq!((&*spans[0].name, &spans[0].span_id, &spans[0].parent_span_id), ("milo.run", &root, &None));

    let started = Some((RECORDING.step("merge").now - 1_000) as f64);
    let stop = ExecutionEnd { started, earlier_rounds: 0.0, ended: true, first_end: false };
    followers.execution_ended(&run.value, stop);
    let spans = world.exported.spans();
    assert_eq!(spans.len(), 2);
    assert_eq!((&*spans[1].name, &spans[1].trace_id), ("milo.run.change", &run_trace_id(run_id)));
    assert_eq!(spans[1].parent_span_id, Some(root));
}

/// The rounds the runs collected reach the agent traces: a run's in the run's own trace, and the review of no run through
/// review automation, which finds the rubric validation it belongs to, in that validation's.
#[tokio::test]
async fn collected_rounds_reach_the_agent_traces() {
    let Some(world) = World::start("merge").await else { return };
    let now = RECORDING.step("merge").now;
    let project_id = RECORDING.id("project");
    let job = obj! {
        "id" => "job", "projectId" => project_id, "revision" => 0, "createdAt" => 1, "updatedAt" => 1,
        "action" => ControlAction::PolicyValidate.as_str(), "actorId" => RECORDING.id("actor"),
        "targetId" => "policy", "expectedRevision" => 2, "exampleIds" => vec![Value::from("example")],
        "state" => ControlJobState::Running.as_str(), "startedAt" => 1, "completedAt" => Value::Null,
        "error" => Value::Null, "result" => Value::Null,
        "progress" => obj! {
            "consumed" => vec![Value::from("review")], "rows" => Vec::<Value>::new(), "since" => Value::Null,
            "used" => Value::Null, "workId" => Value::Null,
        },
    };
    world.put::<ControlJob>(job, 0.0).await;

    let call =
        ModelCall { model: "model".to_owned(), duration_ms: 5, started_at: now - 10, ..ModelCall::default() };
    let round = |work_id: &str| ModelCallRound {
        work_id: work_id.to_owned(),
        model: None,
        calls: vec![call.clone()],
        interrupted: false,
    };
    let (run_id, collected) = (RECORDING.id("change"), Collecting::default());
    let report = collected.reporter();
    for (work_id, run_id, trace_id) in [
        ("work", Some(run_id), run_trace_id(run_id)),
        ("review", None, validation_trace_id("policy", 2.0, &["example".to_owned()])),
    ] {
        let before = world.exported.agent_spans().len();
        report(round(work_id), run_id);
        world.services.runs.trace_collected(&world.recorded.ctx, &collected).await;
        let traced = world.exported.agent_spans().split_off(before);
        assert!(!traced.is_empty(), "no trace of the {work_id}");
        assert!(traced.iter().all(|span| span.trace_id == trace_id), "{work_id}: {traced:?}");
    }
}

/// Only an improvement request that evaluates its build is evaluated: the factory loop refuses a change run, which stays
/// as it is, and knows no other.
#[tokio::test]
async fn an_evaluation_is_the_factory_loops() {
    let Some(world) = World::start("merge").await else { return };
    let (ctx, followers, run_id) = (&world.recorded.ctx, &world.services.followers, RECORDING.id("change"));
    let before = world.stored::<Run>(run_id).await;
    assert_eq!(code(followers.evaluate_improvement(ctx, run_id).await), Some(Code::InvalidInput));
    assert_eq!(world.stored::<Run>(run_id).await.raw(), before.raw());
    assert_eq!(code(followers.evaluate_improvement(ctx, "missing").await), Some(Code::NotFound));
}

/// An ended replay is recorded in its comparison, which then goes on; one that spent its allowance ends, and the improvement
/// request that waited for it is decided. Nothing was built, so nothing is published.
#[tokio::test]
async fn an_ended_replay_continues_its_comparison_and_the_improvement_that_waits() {
    let Some(world) = World::start("again").await else { return };
    let change = world.stored::<Run>(RECORDING.id("change")).await;
    let kept = only::<EvaluationCase>(&world).await.value;
    let profile = &change.value.profile;
    let benchmark = Benchmark {
        id: "comparison".to_owned(),
        project_id: change.value.project_id.clone(),
        evolution_id: "bundle".to_owned(),
        started_by: RECORDING.id("actor").to_owned(),
        current: BenchmarkCurrent { profile_id: profile.id.clone(), revision: profile.revision },
        cases: vec![BenchmarkCase {
            key: "case".to_owned(),
            evaluation_case_id: Some(kept.id),
            request_id: kept.request_id,
            run_id: kept.run_id,
            source_sha: kept.source_sha,
            probe: kept.probe,
            ..BenchmarkCase::new(kept.scenario)
        }],
        results: vec![BenchmarkResult { key: "case".to_owned(), ..BenchmarkResult::default() }],
        ..Benchmark::new(BenchmarkStatus::Running)
    };
    world.put::<Benchmark>(object(&benchmark), 0.0).await;
    let improvement = RunImprovement {
        benchmark_id: Some(benchmark.id.clone()),
        compared_round: Some(change.value.rounds),
        ..RunImprovement::default()
    };
    let waiting = change
        .object()
        .clone()
        .with("id", "batch")
        .with("logicalKey", "batch")
        .with("changes", Vec::<Value>::new())
        .with("improvement", object(&improvement))
        .with("status", RunStatus::AwaitingExternal.as_str())
        .with("stage", "benchmark");
    world.put::<Run>(waiting, 0.0).await;

    let mut replay = change.value;
    let arm = RunBenchmarkArm::Candidate;
    replay.benchmark = Some(RunBenchmark { arm, case_key: "case".to_owned(), id: benchmark.id.clone() });
    world.services.followers.benchmark_ended(&world.recorded.ctx, &replay).await.expect("a continued comparison");
    let ended = world.stored::<Benchmark>(&benchmark.id).await.value;
    let recorded = ended.results[0].candidate.as_ref().expect("the recorded replay");
    assert_eq!((ended.status, recorded.run_id.as_ref()), (BenchmarkStatus::Incomplete, Some(&replay.id)));
    let decided = world.stored::<Run>("batch").await.value;
    assert_eq!(decided.status, RunStatus::Failed);
    let evaluations = decided.improvement.and_then(|improvement| improvement.evaluations).unwrap_or_default();
    assert_eq!(evaluations.len(), 1);
}

fn object(value: &impl Serialize) -> Object {
    jsjson::to_value(value).expect("JSON").as_object().expect("an object").clone()
}

/// A completed re-check of an open pull request becomes the development result of its head.
#[tokio::test]
async fn an_ended_pull_request_check_is_recorded() {
    let Some(world) = World::start("merge").await else { return };
    let pull = world.stored::<Pull>(RECORDING.id("pull")).await.value;
    assert!(pull.development_passed);
    let mut check = world.run("change").await;
    check.kind = RunKind::PullCheck;
    check.checks.clear();
    check.pull_task = Some(RunPullTask {
        pull_id: pull.id.clone(),
        head_sha: pull.remote.head_sha.clone(),
        ..RunPullTask::default()
    });
    world.services.followers.pull_task_ended(&world.recorded.ctx, &check).await.expect("a recorded check");
    let checked = world.stored::<Pull>(&pull.id).await.value;
    assert_eq!((checked.tested_head_sha, checked.development_passed), (Some(pull.remote.head_sha), false));
}

/// Delivery gives up the tier label of an earlier diff, which review automation takes off at the provider.
#[tokio::test]
async fn a_released_tier_label_is_asked_of_the_provider() {
    let Some(world) = World::start("merge").await else { return };
    let (ctx, pull_id, actor) = (&world.recorded.ctx, RECORDING.id("pull"), world.operator().await);
    world.edit::<Pull>(pull_id, |pull| pull.with("tierLabel", "low")).await;
    let pull = world.stored::<Pull>(pull_id).await;
    let released = world.services.followers.release_tier_label(ctx, &actor, &pull).await;
    released.expect_err("no provider was recorded for it");
    let asked = world.source().differences();
    assert!(asked.contains(&"source: an unrecorded setTierLabel call".to_owned()), "{asked:?}");
}

/// The external checks that failed without a change of the head are counted.
#[tokio::test]
async fn added_flaky_checks_are_counted() {
    let Some(world) = World::start("merge").await else { return };
    let pull = world.stored::<Pull>(RECORDING.id("pull")).await;
    world.services.followers.flaky_ci_added(&pull, 2);
    let counted: Vec<f64> = world.exported.points("milo.ci.flaky").iter().map(|point| point.value).collect();
    assert_eq!(counted, [2.0]);
}
