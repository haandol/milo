//! What a repeated comparison leaves when the batch ends during it, or when it outlives its claim.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering::SeqCst};

use async_trait::async_trait;
use base::Result;
use ctx::Ctx;
use domain::Code;
use factory_loop_domain::COMPARISON_CLAIM_MS;
use futures::FutureExt;
use jsjson::{Object, Raw, Value, obj};
use platform::{Dependencies, StateStore};
use replaytest::{Case, World, failure};
use store::{Boxed, Kind, Store, Transactions, atomic};

use crate::recording::RECORDING;
use crate::review_rules::with_decision_basis;
use crate::services::Services;

/// The recorded comparison again of a merged batch whose default branch holds another definition than the compared one,
/// with the provider answering at once.
pub fn repeated_comparison() -> Case {
    let mut case = RECORDING.calls.find("reads the merged definition past its time limit", "recompare", 0).clone();
    case.source.iter_mut().for_each(|call| call.now = case.now);
    case
}

pub async fn recompare(services: &Services, case: &Case, world: &World) -> Result<()> {
    let (project_id, run_id) = (case.args.text("projectId"), case.args.text("runId"));
    let input = Object::new().into();
    services.improvements.recompare(&world.ctx, &case.actor_id(), &project_id, &run_id, &input).await?;
    Ok(())
}

/// The batch, and what a comparison would write besides it: bundles by their id, comparisons and replays.
struct Compared {
    improvement: Object,
    bundles: BTreeMap<String, String>,
    benchmarks: Vec<String>,
    replays: Vec<String>,
}

impl Compared {
    async fn read(case: &Case, world: &World) -> Compared {
        let records = world.records(&[Kind::Runs, Kind::Evolutions, Kind::Benchmarks]).await;
        let run = records.object(Kind::Runs, &case.args.text("runId"));
        let bundles = records.objects(Kind::Evolutions).into_iter();
        let replays = records.objects(Kind::Runs).into_iter().filter(|run| run.has("benchmark"));
        Compared {
            improvement: run.object("improvement").expect("an improvement").clone(),
            bundles: bundles.map(|bundle| (bundle.text("id"), bundle.text("status"))).collect(),
            benchmarks: records.of(Kind::Benchmarks).map(|(_, json)| json.to_owned()).collect(),
            replays: replays.map(|run| run.to_json()).collect(),
        }
    }

    fn assert_same_comparisons(&self, before: &Compared) {
        assert_eq!(self.benchmarks, before.benchmarks);
        assert_eq!(self.replays, before.replays);
    }
}

/// Ends the batch as Milo does, which waits for no comparison.
async fn end(store: &Store, run_id: &str, at: i64) {
    let ctx = Ctx::background();
    let ended = atomic(store, &ctx, |ctx| async move {
        let run = store.require(&ctx, Kind::Runs, run_id).await?.object().expect("a run").clone();
        let improvement = run.object("improvement").expect("an improvement").clone();
        let improvement =
            improvement.with("ended", obj! { "reason" => "Ended.", "actorId" => Value::Null, "at" => at });
        let revision = run.number("revision").expect("a revision") as i64;
        store.put(&ctx, Kind::Runs, run.with("improvement", improvement).to_json().into(), revision).await
    });
    ended.await.expect("the end of the batch");
}

/// The claim is let go, and the batch keeps its end and its earlier comparison.
#[tokio::test]
async fn an_end_while_the_merged_definition_is_read_leaves_no_bundle_or_comparison() {
    let case = repeated_comparison();
    let Some(world) = World::start(&RECORDING.calls, &case, with_decision_basis).await else { return };
    let before = Compared::read(&case, &world).await;
    let (store, run_id, at) = (world.store.clone(), case.args.text("runId"), case.now);
    world.source.during("snapshot", move || async move { end(&store, &run_id, at).await }.boxed());
    let services = Services::alone(&world);

    let _ = recompare(&services, &case, &world).await;

    let after = Compared::read(&case, &world).await;
    assert_eq!(after.improvement.member("ended").member("reason"), &Value::from("Ended."));
    assert!(!after.improvement.has("comparing"), "the claim stayed");
    assert_eq!(after.improvement.member("benchmarkId"), before.improvement.member("benchmarkId"));
    assert!(after.bundles.keys().eq(before.bundles.keys()), "a bundle was recorded");
    after.assert_same_comparisons(&before);
}

/// A store whose writes of a bundle take as long as a claim lives while it is slow: they move the clock.
struct SlowBundles {
    store: Arc<dyn StateStore>,
    is_slow: Arc<AtomicBool>,
    passed: Arc<AtomicI64>,
}

#[async_trait]
impl StateStore for SlowBundles {
    fn inner(&self) -> &dyn StateStore {
        &*self.store
    }

    async fn put(&self, ctx: &Ctx, kind: Kind, value: Raw, expected: i64) -> Result<Raw> {
        let stored = self.store.put(ctx, kind, value, expected).await;
        if kind == Kind::Evolutions && self.is_slow.load(SeqCst) {
            self.passed.fetch_add(COMPARISON_CLAIM_MS, SeqCst);
        }
        stored
    }
}

impl Transactions for SlowBundles {
    fn atomic_dyn<'a>(
        &'a self,
        ctx: &'a Ctx,
        operation: &'a (dyn Fn(Ctx) -> Boxed<'a, Result<()>> + Send + Sync),
    ) -> Boxed<'a, Result<()>> {
        self.store.atomic_dyn(ctx, operation)
    }
}

/// No bundle, comparison, replay or claim of the late attempt stays, and the batch names its earlier bundle and
/// comparison.
#[tokio::test]
async fn a_record_past_the_life_of_its_claim_is_undone_and_the_next_attempt_compares() {
    let mut case = repeated_comparison();
    case.source.extend(case.source.clone());
    let (is_slow, passed) = (Arc::new(AtomicBool::new(true)), Arc::new(AtomicI64::new(0)));
    let slowed = |dependencies: Dependencies| {
        let (clock, passed) = (dependencies.clock.clone(), passed.clone());
        let store =
            SlowBundles { store: dependencies.store.clone(), is_slow: is_slow.clone(), passed: passed.clone() };
        with_decision_basis(Dependencies {
            store: Arc::new(store),
            clock: Arc::new(move || clock() + passed.load(SeqCst)),
            ..dependencies
        })
    };
    let Some(world) = World::start(&RECORDING.calls, &case, slowed).await else { return };
    let services = Services::alone(&world);
    let before = Compared::read(&case, &world).await;

    let late = recompare(&services, &case, &world).await.expect_err("a late record");
    assert_eq!(failure(&late), Code::NotReady.to_string());
    let after = Compared::read(&case, &world).await;
    assert!(!after.improvement.has("comparing"), "the late claim stayed");
    for key in ["evolutionId", "benchmarkId"] {
        assert_eq!(after.improvement.member(key), before.improvement.member(key), "{key}");
    }
    assert_eq!(after.bundles, before.bundles);
    after.assert_same_comparisons(&before);

    is_slow.store(false, SeqCst);
    recompare(&services, &case, &world).await.expect("the next comparison");
    let next = Compared::read(&case, &world).await;
    assert!(!next.improvement.has("comparing"), "the next claim stayed");
    assert_ne!(next.improvement.member("benchmarkId"), before.improvement.member("benchmarkId"));
    assert_eq!(next.bundles[&next.improvement.text("evolutionId")], "proposed");
}
