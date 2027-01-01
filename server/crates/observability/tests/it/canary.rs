//! The factory canary's duty at a scheduled dispatcher pass: the day's request, its judgment, and its cleanup.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::Ordering::SeqCst;

use async_trait::async_trait;
use base::Result;
use cstore::{FrozenDecision, WorkRequest};
use ctx::Ctx;
use futures::future::join_all;
use jsjson::{Object, Value, obj};
use observability::{Canary, Dashboard, FactoryTelemetry};
use observability_domain::{CANARY_BOUND_MS, canary_day, canary_request};
use platform::{Context, Dependencies, membership_id};
use records::Entry;
use replaytest::failure;
use requests::{Approvals, Requests, TicketReviews};
use store::Kind;

use crate::closing_source::ClosingSource;
use crate::support::{Kept, World};

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// The rules of the tickets and approvals features, which making and ending a canary request never asks.
struct NoRules;

#[async_trait]
impl TicketReviews for NoRules {
    fn needs_ticket_review(&self, _: &WorkRequest) -> bool {
        unreachable!("the canary asks no ticket rule")
    }

    async fn passed_ticket_review(&self, _: &Ctx, _: &WorkRequest) -> Result<bool> {
        unreachable!("the canary asks no ticket rule")
    }
}

#[async_trait]
impl Approvals for NoRules {
    async fn approved_decisions(&self, _: &Ctx, _: &str, _: &[String], _: bool) -> Result<Vec<FrozenDecision>> {
        unreachable!("the canary asks no approval rule")
    }

    async fn assert_acyclic_decision(&self, _: &Ctx, _: &str, _: &str, _: &[String]) -> Result<()> {
        unreachable!("the canary asks no approval rule")
    }

    async fn invalidate_dependents(&self, _: &Ctx, _: &str, _: &str, _: Option<&str>) -> Result<()> {
        unreachable!("the canary asks no approval rule")
    }

    async fn request_decisions_ready(&self, _: &Ctx, _: &Entry<WorkRequest>) -> Result<bool> {
        unreachable!("the canary asks no approval rule")
    }
}

/// The canary of an installation with these parts.
fn canary(dependencies: Dependencies) -> Canary {
    let context = Arc::new(Context::new(dependencies).expect("a context"));
    let requests = Requests::new(context.clone(), Arc::new(NoRules), Arc::new(NoRules));
    Canary::new(context, Arc::new(requests))
}

/// The canary of the world's project over its provider.
fn canary_of(world: &World, source: &Arc<ClosingSource>) -> Canary {
    canary(Dependencies {
        source: Some(source.clone()),
        canary_project: Some(world.project_id.clone()),
        ..world.dependencies()
    })
}

/// Makes the world's delivered request a canary of today that must pass within a minute; answers when.
async fn mark_canary(world: &World) -> i64 {
    let deadline = world.time.now() + 60_000;
    let canary = obj! {
        "day" => canary_day(world.time.now()),
        "deadline" => deadline,
        "outcome" => "running",
        "judgedAt" => Value::Null,
        "cleanedAt" => Value::Null,
    };
    world.edit(Kind::Requests, &world.request_id, |request| request.with("canary", canary)).await;
    deadline
}

async fn canary_requests(world: &World) -> Vec<Object> {
    let mut requests = world.listed(Kind::Requests).await;
    requests.retain(|request| request.object("canary").is_some());
    requests
}

/// The request's state, and its canary's outcome, judgment and cleanup.
async fn settled(world: &World, id: &str) -> (String, String, Option<f64>, Option<f64>) {
    let request = world.record(Kind::Requests, id).await;
    let canary = request.object("canary").expect("a canary");
    (request.text("state"), canary.text("outcome"), canary.number("judgedAt"), canary.number("cleanedAt"))
}

fn judged(state: &str, outcome: &str, at: i64, cleaned: Option<i64>) -> (String, String, Option<f64>, Option<f64>) {
    (state.to_owned(), outcome.to_owned(), Some(at as f64), cleaned.map(|at| at as f64))
}

/// Sets the outcome of the required external CI of the world's pull request.
async fn set_ci(world: &World, status: &str) {
    let change = |pull: Object| {
        let remote = pull.object("remote").expect("the remote pull request").clone();
        let Some(Value::Array(checks)) = remote.get("checks") else { panic!("no checks") };
        let check = checks[0].as_object().expect("a check").clone().with("status", status);
        let checks = Value::Array(vec![check.into()]);
        pull.with("remote", remote.with("checks", checks))
    };
    world.edit(Kind::Pulls, &world.pull_id, change).await;
}

