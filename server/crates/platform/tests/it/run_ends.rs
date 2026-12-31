use std::sync::{Arc, Mutex, Weak};

use async_trait::async_trait;
use base::Result;
use cstore::{Limits, Profile, Run, RunKind, RunStatus, Usage};
use ctx::Ctx;
use domain::{Code, fail};
use jsjson::{Object, Raw, Value, obj};
use platform::{Context, Dependencies, RunEndObserver, StateStore};
use rules::run_cost::Prices;
use store::{Kind, atomic};

use crate::support::{Memory, code, context};

const PRICES: Prices = Prices {
    input_per_million: Some(2.0),
    cached_input_per_million: Some(0.5),
    output_per_million: Some(8.0),
    runtime_per_hour: Some(0.36),
};

const HOUR: i64 = 60 * 60 * 1000;

fn priced(store: &Arc<Memory>, prices: Prices) -> Context {
    context(Dependencies { prices, clock: Arc::new(|| 2 * HOUR), ..Dependencies::new(store.clone()) })
}

/// A run that worked half an hour and used 600,000 new and 400,000 cached input tokens and 100,000 output tokens.
fn run(id: &str, status: RunStatus) -> Object {
    let limits = Limits { active_ms: 14_400_000.0, rounds: 20.0, ..Limits::default() };
    let run = Run {
        id: id.to_owned(),
        project_id: "p-1".to_owned(),
        actor_id: "user-1".to_owned(),
        source_sha: "sha".to_owned(),
        stage: status.as_str().to_owned(),
        active_ms: 1_800_000.0,
        profile: Profile { id: "profile-1".to_owned(), project_id: "p-1".to_owned(), limits, ..Profile::default() },
        usage: Some(Usage {
            input_tokens: 1_000_000.0,
            cached_input_tokens: Some(400_000.0),
            output_tokens: 100_000.0,
            ..Usage::default()
        }),
        ..Run::new(RunKind::Change, status)
    };
    let Ok(Value::Object(run)) = jsjson::to_value(&run) else { panic!("a run is an object") };
    run
}

/// The run as it is stored now.
fn stored(store: &Memory, id: &str) -> Run {
    crate::support::decode(&store.document(Kind::Runs, id).into())
}

/// Writes the stored run changed, as a feature does: through the context's store, in a transaction.
async fn write(context: &Context, run: Object) -> Result<Raw> {
    let (store, ctx) = (&*context.store, Ctx::background());
    let write = atomic(store, &ctx, |ctx| {
        let run = run.clone();
        async move { put(store, &ctx, run).await }
    });
    write.await
}

async fn put(store: &dyn StateStore, ctx: &Ctx, run: Object) -> Result<Raw> {
    let revision = run.number("revision").unwrap() as i64;
    store.put(ctx, Kind::Runs, run.to_json().into(), revision).await
}

/// Keeps the ids and the estimates of the runs it is told of.
#[derive(Default)]
struct Ended {
    runs: Mutex<Vec<(String, RunStatus, Option<f64>)>>,
    /// The run whose report it panics on.
    panics_on: Option<&'static str>,
}

#[async_trait]
impl RunEndObserver for Ended {
    async fn run_ended(&self, _: &Ctx, run: &Run) {
        assert_ne!(self.panics_on, Some(run.id.as_str()));
        let usd = run.cost_estimate.as_ref().map(|estimate| estimate.usd);
        self.runs.lock().unwrap().push((run.id.clone(), run.status, usd));
    }
}

impl Ended {
    fn ids(&self) -> Vec<String> {
        self.runs.lock().unwrap().iter().map(|(id, _, _)| id.clone()).collect()
    }
}

/// The observer of the context's ended runs; the caller keeps it.
fn observe(context: &Context, ended: Ended) -> Arc<Ended> {
    let ended = Arc::new(ended);
    let observer: Weak<Ended> = Arc::downgrade(&ended);
    context.observe_run_ends(observer);
    ended
}

fn is_near(estimate: Option<f64>, usd: f64) -> bool {
    estimate.is_some_and(|estimate| (estimate - usd).abs() < 1e-9)
}

