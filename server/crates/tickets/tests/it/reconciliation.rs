//! What the ticket reconciliation does around the reads: removals, writes that fail, bounds, connections side by side and
//! the interval between reads.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use base::Result;
use ctx::Ctx;
use domain::Code;
use platform::StateStore;
use records::{required, stored_object};
use replaytest::HookCalls;
use store::{Boxed, Kind, Transactions, atomic};
use tickets::{AppliedRead, Pending, Removals, TicketReconciliation};
use tokio::sync::watch;
use work_domain::tickets::ticket_key;

use crate::reconciliation_calls::NotedRuns;
use crate::recording::{Case, RECONCILIATION, World};
use crate::scripted::{TICKET, deleted_ticket, held_requests, lost_label, scripted, soon, unavailable};

fn reconciliation_of(world: &World) -> (TicketReconciliation, HookCalls) {
    let runs = NotedRuns::default();
    let calls = runs.0.clone();
    (TicketReconciliation::new(world.context.clone(), Arc::new(runs)), calls)
}

fn all_pending(pending: &Pending) -> Vec<String> {
    pending.ids.clone()
}

/// Checks that the store holds what the recorded read left, its audit entries included, and that the log is the recorded.
async fn expect_as_recorded(world: &World, case: &Case) {
    let (ids, mut differences) = world.compared_with(&RECONCILIATION.records(case.after)).await;
    differences.extend(world.audit_difference(&ids, &case.audits).await);
    assert!(differences.is_empty(), "{}", differences.join("\n"));
    assert_eq!(world.logs(), case.logs());
}

/// A removal the tracker reports holds the ticket's work exactly as a read that no longer finds the ticket, without a
/// read; one of a ticket without work changes nothing.
#[tokio::test]
async fn a_removal_holds_as_a_read_that_no_longer_finds_the_ticket() {
    let case = deleted_ticket();
    let Some((world, tracker)) = scripted(case, |store| store).await else { return };
    let (reconciliation, _) = reconciliation_of(&world);
    let connection_id = case.arg("connectionId");
    reconciliation.removed(&world.ctx, &connection_id, "a ticket without work").await.unwrap();
    world.expect_state(case.before).await;
    reconciliation.removed(&world.ctx, &connection_id, TICKET).await.unwrap();
    assert_eq!(tracker.reads(), []);
    expect_as_recorded(&world, case).await;
}

/// Refuses every transaction, as when another writer came first or the lease was lost.
struct Refusing(Arc<dyn StateStore>);

impl StateStore for Refusing {
    fn inner(&self) -> &dyn StateStore {
        &*self.0
    }
}

impl Transactions for Refusing {
    fn atomic_dyn<'a>(
        &'a self,
        _: &'a Ctx,
        _: &'a (dyn Fn(Ctx) -> Boxed<'a, Result<()>> + Send + Sync),
    ) -> Boxed<'a, Result<()>> {
        Box::pin(async { Err(Code::Conflict.into()) })
    }
}

/// A ticket whose judgement cannot be written, because authority or the lease was lost or a request changed meanwhile, is
/// not settled, and its requests and runs stay as they were. Nothing fails: the next interval reads again.
#[tokio::test]
async fn a_judgement_that_cannot_be_written_changes_nothing() {
    let case = lost_label();
    let Some((world, tracker)) = scripted(case, |store| Arc::new(Refusing(store))).await else { return };
    let (reconciliation, runs) = reconciliation_of(&world);
    let connection_id = case.arg("connectionId");
    let read = reconciliation.read(&world.ctx, &connection_id, all_pending, None, || {}).await.unwrap();
    let applied = reconciliation.apply_read(&world.ctx, &read.expect("a read")).await.unwrap();
    assert_eq!(applied, AppliedRead { count: 1, settled: Vec::new(), changed: false });
    assert_eq!(tracker.reads().len(), 1);
    assert_eq!(runs.all(), [""; 0]);
    world.expect_state(case.before).await;
    assert_eq!(reconciliation.reconcile(&world.ctx, &connection_id).await.unwrap(), 1);
}

