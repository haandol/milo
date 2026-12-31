//! What a run costs once it ended: the amount its record keeps and the line of the operational log.

use base::Error;
use cstore::{Decision, Run, RunStatus, WorkRequest};
use jsjson::{Object, Value, obj};
use rules::run_cost::Prices;
use store::{Kind, atomic};

use crate::recording::RECORDING;
use crate::world::World;

const FIRST: Prices = Prices {
    input_per_million: Some(2.0),
    cached_input_per_million: Some(0.5),
    output_per_million: Some(8.0),
    runtime_per_hour: Some(0.36),
};

const DOUBLED: Prices = Prices {
    input_per_million: Some(4.0),
    cached_input_per_million: Some(1.0),
    output_per_million: Some(16.0),
    runtime_per_hour: Some(0.72),
};

impl World {
    /// The queued run of the recorded cancellation with the tokens and the active time of earlier rounds, in an
    /// installation with these prices; None skips the test.
    async fn queued(prices: Prices) -> Option<(World, Run)> {
        let world = World::priced("cancel", prices).await?;
        let usage = obj! { "inputTokens" => 1_000_000, "outputTokens" => 100_000, "cachedInputTokens" => 400_000 };
        let change = |run: Object| run.with("usage", usage).with("activeMs", 1_800_000);
        let run = world.edit::<Run>(RECORDING.id("queued"), change).await;
        Some((world, run))
    }

    /// Cancels the queued run, which ends it, and returns it.
    async fn cancelled(&self) -> Run {
        let run = self.stored::<Run>(RECORDING.id("queued")).await.value;
        let [actor_id, project_id] = ["actor", "project"].map(|name| RECORDING.id(name));
        let runs = &self.services.runs;
        let cancelled = runs.cancel(&self.recorded.ctx, actor_id, project_id, &run.id, run.revision).await;
        cancelled.expect("the cancelled run");
        self.stored(&run.id).await.value
    }

    fn cost_lines(&self) -> Vec<Object> {
        self.logged("run.cost")
    }

    /// The one cost line of a run that ended once.
    fn cost_line(&self) -> Object {
        let mut lines = self.cost_lines();
        assert_eq!(lines.len(), 1, "{lines:?}");
        lines.pop().expect("a cost line")
    }

    /// Stores a request like the run's own under this id, changed as `change` says. It is no canary's.
    async fn put_request_like(&self, run: &Run, id: &str, change: impl FnOnce(Object) -> Object) {
        let mut request = self.stored::<WorkRequest>(request_id(run)).await.object().clone();
        request.set("id", id).set("logicalKey", format!("logical-{id}")).set("parentId", Value::Null);
        request.delete("canary");
        self.put::<WorkRequest>(change(request), 0.0).await;
    }

    /// Makes the run's request one that came out of the other request.
    async fn descend(&self, run: &Run, origin: &str, parent_id: &str) {
        let change = |request: Object| request.with("parentId", parent_id).with("origin", origin);
        self.edit::<WorkRequest>(request_id(run), change).await;
    }
}

fn request_id(run: &Run) -> &str {
    run.request_id.as_deref().expect("the run's request")
}

fn is_near(amount: Option<f64>, expected: f64) -> bool {
    amount.is_some_and(|amount| (amount - expected).abs() < 1e-9)
}

/// A canary request under way.
fn canary() -> Object {
    obj! {
        "cleanedAt" => Value::Null, "day" => "2026-12-08", "deadline" => 1_900_000_100_000_i64,
        "judgedAt" => Value::Null, "outcome" => "running",
    }
}

