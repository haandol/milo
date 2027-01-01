use control_testkit::{assert_holds, on_paused_clock, text_at};
use jsjson::{Object, obj};
use platform::Dependencies;
use rules::run_cost::Prices;
use store::{Kind, atomic};

use crate::queued_work::QueuedWork;

/// A ticket's queued work whose analysis ended after it used these tokens, at this price of everything.
async fn queued(price: Option<f64>, tokens: i64) -> Option<QueuedWork> {
    let prices = Prices {
        input_per_million: price,
        cached_input_per_million: price,
        output_per_million: price,
        runtime_per_hour: price,
    };
    let priced = |all| Dependencies { prices, ..all };
    let work = QueuedWork::with("starts once its ticket read back is still in the work states", priced).await?;
    let world = &work.dispatch.world;
    let is_analysis = |run: &Object| run.text("kind") == "analysis" && run.text("requestId") == work.request;
    let id = world.one(Kind::Runs, is_analysis).await.text("id");
    let usage = obj! { "inputTokens" => tokens, "outputTokens" => 0, "totalTokens" => tokens };
    let working = |run: &mut Object| {
        run.set("status", "running").set("model", "gpt-test").set("toolVersion", "codex-test").set("usage", usage);
    };
    let run = &world.edit(Kind::Runs, &id, working).await;
    let store = &*world.services.context.store;
    let ended = atomic(store, &world.ctx, |ctx| async move {
        let revision = run.number("revision").expect("a revision") as i64;
        store.put(&ctx, Kind::Runs, run.clone().with("status", "completed").to_json().into(), revision).await
    });
    let ended = ended.await.expect("the ended analysis").object().expect("a run");
    assert_eq!(ended.has("costEstimate"), price.is_some());
    Some(work)
}

#[test]
fn a_request_s_work_ends_at_its_token_limit_and_starts_below_it_whatever_it_cost() {
    on_paused_clock(async || {
        for price in [None, Some(0.01), Some(1_000_000.0)] {
            let Some(work) = queued(price, 39_999_999).await else { return };
            work.announce().await;
            assert_eq!(text_at(&work.run().await, "status"), "running", "one token below the limit at {price:?}");

            let Some(work) = queued(price, 40_000_000).await else { return };
            work.announce().await;
            assert_holds(&work.run().await, &[("status", "failed".into()), ("stage", "budget_exhausted".into())]);
        }
    });
}
