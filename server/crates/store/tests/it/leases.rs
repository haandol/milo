use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use base::err;
use ctx::Ctx;
use domain::{Code, fail};
use store::{Guard, Kind, Lease, atomic, guard, outside_step, within_narrower_step, within_step};
use storetest::Table;

use crate::support::{assert_refused, name_of, owner, put, revision_of, store, user, with};

fn lease(name: &str, owner: &str, generation: i64, expires_at: i64) -> Lease {
    Lease { name: name.to_owned(), owner: owner.to_owned(), generation, expires_at }
}

#[tokio::test]
async fn each_generation_of_a_lease_fences_the_holders_before_it() {
    let Some(table) = Table::create().await else { return };
    let (ctx, store) = (Ctx::background(), store(&table));
    let first = store.acquire_lease(&ctx, "controller", "one", 1000, 100).await.unwrap().unwrap();
    assert_eq!(first, lease("controller", "one", 1, 1100));
    // Another owner waits while the lease is unexpired; the holder takes it again with the next generation.
    assert_eq!(store.acquire_lease(&ctx, "controller", "two", 1099, 100).await.unwrap(), None);
    let again = store.acquire_lease(&ctx, "controller", "one", 1050, 100).await.unwrap().unwrap();
    assert_eq!(again, lease("controller", "one", 2, 1150));
    assert_refused(store.assert_lease(&ctx, &first, 1060).await, Code::NotReady);
    assert_eq!(store.renew_lease(&ctx, &first, 1060, 100).await.unwrap(), None);
    let renewed = store.renew_lease(&ctx, &again, 1100, 100).await.unwrap().unwrap();
    assert_eq!(renewed, lease("controller", "one", 2, 1200));
    // An expired lease cannot be renewed; another owner takes it with the next generation.
    assert_eq!(store.renew_lease(&ctx, &renewed, 1200, 100).await.unwrap(), None);
    let taken = store.acquire_lease(&ctx, "controller", "two", 1200, 100).await.unwrap().unwrap();
    assert_eq!(taken, lease("controller", "two", 3, 1300));
    store.assert_lease(&ctx, &taken, 1299).await.unwrap();
    assert_refused(store.assert_lease(&ctx, &taken, 1300).await, Code::NotReady);
}

#[tokio::test]
async fn a_released_lease_keeps_its_generation() {
    let Some(table) = Table::create().await else { return };
    let (ctx, store) = (Ctx::background(), store(&table));
    let held = store.acquire_lease(&ctx, "background", "one", 0, 60_000).await.unwrap().unwrap();
    // Releasing someone else's generation changes nothing.
    store.release_lease(&ctx, &lease("background", "one", 9, 0)).await.unwrap();
    store.assert_lease(&ctx, &held, 1).await.unwrap();
    store.release_lease(&ctx, &held).await.unwrap();
    assert_refused(store.assert_lease(&ctx, &held, 1).await, Code::NotReady);
    let next = store.acquire_lease(&ctx, "background", "two", 1, 60_000).await.unwrap().unwrap();
    assert_eq!(next.generation, held.generation + 1);
    // Another lease starts its own generations.
    let controller = store.acquire_lease(&ctx, "controller", "two", 1, 60_000).await.unwrap().unwrap();
    assert_eq!(controller.generation, 1);
}

#[tokio::test]
async fn one_controller_is_admitted_and_an_expired_generation_writes_nothing() {
    let Some(table) = Table::create().await else { return };
    let ctx = Ctx::background();
    let (first, second) = (store(&table), store(&table));
    let leases = tokio::try_join!(
        first.acquire_lease(&ctx, "controller", "one", 100, 100),
        second.acquire_lease(&ctx, "controller", "two", 100, 100),
    );
    let (winner, loser, old) = match leases.unwrap() {
        (Some(lease), None) => (first, second, lease),
        (None, Some(lease)) => (second, first, lease),
        both => panic!("{both:?}, not exactly one"),
    };
    let next = loser.acquire_lease(&ctx, "controller", "replacement", 201, 100).await.unwrap().unwrap();
    assert_eq!(next.generation, old.generation + 1);
    let holder = (Arc::downgrade(&winner), old.clone());
    winner.set_lease_guard(Some(guard(move |ctx| {
        let (store, lease) = holder.clone();
        async move { store.upgrade().unwrap().assert_lease(&ctx, &lease, 202).await }
    })));
    assert_refused(put(&winner, &ctx, Kind::Users, &user("0"), 0).await, Code::NotReady);
    assert!(loser.get(&ctx, Kind::Users, "owner").await.unwrap().is_none());
    // The stale holder's release does not end the replacement's lease.
    winner.set_lease_guard(None);
    winner.release_lease(&ctx, &old).await.unwrap();
    loser.assert_lease(&ctx, &next, 202).await.unwrap();
}