/// An installation without all four prices estimates no amount. The line still has the run's tokens and active time.
#[tokio::test]
async fn a_run_ended_without_prices_has_no_amount_but_a_cost_line() {
    let partial = Prices { runtime_per_hour: None, ..FIRST };
    let Some((world, run)) = World::queued(partial).await else { return };
    let ended = world.cancelled().await;
    assert_eq!((ended.status, ended.cost_estimate), (RunStatus::Cancelled, None));
    assert!(!world.stored::<Run>(&run.id).await.object().has("costEstimate"));
    let expected = obj! {
        "log" => "milo_operations", "runId" => &run.id, "projectId" => &run.project_id,
        "requestId" => request_id(&run), "kind" => "change", "inputTokens" => 1_000_000,
        "cachedInputTokens" => 400_000, "outputTokens" => 100_000, "activeMs" => 1_800_000,
        "inputPricePerMillion" => 2, "runtimePricePerHour" => Value::Null, "estimatedUsd" => Value::Null,
        "canary" => false,
    };
    let line = world.cost_line();
    for (key, value) in expected.iter() {
        assert_eq!(line.get(key), Some(value), "{key}");
    }
}

/// A later write, even one that leaves the estimate out, and a change of the prices leave the amount as it was. Only the next
/// end of a resumed run prices the run again: its whole cumulative use at the new prices.
#[tokio::test]
async fn the_amount_is_frozen_at_the_prices_of_the_end_and_again_at_a_resumed_end() {
    let Some((mut world, run)) = World::queued(FIRST).await else { return };
    // 0.6M x 2 + 0.4M x 0.5 + 0.1M x 8 = 2.2, and half an hour x 0.36 = 0.18.
    let frozen = world.cancelled().await.cost_estimate.expect("an estimate");
    assert!(is_near(Some(frozen.usd), 2.38), "{frozen:?}");
    assert_eq!((frozen.prices.input_per_million, frozen.prices.runtime_per_hour), (2.0, 0.36));

    world.reprice(DOUBLED);
    let forget = |mut run: Object| {
        run.delete("costEstimate");
        run.with("updatedAt", 1_900_000_000_500_i64)
    };
    assert_eq!(world.edit::<Run>(&run.id, forget).await.cost_estimate, Some(frozen.clone()));
    assert_eq!(world.stored::<Run>(&run.id).await.value.cost_estimate, Some(frozen));
    assert_eq!(world.cost_lines().len(), 1);

    let resume = |run: Object| run.with("status", "queued").with("stage", "queued").with("cancelRequested", false);
    world.edit::<Run>(&run.id, resume).await;
    assert_eq!(world.stored::<Run>(&run.id).await.value.cost_estimate, None);
    let again = world.cancelled().await.cost_estimate.expect("an estimate");
    assert!(is_near(Some(again.usd), 4.76), "{again:?}");
    assert_eq!(again.prices.input_per_million, 4.0);
    let amounts: Vec<Option<f64>> = world.cost_lines().iter().map(|line| line.number("estimatedUsd")).collect();
    assert!(matches!(amounts[..], [first, last] if is_near(first, 2.38) && is_near(last, 4.76)), "{amounts:?}");
}

#[tokio::test]
async fn an_end_that_did_not_commit_writes_no_cost_line() {
    let Some((world, run)) = World::queued(FIRST).await else { return };
    let ended = world.stored::<Run>(&run.id).await.object().clone();
    let ended = &ended.with("status", "cancelled").with("stage", "cancelled");
    let (store, revision) = (&*world.services.context.store, run.revision as i64);
    let refused = atomic(store, &world.recorded.ctx, |ctx| async move {
        store.put(&ctx, Kind::Runs, ended.to_json().into(), revision).await?;
        Err::<(), Error>(Error::msg("refused after the write"))
    });
    assert_eq!(refused.await.expect_err("a refused transaction").to_string(), "refused after the write");
    let stored = world.stored::<Run>(&run.id).await.value;
    assert_eq!((stored.status, stored.cost_estimate), (RunStatus::Queued, None));
    assert_eq!(world.cost_lines(), []);
}

/// It did not end.
#[tokio::test]
async fn a_run_ended_and_resumed_in_one_transaction_writes_no_cost_line() {
    let Some((world, run)) = World::queued(FIRST).await else { return };
    let record = &world.stored::<Run>(&run.id).await.object().clone();
    let (store, revision) = (&*world.services.context.store, run.revision as i64);
    let written = atomic(store, &world.recorded.ctx, |ctx| async move {
        let ended = record.clone().with("status", "cancelled");
        let ended = store.put(&ctx, Kind::Runs, ended.to_json().into(), revision).await?;
        let resumed = records::object(&ended)?.with("status", "queued");
        store.put(&ctx, Kind::Runs, resumed.to_json().into(), revision + 1).await
    });
    written.await.expect("the resumed run");
    let stored = world.stored::<Run>(&run.id).await.value;
    assert_eq!((stored.status, stored.cost_estimate), (RunStatus::Queued, None));
    assert_eq!(world.cost_lines(), []);
}

