//! How often and when a transaction is made again. The tests stop the clock, so its waits show in the time that passed.

use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base::{Result, bail};
use ctx::{Canceled, Ctx};
use domain::{Code, Failure, WriteContention};
use futures::FutureExt;
use jsjson::Raw;
use storetest::Table;
use tokio::time::Instant;

use crate::transaction::{TRANSACTION_ATTEMPTS, retry_wait};
use crate::{Kind, Options, Store, atomic, guard};

fn store(table: &Table) -> Store {
    let encryption_key = "11".repeat(32);
    Store::new(Options { database: table.database(), encryption_key, blobs: None, records: None }).unwrap()
}

fn milliseconds(values: &[u64]) -> Vec<Duration> {
    values.iter().copied().map(Duration::from_millis).collect()
}

/// Draws the longest wait each time and records the bounds.
fn record_bounds(store: &mut Store) -> Arc<Mutex<Vec<Duration>>> {
    let bounds = Arc::new(Mutex::new(Vec::new()));
    let recorded = bounds.clone();
    store.jitter = Box::new(move |bound| {
        recorded.lock().unwrap().push(Duration::from_nanos(bound));
        bound - 1
    });
    bounds
}

/// Moves the fence as another process's commit does.
async fn interfere(other: &Store) -> Result<()> {
    other.acquire_lease(&Ctx::background(), "lease", "other", 0, 1).await.map(|_| ())
}

async fn write(store: &Store, ctx: &Ctx) -> Result<Raw> {
    store.put(ctx, Kind::Runs, Raw::new(r#"{"id":"r","projectId":"p"}"#), 0).await
}

#[test]
fn a_wait_is_a_draw_below_a_bound_that_doubles_up_to_its_cap() {
    let bounds = Mutex::new(Vec::new());
    let half = |bound| {
        bounds.lock().unwrap().push(Duration::from_nanos(bound));
        bound / 2
    };
    let waits: Vec<Duration> = (0..7).map(|attempt| retry_wait(attempt, half)).collect();
    let expected = milliseconds(&[25, 50, 100, 200, 400, 400, 400]);
    assert_eq!(bounds.into_inner().unwrap(), expected);
    assert_eq!(waits, expected.iter().map(|bound| *bound / 2).collect::<Vec<_>>());
    for late in [40, 1000, u32::MAX] {
        assert!(retry_wait(late, |bound| bound - 1) < Duration::from_millis(400));
    }
}

#[tokio::test(start_paused = true)]
async fn a_transaction_gives_up_after_five_attempts_that_all_lost() {
    let Some(table) = Table::create().await else { return };
    let (ctx, mut store, other) = (Ctx::background(), store(&table), store(&table));
    let bounds = record_bounds(&mut store);
    let (store, other, attempts) = (&store, &other, &AtomicU32::new(0));
    let began = Instant::now();
    let lost = atomic(store, &ctx, |ctx| async move {
        attempts.fetch_add(1, Ordering::Relaxed);
        interfere(other).await?;
        write(store, &ctx).await
    });
    let error = lost.await.unwrap_err();
    assert!(error.is(&WriteContention) && error.is(&Failure { code: Code::Conflict }), "{error:?}");
    assert_eq!((attempts.load(Ordering::Relaxed), TRANSACTION_ATTEMPTS), (5, 5));
    // It waits between the attempts and not after the last one.
    assert_eq!(*bounds.lock().unwrap(), milliseconds(&[25, 50, 100, 200]));
    assert_eq!(began.elapsed(), Duration::from_millis(375));
    assert!(store.get(&ctx, Kind::Runs, "r").await.unwrap().is_none());
}

#[tokio::test(start_paused = true)]
async fn a_transaction_that_lost_once_is_committed_once() {
    let Some(table) = Table::create().await else { return };
    let (ctx, mut store, other) = (Ctx::background(), store(&table), Arc::new(store(&table)));
    let bounds = record_bounds(&mut store);
    let checks = Arc::new(AtomicU32::new(0));
    // The first attempt's first check moves the fence.
    store.set_lease_guard(Some(guard(move |_| {
        let (other, first) = (other.clone(), checks.fetch_add(1, Ordering::Relaxed) == 0);
        async move { if first { interfere(&other).await } else { Ok(()) } }
    })));
    let store = &store;
    atomic(store, &ctx, |ctx| async move { write(store, &ctx).await }).await.unwrap();
    assert_eq!(*bounds.lock().unwrap(), milliseconds(&[25]));
    let state = table.state().await;
    assert_eq!((state.documents.len(), state.revisions.len(), state.documents[0].revision), (1, 1, 1));
}

#[tokio::test(start_paused = true)]
async fn a_failure_of_the_operation_is_not_tried_again() {
    let Some(table) = Table::create().await else { return };
    let (ctx, mut store) = (Ctx::background(), store(&table));
    let bounds = record_bounds(&mut store);
    let (store, attempts) = (&store, &AtomicU32::new(0));
    let failed: Result<()> = atomic(store, &ctx, |ctx| async move {
        attempts.fetch_add(1, Ordering::Relaxed);
        write(store, &ctx).await?;
        bail!("injected")
    })
    .await;
    assert_eq!(failed.unwrap_err().to_string(), "injected");
    assert_eq!((attempts.load(Ordering::Relaxed), bounds.lock().unwrap().len()), (1, 0));
    assert!(store.get(&ctx, Kind::Runs, "r").await.unwrap().is_none());
}

#[tokio::test(start_paused = true)]
async fn a_transaction_whose_context_ends_during_a_wait_is_not_tried_again() {
    let Some(table) = Table::create().await else { return };
    let (mut store, other) = (store(&table), store(&table));
    let (ctx, cancel) = Ctx::background().with_cancel();
    store.jitter = Box::new(move |bound| {
        cancel.cancel();
        bound - 1
    });
    let (store, other, attempts) = (&store, &other, &AtomicU32::new(0));
    let began = Instant::now();
    let stopped = atomic(store, &ctx, |ctx| async move {
        attempts.fetch_add(1, Ordering::Relaxed);
        interfere(other).await?;
        write(store, &ctx).await
    });
    assert!(stopped.await.unwrap_err().is(&Canceled));
    assert_eq!((attempts.load(Ordering::Relaxed), began.elapsed()), (1, Duration::ZERO));
    assert!(store.get(&Ctx::background(), Kind::Runs, "r").await.unwrap().is_none());
}

#[tokio::test(start_paused = true)]
async fn a_transaction_that_would_wait_for_itself_fails_at_once() {
    let Some(table) = Table::create().await else { return };
    let (outer, store, other) = (Ctx::background(), store(&table), store(&table));
    let (outer, store, other) = (&outer, &store, &other);
    // The inner one is begun with the outer context, also from within another store's transaction.
    let waiting = atomic(store, outer, |_| async move {
        atomic(other, outer, |_| async move { atomic(store, outer, |_| async { Ok(()) }).await }).await
    });
    let failed_loudly = match AssertUnwindSafe(waiting).catch_unwind().await {
        Err(_) => cfg!(debug_assertions),
        Ok(answer) => answer.unwrap_err().is(&Failure { code: Code::InternalError }) && !cfg!(debug_assertions),
    };
    assert!(failed_loudly);
    atomic(store, outer, |ctx| async move { write(store, &ctx).await }).await.unwrap();
}