/// A read past its bound sends no request and changes nothing: it is logged as the tracker being unavailable, and the
/// caller is not told that it was sent. A bound still ahead is the read's time.
#[tokio::test]
async fn a_read_past_its_bound_sends_nothing() {
    let case = lost_label();
    let Some((world, tracker)) = scripted(case, |store| store).await else { return };
    let (reconciliation, _) = reconciliation_of(&world);
    let (connection_id, now) = (case.arg("connectionId"), world.time.now());
    let mut is_sent = false;
    let read = reconciliation.read(&world.ctx, &connection_id, all_pending, Some(now), || is_sent = true).await;
    assert!(read.unwrap().is_none());
    assert!(!is_sent);
    assert_eq!(tracker.reads(), []);
    let logs = world.logs();
    let [log] = &*logs else { panic!("{} log entries", logs.len()) };
    assert!(log.contains(r#""event":"ticket.refresh_failed""#), "{log}");
    assert!(log.contains(r#""code":"provider_unavailable""#), "{log}");
    world.expect_state(case.before).await;

    let until = Some(now + 5_000);
    let read = reconciliation.read(&world.ctx, &connection_id, all_pending, until, || is_sent = true).await;
    assert!(read.unwrap().is_some());
    assert!(is_sent);
    let timeouts: Vec<_> = tracker.reads().into_iter().map(|read| read.timeout_ms).collect();
    assert_eq!(timeouts, [Some(5_000)]);
}

/// Tells each time a transaction ended.
struct Announced {
    store: Arc<dyn StateStore>,
    ended: Arc<watch::Sender<()>>,
}

impl StateStore for Announced {
    fn inner(&self) -> &dyn StateStore {
        &*self.store
    }
}

impl Transactions for Announced {
    fn atomic_dyn<'a>(
        &'a self,
        ctx: &'a Ctx,
        operation: &'a (dyn Fn(Ctx) -> Boxed<'a, Result<()>> + Send + Sync),
    ) -> Boxed<'a, Result<()>> {
        Box::pin(async move {
            let ended = self.store.atomic_dyn(ctx, operation).await;
            self.ended.send_replace(());
            ended
        })
    }
}

/// Stores a second connection of the recorded one's project, with a copy of the ticket's requests under it.
async fn second_connection(world: &World, connection_id: &str) -> String {
    const ID: &str = "second-connection";
    let store = &*world.store;
    let copied = atomic(store, &world.ctx, |ctx| async move {
        let connection = stored_object(&ctx, store, Kind::EventConnections, connection_id).await?;
        let connection = connection.expect("the connection").with("id", ID).with("revision", 0);
        store.put(&ctx, Kind::EventConnections, connection.to_json().into(), 0).await?;
        for request in records::listed::<cstore::WorkRequest>(&ctx, store, None).await? {
            if request.value.logical_key != ticket_key(connection_id, TICKET) {
                continue;
            }
            let id = format!("{ID}-{}", request.value.id);
            let copy = request.object().clone().with("id", id).with("revision", 0);
            let copy = copy.with("logicalKey", ticket_key(ID, TICKET));
            store.put(&ctx, Kind::Requests, copy.to_json().into(), 0).await?;
        }
        Ok(())
    });
    copied.await.unwrap();
    required::<cstore::EventConnection>(&world.ctx, store, ID).await.unwrap().value.id
}

/// The connections are read side by side, each read judged as it lands: the connection asked first answers only once the
/// other's hold is written, which one read after the other would never come to.
#[tokio::test]
async fn a_connection_that_has_not_answered_delays_no_other() {
    let case = lost_label();
    let ended = Arc::new(watch::Sender::new(()));
    let announced = |store| Arc::new(Announced { store, ended: ended.clone() }) as Arc<dyn StateStore>;
    let Some((world, tracker)) = scripted(case, announced).await else { return };
    let first = case.arg("connectionId");
    let second = second_connection(&world, &first).await;
    let is_asked = Arc::new(AtomicBool::new(false));
    tracker.before({
        let (store, connections) = (world.store.clone(), [first.clone(), second.clone()]);
        move |connection_id| {
            let (is_first, store, mut ended) =
                (!is_asked.swap(true, Ordering::SeqCst), store.clone(), ended.subscribe());
            let other = connections.iter().find(|id| **id != connection_id).expect("the other connection").clone();
            async move {
                let is_other_held = async {
                    while held_requests(&*store, &other).await == 0 {
                        ended.changed().await.expect("the store");
                    }
                };
                if is_first {
                    soon(is_other_held).await;
                }
                Ok(())
            }
        }
    });
    let (reconciliation, _) = reconciliation_of(&world);
    reconciliation.reconcile_all(&world.ctx).await.unwrap();
    assert_eq!(tracker.reads().len(), 2);
    assert_eq!(held_requests(&*world.store, &first).await, 1);
    assert_eq!(held_requests(&*world.store, &second).await, 1);
}

/// A connection is read again once its project's interval passed since this process last read it. A process that starts
/// afresh reads at once, and the hold the one before it wrote stays.
#[tokio::test]
async fn each_connection_is_read_at_its_interval_in_this_process() {
    let case = lost_label();
    let Some((world, tracker)) = scripted(case, |store| store).await else { return };
    let (reconciliation, _) = reconciliation_of(&world);
    let read_at = world.time.now();
    for (after_ms, reads) in [(0, 1), (0, 1), (59_999, 1), (60_000, 2)] {
        world.time.set(read_at + after_ms);
        reconciliation.reconcile_all(&world.ctx).await.unwrap();
        assert_eq!(tracker.reads().len(), reads, "{after_ms} ms after the first");
        if after_ms == 0 {
            world.expect_state(case.after).await;
        }
    }
    let (restarted, _) = reconciliation_of(&world);
    restarted.reconcile_all(&world.ctx).await.unwrap();
    assert_eq!(tracker.reads().len(), 3);
    assert_eq!(held_requests(&*world.store, &case.arg("connectionId")).await, 1);
}

/// A connection that cannot be read keeps no other from being read, and is tried again at the next interval.
#[tokio::test]
async fn a_failed_read_changes_nothing_until_the_next_interval() {
    let case = lost_label();
    let Some((world, tracker)) = scripted(case, |store| store).await else { return };
    tracker.before(|_| async { unavailable() });
    let (reconciliation, _) = reconciliation_of(&world);
    reconciliation.reconcile_all(&world.ctx).await.unwrap();
    reconciliation.reconcile_all(&world.ctx).await.unwrap();
    assert_eq!(tracker.reads().len(), 1);
    world.expect_state(case.before).await;
    tracker.before(|_| async { Ok(()) });
    world.time.set(world.time.now() + 60_000);
    reconciliation.reconcile_all(&world.ctx).await.unwrap();
    assert_eq!(held_requests(&*world.store, &case.arg("connectionId")).await, 1);
}