#[tokio::test]
async fn a_day_gets_one_canary_request_and_an_installation_without_a_canary_project_none() {
    let Some(world) = World::start().await else { return };
    let ctx = &world.ctx;
    canary(world.dependencies()).due(ctx).await.expect("a pass without a canary project");
    assert_eq!(canary_requests(&world).await, []);

    let source = Arc::<ClosingSource>::default();
    let canary = canary_of(&world, &source);
    // Passes that overlap make one request.
    join_all((0..3).map(|_| canary.due(ctx))).await;
    canary.due(ctx).await.expect("a pass of a day that has its canary");
    let [first] = &canary_requests(&world).await[..] else { panic!("not one canary request") };
    let day = canary_day(world.time.now());
    let text = canary_request(&day);
    assert_eq!((first.text("title"), first.text("body")), (text.title, text.body));
    assert_eq!((first.text("initiatorId"), first.text("state")), ("admin".to_owned(), "received".to_owned()));
    assert_eq!(first.object("source").map(|source| source.text("provider")).as_deref(), Some("direct"));
    assert!(first.get("ticket").is_none_or(Value::is_null));
    let running = obj! {
        "day" => &day,
        "deadline" => world.time.now() + CANARY_BOUND_MS,
        "outcome" => "running",
        "judgedAt" => Value::Null,
        "cleanedAt" => Value::Null,
    };
    assert_eq!(first.object("canary"), Some(&running));

    // The next day has a request of its own; the earlier one, past its deadline without a pull request, failed.
    world.time.set(world.time.now() + DAY_MS);
    canary.due(ctx).await.expect("the next day's pass");
    assert_eq!(canary_requests(&world).await.len(), 2);
    let now = world.time.now();
    assert_eq!(settled(&world, &first.text("id")).await, judged("cancelled", "failed", now, Some(now)));

    // A project that is not active gets none, and the pass says why.
    world.time.set(now + DAY_MS);
    world.edit(Kind::Projects, &world.project_id, |project| project.with("status", "paused")).await;
    assert_eq!(canary.due(ctx).await.as_ref().map_err(failure), Err("not_ready".to_owned()));
    assert_eq!(canary_requests(&world).await.len(), 2);
    assert_eq!(source.asked(), 0, "no pull request was published");
}

#[tokio::test]
async fn a_project_without_an_enabled_administrator_gets_no_canary_request() {
    let Some(world) = World::start().await else { return };
    world.edit(Kind::Users, "admin", |user| user.with("enabled", false)).await;
    let failed = canary_of(&world, &Arc::default()).due(&world.ctx).await;
    assert_eq!(failed.as_ref().map_err(failure), Err("not_ready".to_owned()));
    assert_eq!(canary_requests(&world).await, []);
}

#[tokio::test]
async fn a_canary_project_that_does_not_exist_gets_no_request() {
    let Some(world) = World::start().await else { return };
    let canary = canary(Dependencies { canary_project: Some("nowhere".to_owned()), ..world.dependencies() });
    let before = world.table.everything().await;
    assert_eq!(canary.due(&world.ctx).await.as_ref().map_err(failure), Err("not_ready".to_owned()));
    assert_eq!(world.table.everything().await, before);
}

#[tokio::test]
async fn a_canary_that_passed_is_ended_and_its_pull_request_closed_once() {
    let Some(world) = World::start().await else { return };
    let ctx = &world.ctx;
    mark_canary(&world).await;
    let source = Arc::<ClosingSource>::default();
    source.refuses_next.store(true, SeqCst);
    let canary = canary_of(&world, &source);

    // The provider refuses the first close: the judgment stands, and the cleanup waits for a later pass.
    let passed_at = world.time.now();
    let failed = canary.due(ctx).await;
    assert_eq!(failed.as_ref().map_err(failure), Err("provider_unavailable".to_owned()));
    assert_eq!(settled(&world, &world.request_id).await, judged("cancelled", "passed", passed_at, None));

    // That pass may be after the deadline: the judgment is made once and kept.
    let cleaned_at = passed_at + 90_000;
    world.time.set(cleaned_at);
    canary.due(ctx).await.expect("the pass that cleans up");
    assert_eq!(
        settled(&world, &world.request_id).await,
        judged("cancelled", "passed", passed_at, Some(cleaned_at))
    );
    assert_eq!(source.closed(), ["1"]);

    world.time.set(cleaned_at + 60_000);
    let before = world.table.everything().await;
    canary.due(ctx).await.expect("a pass after the cleanup");
    assert_eq!(world.table.everything().await, before);
    assert_eq!(source.asked(), 2, "the refused close and the one that went through");
    assert_eq!(world.canary_actions().await, ["canary.passed", "canary.ended", "canary.cleaned"]);
}