/// It names the plain owning ADR paths of the request's approved decisions, and never the text of the request or of a decision.
#[tokio::test]
async fn the_cost_line_has_the_ticket_the_canary_and_the_owning_adrs_and_no_request_text() {
    let Some((world, run)) = World::queued(FIRST).await else { return };
    let ticket = obj! {
        "createdAt" => Value::Null, "identifier" => "ABC-123", "labels" => Vec::<Value>::new(), "observedAt" => 0,
        "priority" => Value::Null, "state" => Value::Null,
    };
    let mark = |request: Object| request.with("ticket", ticket).with("canary", canary());
    let request = world.edit::<WorkRequest>(request_id(&run), mark).await;
    for (id, status, path) in [
        ("decision-1", "approved", "docs/adr/orders/0001-order.md"),
        ("decision-2", "proposed", "docs/adr/drafts/0001-draft.md"),
        ("decision-3", "approved", "docs/adr/주문/0001.md"),
    ] {
        world.put::<Decision>(decision(&run, id, status, path), 0.0).await;
    }
    world.cancelled().await;
    let line = world.cost_line();
    assert_eq!((line.text("ticket"), line.bool("canary")), ("ABC-123".to_owned(), Some(true)));
    assert_eq!(line.array("adrPaths"), Some(&[Value::from("docs/adr/orders/0001-order.md")][..]));
    let text = line.to_json();
    for secret in [&*request.title, &*request.body, "Decision title", "Decision body"] {
        assert!(!text.contains(secret), "the cost line has {secret:?}");
    }
}

fn decision(run: &Run, id: &str, status: &str, path: &str) -> Object {
    let none = Vec::<Value>::new;
    let owner = obj! {
        "path" => path, "question" => "q", "boundary" => "b", "mode" => "amend", "rationale" => Value::Null,
        "branchOf" => Value::Null,
    };
    obj! {
        "id" => id, "projectId" => &run.project_id, "revision" => 1, "createdAt" => 1, "updatedAt" => 1,
        "requestId" => request_id(run), "title" => "Decision title", "body" => "Decision body",
        "verification" => none(), "prerequisites" => none(), "basis" => "basis", "status" => status,
        "approvedBy" => Value::Null, "approvedPrerequisites" => none(),
        "scope" => obj! {
            "contextIds" => none(), "ruleIds" => none(), "handoffIds" => none(), "scenarioIds" => none(),
            "owner" => owner,
        },
    }
}

/// Canary work is the canary request's and that of every request split or discovered from it, so the guide's queries that
/// leave canaries out leave it out too.
#[tokio::test]
async fn the_work_of_a_canarys_child_is_canary_work() {
    for origin in ["subtask", "discovery"] {
        let Some((world, run)) = World::queued(FIRST).await else { return };
        let mark = |request: Object| request.with("canary", canary());
        world.put_request_like(&run, "canary-parent", mark).await;
        world.descend(&run, origin, "canary-parent").await;
        world.cancelled().await;
        assert_eq!(world.cost_line().bool("canary"), Some(true), "{origin}");
    }
}

/// A chain of parents that comes back to itself ends there.
#[tokio::test]
async fn the_work_of_a_request_outside_a_canary_is_no_canary_work_even_through_a_cycle() {
    let Some((world, run)) = World::queued(FIRST).await else { return };
    let circle = |request: Object| request.with("parentId", request_id(&run)).with("origin", "subtask");
    world.put_request_like(&run, "parent-a", circle).await;
    world.descend(&run, "subtask", "parent-a").await;
    world.cancelled().await;
    assert_eq!(world.cost_line().bool("canary"), Some(false));
}
