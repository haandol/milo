//! With a paused clock a test sees when all work on the real table is over: the clock moves only then.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ctx::Ctx;
use store::{Kind, Store, atomic};
use storetest::Table;

use crate::support::{document, name_of, owner, put, revision_of, store, user, with};

const ROUNDS: usize = 200;
const WORKERS: usize = 3;

/// Counts the name of `owner` up and writes a document of its own, once every minute.
async fn work(store: Arc<Store>, worker: usize, done: Arc<AtomicUsize>) {
    let (ctx, store) = (Ctx::background(), &store);
    for round in 0..ROUNDS {
        atomic(&**store, &ctx, |ctx| async move {
            let current = store.require(&ctx, Kind::Users, "owner").await?;
            // A wait inside the transaction, so other workers' reads fall between its reads and its commit.
            ctx.sleep(Duration::from_micros(100)).await?;
            let next = name_of(&current).parse::<usize>()? + 1;
            store.put(&ctx, Kind::Users, with(&current, "name", next.to_string()), revision_of(&current)).await
        })
        .await
        .unwrap();
        let id = format!("{worker}-{round}");
        put(store, &ctx, Kind::Runs, &document(&id, "p"), 0).await.unwrap();
        done.fetch_add(1, Ordering::Relaxed);
        ctx.sleep(Duration::from_secs(60)).await.unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn time_passes_only_when_all_work_on_the_table_is_over() {
    let Some(table) = Table::create().await else { return };
    let observer = store(&table);
    put(&observer, &Ctx::background(), Kind::Users, &user("0"), 0).await.unwrap();
    let done = Arc::new(AtomicUsize::new(0));
    // Two of them share a store and wait for each other; the third is a writer of its own that they lose attempts to.
    for worker in 0..WORKERS {
        let store = if worker < 2 { observer.clone() } else { store(&table) };
        tokio::spawn(work(store, worker, done.clone()));
    }
    for round in 1..=ROUNDS {
        // Longer than all waits of the round's work together. Had the clock moved during a call, it would end early.
        tokio::time::sleep(Duration::from_secs(30)).await;
        assert_eq!(done.load(Ordering::Relaxed), round * WORKERS);
        assert_eq!(owner(&observer).await, (round * WORKERS).to_string());
        tokio::time::sleep(Duration::from_secs(30)).await;
    }
}