#[tokio::test]
async fn a_canary_fails_at_its_deadline_and_its_pull_requests_wait_for_its_runs_to_end() {
    let Some(world) = World::start().await else { return };
    let ctx = &world.ctx;
    let deadline = mark_canary(&world).await;
    set_ci(&world, "failed").await;
    let source = Arc::<ClosingSource>::default();
    let canary = canary_of(&world, &source);
    let before = world.table.everything().await;
    world.time.set(deadline - 1);
    canary.due(ctx).await.expect("a pass before the deadline");
    assert_eq!(world.table.everything().await, before, "the canary still runs");

    // Its CI passes only once the deadline came, and one of its runs still works.
    set_ci(&world, "passed").await;
    world.edit(Kind::Runs, &world.run_id, |run| run.with("status", "running")).await;
    world.time.set(deadline);
    canary.due(ctx).await.expect("the pass at the deadline");
    assert_eq!(settled(&world, &world.request_id).await, judged("cancelled", "failed", deadline, None));
    assert_eq!(world.record(Kind::Runs, &world.run_id).await.get("cancelRequested"), Some(&Value::Bool(true)));
    assert_eq!(source.asked(), 0, "a run still stopping may still publish");

    world.edit(Kind::Runs, &world.run_id, |run| run.with("status", "cancelled")).await;
    canary.due(ctx).await.expect("the pass after its last run ended");
    assert_eq!(settled(&world, &world.request_id).await, judged("cancelled", "failed", deadline, Some(deadline)));
    assert_eq!(source.closed(), ["1"]);
    assert_eq!(world.canary_actions().await, ["canary.failed", "canary.ended", "canary.cleaned"]);
}

/// Each pass may find that another one judged the canary, ended its work or cleaned it up meanwhile.
#[tokio::test]
async fn overlapping_passes_record_each_step_of_a_canary_once() {
    let Some(world) = World::start().await else { return };
    mark_canary(&world).await;
    let source = Arc::<ClosingSource>::default();
    let canary = canary_of(&world, &source);
    for settled in join_all((0..3).map(|_| canary.due(&world.ctx))).await {
        settled.expect("an overlapping pass");
    }
    assert_eq!(world.canary_actions().await, ["canary.passed", "canary.ended", "canary.cleaned"]);
}

#[tokio::test]
async fn work_split_from_a_canary_ends_with_it_but_does_not_pass_it() {
    let Some(world) = World::start().await else { return };
    let ctx = &world.ctx;
    // The delivered run belongs to a subtask, and the canary's own work published nothing.
    let part = world.copy(Kind::Requests, &world.request_id, "part-1", |part| {
        part.with("logicalKey", "part-1").with("parentId", world.request_id.as_str())
    });
    part.await;
    let deadline = mark_canary(&world).await;
    world.edit(Kind::Runs, &world.run_id, |run| run.with("requestId", "part-1")).await;
    // A pull request of the subtask that someone merged is left as it is.
    world.copy(Kind::Runs, &world.run_id, "run-2", |run| run.with("logicalKey", "run-2")).await;
    let merged = world.copy(Kind::Pulls, &world.pull_id, "pull-2", |pull| {
        let remote = pull.object("remote").expect("the remote pull request").clone();
        let remote = remote.with("remoteId", "2").with("state", "merged");
        pull.with("remote", remote).with("logicalKey", "pull-2").with("runId", "run-2")
    });
    merged.await;
    let source = Arc::<ClosingSource>::default();
    let canary = canary_of(&world, &source);
    canary.due(ctx).await.expect("a pass before the deadline");
    let request = world.record(Kind::Requests, &world.request_id).await;
    assert_eq!(request.object("canary").map(|canary| canary.text("outcome")).as_deref(), Some("running"));

    world.time.set(deadline);
    canary.due(ctx).await.expect("the pass at the deadline");
    assert_eq!(settled(&world, &world.request_id).await, judged("cancelled", "failed", deadline, Some(deadline)));
    assert_eq!(world.record(Kind::Requests, "part-1").await.text("state"), "cancelled");
    assert_eq!(source.closed(), ["1"]);
}