/// The end freezes the amount at that end's prices. A later write and a price change leave it as it was; only a resumed
/// run's next end prices its whole use again.
#[tokio::test]
async fn the_estimate_is_frozen_by_the_end_and_made_again_by_the_next_one() {
    let store = Arc::new(Memory::default());
    store.add(Kind::Runs, run("run-1", RunStatus::Running));
    let first = priced(&store, PRICES);
    let ended = observe(&first, Ended::default());

    write(&first, store.document(Kind::Runs, "run-1").with("status", "cancelled")).await.unwrap();
    // 0.6M × 2 + 0.4M × 0.5 + 0.1M × 8 = 2.2, and half an hour × 0.36 = 0.18.
    let frozen = stored(&store, "run-1").cost_estimate.unwrap();
    assert!(is_near(Some(frozen.usd), 2.38), "{frozen:?}");
    assert_eq!((frozen.prices.input_per_million, frozen.prices.runtime_per_hour), (2.0, 0.36));
    assert_eq!(frozen.at, 2.0 * HOUR as f64);
    let members = store.document(Kind::Runs, "run-1").member("costEstimate").to_json();
    let prices = r#"{"inputPerMillion":2,"cachedInputPerMillion":0.5,"outputPerMillion":8,"runtimePerHour":0.36}"#;
    assert_eq!(members, format!(r#"{{"usd":{},"prices":{prices},"at":7200000}}"#, frozen.usd));
    assert_eq!(*ended.runs.lock().unwrap(), [("run-1".to_owned(), RunStatus::Cancelled, Some(frozen.usd))]);

    // The installation starts again with other prices.
    let doubled = Prices {
        input_per_million: Some(4.0),
        cached_input_per_million: Some(1.0),
        output_per_million: Some(16.0),
        runtime_per_hour: Some(0.72),
    };
    let second = priced(&store, doubled);
    let ended = observe(&second, Ended::default());
    let mut later = store.document(Kind::Runs, "run-1").with("updatedAt", 5);
    later.delete("costEstimate");
    write(&second, later).await.unwrap();
    assert_eq!(
        stored(&store, "run-1").cost_estimate,
        Some(frozen),
        "a writer that leaves the estimate out keeps it"
    );
    assert!(ended.ids().is_empty(), "the run had ended before");

    write(&second, store.document(Kind::Runs, "run-1").with("status", "queued")).await.unwrap();
    assert!(!store.document(Kind::Runs, "run-1").has("costEstimate"), "a resumed run has no amount");
    write(&second, store.document(Kind::Runs, "run-1").with("status", "completed")).await.unwrap();
    let again = stored(&store, "run-1").cost_estimate.unwrap();
    assert!(is_near(Some(again.usd), 4.76) && again.prices.input_per_million == 4.0, "{again:?}");
    assert_eq!(ended.ids(), ["run-1"]);
}

/// Whatever a writer sends, the amount is the installation's: none without all four prices, yet the end is reported.
#[tokio::test]
async fn a_run_ended_without_prices_has_no_estimate() {
    let store = Arc::new(Memory::default());
    store.add(Kind::Runs, run("run-1", RunStatus::Running));
    let context = priced(&store, Prices { runtime_per_hour: None, ..PRICES });
    let ended = observe(&context, Ended::default());
    let prices = obj! {
        "inputPerMillion" => 1, "cachedInputPerMillion" => 1, "outputPerMillion" => 1, "runtimePerHour" => 1,
    };
    let claimed = obj! { "usd" => 7, "prices" => prices, "at" => 1 };
    let sent = store.document(Kind::Runs, "run-1").with("status", "failed").with("costEstimate", claimed);
    write(&context, sent).await.unwrap();
    assert!(!store.document(Kind::Runs, "run-1").has("costEstimate"));
    assert_eq!(*ended.runs.lock().unwrap(), [("run-1".to_owned(), RunStatus::Failed, None)]);

    // A later price does not fill it in.
    let context = priced(&store, PRICES);
    write(&context, store.document(Kind::Runs, "run-1").with("updatedAt", 5)).await.unwrap();
    assert!(!store.document(Kind::Runs, "run-1").has("costEstimate"));
}

/// A run that is created ended, as a recorded result is, ends with its first write.
#[tokio::test]
async fn a_first_write_can_end_a_run() {
    let store = Arc::new(Memory::default());
    let context = priced(&store, PRICES);
    let ended = observe(&context, Ended::default());
    write(&context, run("run-1", RunStatus::Completed)).await.unwrap();
    assert!(is_near(stored(&store, "run-1").cost_estimate.map(|estimate| estimate.usd), 2.38));
    assert_eq!(ended.ids(), ["run-1"]);
}

#[tokio::test]
async fn an_end_that_did_not_commit_is_not_reported() {
    let store = Arc::new(Memory::default());
    store.add(Kind::Runs, run("run-1", RunStatus::Queued));
    let context = priced(&store, PRICES);
    let ended = observe(&context, Ended::default());
    let (state, ctx) = (&*context.store, Ctx::background());
    let refused = atomic(state, &ctx, |ctx| async move {
        put(state, &ctx, run("run-1", RunStatus::Cancelled)).await?;
        fail::<()>(Code::Conflict)
    });
    assert_eq!(code(&refused.await), Some(Code::Conflict));
    assert_eq!(stored(&store, "run-1").status, RunStatus::Queued);
    assert!(ended.ids().is_empty());
}

#[tokio::test]
async fn a_run_resumed_in_the_transaction_that_ended_it_did_not_end() {
    let store = Arc::new(Memory::default());
    store.add(Kind::Runs, run("run-1", RunStatus::Running));
    let context = priced(&store, PRICES);
    let ended = observe(&context, Ended::default());
    let (state, ctx) = (&*context.store, Ctx::background());
    let written = atomic(state, &ctx, |ctx| async move {
        put(state, &ctx, run("run-1", RunStatus::Failed)).await?;
        put(state, &ctx, run("run-1", RunStatus::Queued).with("revision", 1)).await
    });
    written.await.unwrap();
    assert!(!store.document(Kind::Runs, "run-1").has("costEstimate"));
    assert!(ended.ids().is_empty());
}

/// Each run is reported once, in the order the runs ended, as the last write of the outermost transaction left it.
#[tokio::test]
async fn the_ends_of_nested_transactions_are_reported_once_the_outermost_committed() {
    // The operation runs three times before it commits, as when other writers win twice.
    let store = Arc::new(Memory { attempts: 3, ..Memory::default() });
    for id in ["run-1", "run-2", "run-3"] {
        store.add(Kind::Runs, run(id, RunStatus::Running));
    }
    let context = priced(&store, PRICES);
    let ended = observe(&context, Ended::default());
    let (state, seen, ctx) = (&*context.store, &ended, Ctx::background());
    let written = atomic(state, &ctx, |ctx| async move {
        put(state, &ctx, run("run-2", RunStatus::Failed)).await?;
        let nested =
            atomic(state, &ctx, |ctx| async move { put(state, &ctx, run("run-1", RunStatus::Failed)).await });
        nested.await?;
        put(state, &ctx, run("run-2", RunStatus::Completed).with("revision", 1)).await?;
        assert!(seen.ids().is_empty(), "nothing is committed yet");
        Ok(())
    });
    written.await.unwrap();
    let ended: Vec<_> = ended.runs.lock().unwrap().iter().map(|(id, status, _)| (id.clone(), *status)).collect();
    assert_eq!(ended, [("run-2".to_owned(), RunStatus::Completed), ("run-1".to_owned(), RunStatus::Failed)]);
}

#[tokio::test]
async fn a_write_that_changes_no_estimate_is_written_as_it_was_sent() {
    let store = Arc::new(Memory::default());
    let context = priced(&store, PRICES);
    let spaced = Raw::from(run("run-1", RunStatus::Running).to_json().replacen(':', ": ", 1));
    context.store.put(&Ctx::background(), Kind::Runs, spaced.clone(), 0).await.unwrap();
    // Neither a record of another kind nor one that is no object is under the rule.
    let project = Raw::from(r#"{"id": "p-1","costEstimate":1}"#.to_owned());
    context.store.put(&Ctx::background(), Kind::Projects, project.clone(), 0).await.unwrap();
    assert_eq!(store.puts(), [(Kind::Runs, spaced), (Kind::Projects, project)]);
}

/// The store decides about a record outside the contract; it gets no estimate and nobody is told a run it is not.
#[tokio::test]
async fn an_ended_record_outside_the_contract_is_written_as_it_is() {
    let store = Arc::new(Memory::default());
    let context = priced(&store, PRICES);
    let ended = observe(&context, Ended::default());
    let record = Raw::from(r#"{"id":"run-1","revision":0,"status":"failed","kind":"no kind"}"#.to_owned());
    context.store.put(&Ctx::background(), Kind::Runs, record.clone(), 0).await.unwrap();
    assert_eq!(store.puts(), [(Kind::Runs, record)]);
    assert!(ended.ids().is_empty());
}

#[tokio::test]
async fn an_end_in_a_transaction_the_context_did_not_open_is_reported_at_once() {
    let store = Arc::new(Memory::default());
    let context = priced(&store, PRICES);
    let ended = observe(&context, Ended::default());
    let (state, seen, ctx) = (&*context.store, &ended, Ctx::background());
    let written = atomic(&*store, &ctx, |ctx| async move {
        put(state, &ctx, run("run-1", RunStatus::Failed)).await?;
        assert_eq!(seen.ids(), ["run-1"]);
        Ok(())
    });
    written.await.unwrap();
    assert_eq!(ended.ids(), ["run-1"]);
}

#[tokio::test]
async fn an_observer_that_panics_changes_nothing_else() {
    let store = Arc::new(Memory::default());
    let context = priced(&store, PRICES);
    let ended = observe(&context, Ended { panics_on: Some("run-1"), ..Ended::default() });
    let (state, ctx) = (&*context.store, Ctx::background());
    let written = atomic(state, &ctx, |ctx| async move {
        put(state, &ctx, run("run-1", RunStatus::Failed)).await?;
        put(state, &ctx, run("run-2", RunStatus::Failed)).await
    });
    written.await.unwrap();
    assert_eq!(stored(&store, "run-1").status, RunStatus::Failed);
    assert_eq!(ended.ids(), ["run-2"]);
}

#[tokio::test]
async fn the_last_observer_is_told_and_the_context_does_not_keep_it() {
    let store = Arc::new(Memory::default());
    let context = priced(&store, PRICES);
    let first = observe(&context, Ended::default());
    let second = observe(&context, Ended::default());
    write(&context, run("run-1", RunStatus::Failed)).await.unwrap();
    assert_eq!((first.ids().len(), second.ids().len()), (0, 1));
    drop(second);
    write(&context, run("run-2", RunStatus::Failed)).await.unwrap();
    assert!(first.ids().is_empty());
}