#[tokio::test]
async fn the_lease_guard_refuses_a_write_whose_lease_was_lost_before_its_commit() {
    let Some(table) = Table::create().await else { return };
    let (ctx, store) = (Ctx::background(), store(&table));
    assert_refused(store.assert_control(&ctx).await, Code::NotReady);
    let lease = store.acquire_lease(&ctx, "controller", "pass", 0, 100).await.unwrap().unwrap();
    let now = Arc::new(AtomicI64::new(50));
    let holder = (Arc::downgrade(&store), lease.clone(), now.clone());
    store.set_lease_guard(Some(guard(move |ctx| {
        let (store, lease, now) = holder.clone();
        async move { store.upgrade().unwrap().assert_lease(&ctx, &lease, now.load(Ordering::Relaxed)).await }
    })));
    store.assert_control(&ctx).await.unwrap();
    put(&store, &ctx, Kind::Users, &user("0"), 0).await.unwrap();
    // The guard runs again before the commit: a lease lost during the operation refuses the whole transaction.
    let (writer, now) = (&store, &now);
    let late = atomic(&**writer, &ctx, |ctx| async move {
        let current = writer.require(&ctx, Kind::Users, "owner").await?;
        writer.put(&ctx, Kind::Users, with(&current, "name", "late"), revision_of(&current)).await?;
        now.store(100, Ordering::Relaxed);
        Ok(())
    });
    assert_refused(late.await, Code::NotReady);
    assert_eq!(owner(&store).await, "0");
    // Lease operations do not depend on the guard they feed.
    assert_eq!(store.renew_lease(&ctx, &lease, 100, 100).await.unwrap(), None);
    assert!(store.acquire_lease(&ctx, "controller", "next", 100, 100).await.unwrap().is_some());
    store.assert_control(&ctx).await.unwrap_err();
    now.store(0, Ordering::Relaxed);
    store.set_lease_guard(Some(guard(|_| async { Ok(()) })));
    store.assert_control(&ctx).await.unwrap();
    store.stop_admission();
    assert_refused(store.assert_control(&ctx).await, Code::NotReady);
}

/// A step's check that records its name and then answers.
fn check(name: &'static str, order: &Arc<Mutex<Vec<&'static str>>>, refuses: bool) -> Guard {
    let order = order.clone();
    guard(move |_| {
        order.lock().unwrap().push(name);
        async move { if refuses { Err(err!("superseded")) } else { Ok(()) } }
    })
}

#[tokio::test]
async fn the_checks_of_a_step_run_from_the_outermost_inside_every_guarded_transaction() {
    let Some(table) = Table::create().await else { return };
    let (ctx, store) = (Ctx::background(), store(&table));
    let order = Arc::new(Mutex::new(Vec::new()));
    let narrower =
        within_narrower_step(&within_step(&ctx, check("step", &order, false)), check("part", &order, false));
    put(&store, &narrower, Kind::Users, &user("0"), 0).await.unwrap();
    assert_eq!(std::mem::take(&mut *order.lock().unwrap()), ["step", "part"]);
    let refusing = within_step(&ctx, check("step", &order, true));
    for step in [&refusing, &within_narrower_step(&refusing, check("part", &order, false))] {
        let refused = put(&store, step, Kind::Users, &user("1"), 1).await;
        assert_eq!(refused.unwrap_err().to_string(), "superseded");
    }
    assert_eq!(std::mem::take(&mut *order.lock().unwrap()), ["step", "step"]);
    assert_eq!(owner(&store).await, "0");
    // Work outside the step and the store's own lease transactions skip its check.
    put(&store, &outside_step(&refusing), Kind::Users, &user("1"), 1).await.unwrap();
    assert!(store.acquire_lease(&refusing, "controller", "one", 0, 100).await.unwrap().is_some());
    assert!(order.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_late_step_writes_nothing_once_a_new_conductor_was_recorded_after_its_check() {
    let Some(table) = Table::create().await else { return };
    let ctx = Ctx::background();
    let (late, dispatcher) = (store(&table), store(&table));
    // The document stands in for a run, whose conductor is its `name`.
    put(&late, &ctx, Kind::Users, &user("conductor-old"), 0).await.unwrap();
    let shared = (late.clone(), dispatcher.clone(), Arc::new(AtomicBool::new(false)));
    let conducts = guard(move |ctx| {
        let (late, dispatcher, superseded) = shared.clone();
        async move {
            // Read in the late step's transaction.
            if name_of(&late.require(&ctx, Kind::Users, "owner").await?) != "conductor-old" {
                return fail(Code::Conflict);
            }
            if !superseded.swap(true, Ordering::Relaxed) {
                // Another process records a new conductor while the late step's transaction is open.
                put(&dispatcher, &Ctx::background(), Kind::Users, &user("conductor-new"), 1).await?;
            }
            Ok(())
        }
    });
    let (writer, step) = (&late, within_step(&ctx, conducts));
    let refused = atomic(&**writer, &step, |ctx| async move {
        let run = writer.require(&ctx, Kind::Users, "owner").await?;
        writer.put(&ctx, Kind::Users, with(&run, "name", "late-result"), revision_of(&run)).await
    });
    assert_refused(refused.await, Code::Conflict);
    assert_eq!(owner(&dispatcher).await, "conductor-new");
}