#[tokio::test]
async fn a_paused_project_gets_no_external_change_until_it_is_active_again() {
    let Some(world) = World::start().await else { return };
    mark_canary(&world).await;
    let source = Arc::<ClosingSource>::default();
    let canary = canary_of(&world, &source);
    world.edit(Kind::Projects, &world.project_id, |project| project.with("status", "paused")).await;
    assert_eq!(canary.due(&world.ctx).await.as_ref().map_err(failure), Err("not_ready".to_owned()));
    let now = world.time.now();
    assert_eq!(settled(&world, &world.request_id).await, judged("cancelled", "passed", now, None));
    assert_eq!(source.closed(), [] as [&str; 0]);

    world.edit(Kind::Projects, &world.project_id, |project| project.with("status", "active")).await;
    canary.due(&world.ctx).await.expect("a pass of the active project");
    assert_eq!(source.closed(), ["1"]);
}

#[tokio::test]
async fn a_canary_that_cannot_be_cleaned_up_does_not_stop_the_days_request() {
    let Some(world) = World::start().await else { return };
    mark_canary(&world).await;
    let request_id = &world.request_id;
    world.time.set(world.time.now() + DAY_MS);
    // An installation without a source provider cannot close the pull request.
    let canary = canary(Dependencies { canary_project: Some(world.project_id.clone()), ..world.dependencies() });
    assert_eq!(canary.due(&world.ctx).await.as_ref().map_err(failure), Err("not_ready".to_owned()));
    assert_eq!(settled(&world, request_id).await, judged("cancelled", "failed", world.time.now(), None));
    let days: Vec<String> = canary_requests(&world).await.iter().map(day_of).collect();
    assert!(days.contains(&canary_day(world.time.now())), "{days:?}");
}

fn day_of(request: &Object) -> String {
    request.object("canary").expect("a canary").text("day")
}

/// What the project's dashboard shows, and its gauges by their name.
async fn measures(world: &World, project_id: &str) -> (Object, BTreeMap<String, f64>) {
    let telemetry = Arc::<Kept>::default();
    let dependencies = Dependencies { telemetry: telemetry.clone(), ..world.dependencies() };
    let context = Arc::new(Context::new(dependencies).expect("a context"));
    FactoryTelemetry::new(context.clone()).snapshot(&world.ctx).await.expect("the gauges");
    let points = telemetry.batches().into_iter().flat_map(|batch| batch.points);
    let own = points.filter(|point| point.attributes["milo.project.id"] == project_id);
    let gauges = own.map(|point| (point.name, point.value)).collect();
    let shown = Dashboard::new(context).view(&world.ctx, "admin", project_id).await.expect("the dashboard");
    (shown, gauges)
}

#[tokio::test]
async fn the_work_of_a_canary_project_enters_its_own_measures_and_no_other_projects() {
    let Some(world) = World::start().await else { return };
    let (people, ctx) = (&*world.project_id, &world.ctx);
    world.copy(Kind::Projects, people, "canaries", |project| project.with("projectId", "canaries")).await;
    let members = (membership_id(people, "admin"), membership_id("canaries", "admin"));
    world.copy(Kind::Memberships, &members.0, &members.1, |member| member.with("projectId", "canaries")).await;
    let before = measures(&world, people).await;

    let canary = canary(Dependencies { canary_project: Some("canaries".to_owned()), ..world.dependencies() });
    canary.due(ctx).await.expect("the day's canary");
    let [request] = &canary_requests(&world).await[..] else { panic!("not one canary request") };
    assert_eq!(request.text("projectId"), "canaries");
    // It ended a moment ago, while its second run still works.
    let (id, ended_at) = (&request.text("id"), world.time.now() - 1);
    let end = |request: Object| request.with("state", "cancelled").with("updatedAt", ended_at);
    world.edit(Kind::Requests, id, end).await;
    for (run_id, status) in [("canary-run-1", "completed"), ("canary-run-2", "running")] {
        let run = world.copy(Kind::Runs, &world.run_id, run_id, |run| {
            let run = run.with("projectId", "canaries").with("requestId", id);
            run.with("logicalKey", run_id).with("status", status)
        });
        run.await;
    }

    let (shown, gauges) = measures(&world, "canaries").await;
    let product = |shown: &Object| shown.object("tension").and_then(|tension| tension.object("product")).cloned();
    assert_eq!(product(&shown).and_then(|measure| measure.number("ended")), Some(1.0));
    assert_eq!((gauges["milo.factory.in_flight"], gauges["milo.factory.awaiting_human"]), (1.0, 0.0));
    assert_eq!(measures(&world, people).await, before);
}
