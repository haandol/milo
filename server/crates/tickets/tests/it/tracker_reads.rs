//! The tracker reads a dispatcher pass runs beside its ticks.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use base::Result;
use cstore::{Run, RunKind, RunStatus, WorkRequest};
use ctx::Ctx;
use platform::StateStore;
use records::listed;
use store::{Boxed, Transactions};
use tickets::{
    ClaimPick, Intake, LANDING_MS, PassReads, ReadKind, ReadSession, TICKET_READ_MS, TicketReconciliation,
    TrackerReads,
};
use work_domain::tickets::ticket_key;

use crate::reconciliation_calls::NotedRuns;
use crate::recording::{Case, World};
use crate::scripted::{Gate, TICKET, lost_label, scripted, soon, unavailable};

const INTERVAL_MS: i64 = 60_000;

/// A dispatcher pass of two minutes whose projects are read every minute, and after which no pass is scheduled.
struct Pass {
    is_periodic: bool,
    until: i64,
    /// Whether it holds the lease that what its reads landed is written under.
    is_leased: AtomicBool,
}

#[async_trait]
impl PassReads for Pass {
    fn is_periodic(&self) -> bool {
        self.is_periodic
    }

    fn until(&self) -> i64 {
        self.until
    }

    fn next_pass_at(&self) -> Option<i64> {
        None
    }

    async fn interval_ms(&self, _: &Ctx, _: &str) -> Result<f64> {
        Ok(INTERVAL_MS as f64)
    }

    async fn leased(&self, _: &Ctx) -> Result<bool> {
        Ok(self.is_leased.load(Ordering::SeqCst))
    }
}

fn scheduled(world: &World, is_leased: bool) -> Arc<Pass> {
    Arc::new(Pass { is_periodic: true, until: world.time.now() + 120_000, is_leased: is_leased.into() })
}

fn reads_of(world: &World) -> Arc<TrackerReads> {
    let context = &world.context;
    let reconciliation = TicketReconciliation::new(context.clone(), Arc::new(NotedRuns::default()));
    let intake = Intake::new(context.clone(), None);
    Arc::new(TrackerReads::new(context.clone(), Arc::new(intake), Arc::new(reconciliation)))
}

/// Waits until the session is as the test needs it, looking again each time something lands or a read ends.
async fn until(session: &ReadSession, is_reached: impl Fn(&ReadSession) -> bool) {
    soon(async {
        loop {
            let signal = session.signal();
            if is_reached(session) {
                return;
            }
            signal.await;
            // The signal ends at once while the session is due: let the reads go on.
            tokio::task::yield_now().await;
        }
    })
    .await;
}

async fn until_landed(session: &ReadSession) {
    until(session, |session| session.is_due() && !session.is_busy()).await;
}

async fn until_idle(session: &ReadSession) {
    until(session, |session| !session.is_busy()).await;
}

async fn wake_at(world: &World, session: &ReadSession) -> Option<i64> {
    session.wake_at(&world.ctx).await.unwrap()
}

/// A scheduled pass starts each due read without waiting for its answer, one at a time, and what it read is written as
/// it lands under the pass's lease. The changed work wants a tick.
#[tokio::test]
async fn a_due_read_is_sent_without_waiting_for_its_answer() {
    let case = lost_label();
    let Some((world, tracker)) = scripted(case, |store| store).await else { return };
    let gate = Gate::closed();
    tracker.behind(&gate);
    let now = world.time.now();
    let session = reads_of(&world).open(scheduled(&world, true));
    session.start(&world.ctx).await.unwrap();
    assert!(session.is_busy() && !session.is_due(), "the tracker has not answered");
    session.start(&world.ctx).await.unwrap();
    let timeouts: Vec<_> = tracker.reads().into_iter().map(|read| read.timeout_ms).collect();
    assert_eq!(timeouts, [Some(TICKET_READ_MS)]);
    // The read ends by its deadline at the latest, and the pass wakes for it shortly after.
    assert_eq!(wake_at(&world, &session).await, Some(now + TICKET_READ_MS + LANDING_MS / 2));

    gate.open();
    until_landed(&session).await;
    world.expect_state(case.after).await;
    assert_eq!(wake_at(&world, &session).await, Some(now), "due");
    assert!(!session.apply(&world.ctx).await, "the read was written under the pass's own lease");
    // The next read is due once an interval passed since this one began; the pass waits for none that comes later.
    for (after_ms, wakes) in [(0, false), (INTERVAL_MS - 1, false), (INTERVAL_MS, true)] {
        world.time.set(now + after_ms);
        assert_eq!(wake_at(&world, &session).await, wakes.then_some(now + after_ms), "after {after_ms} ms");
    }
}

/// What lands while the pass holds no lease waits for its next tick, which has it written under its own.
#[tokio::test]
async fn what_lands_without_the_lease_waits_for_a_tick() {
    let case = lost_label();
    let Some((world, _)) = scripted(case, |store| store).await else { return };
    let session = reads_of(&world).open(scheduled(&world, false));
    session.start(&world.ctx).await.unwrap();
    until(&session, ReadSession::is_due).await;
    world.expect_state(case.before).await;
    assert!(session.apply(&world.ctx).await, "nothing waited for the tick");
    until_idle(&session).await;
    world.expect_state(case.after).await;
    assert!(!session.apply(&world.ctx).await, "written twice");
}

/// A closed session writes nothing of what it read, and the next pass reads at once what was let go.
#[tokio::test]
async fn a_closed_session_writes_nothing_it_read() {
    let case = lost_label();
    let Some((world, tracker)) = scripted(case, |store| store).await else { return };
    let gate = Gate::closed();
    tracker.behind(&gate);
    let (reads, pass) = (reads_of(&world), scheduled(&world, true));
    let session = reads.open(pass.clone());
    session.start(&world.ctx).await.unwrap();
    session.close();
    assert!(session.is_ended() && !session.is_busy());
    let is_let_go = session.signal();
    gate.open();
    soon(is_let_go).await;
    session.drain().await;
    assert!(!session.is_due() && !session.apply(&world.ctx).await, "a closed session is still at work");
    world.expect_state(case.before).await;

    let next = reads.open(pass);
    next.start(&world.ctx).await.unwrap();
    until_idle(&next).await;
    assert_eq!(tracker.reads().len(), 2);
    world.expect_state(case.after).await;
}

/// A session closed while a read waits for a tick drops what the read brought back.
#[tokio::test]
async fn closing_a_session_drops_what_waits_for_a_tick() {
    let case = lost_label();
    let Some((world, _)) = scripted(case, |store| store).await else { return };
    let session = reads_of(&world).open(scheduled(&world, false));
    session.start(&world.ctx).await.unwrap();
    until(&session, ReadSession::is_due).await;
    session.close();
    soon(session.signal()).await;
    assert!(!session.apply(&world.ctx).await);
    world.expect_state(case.before).await;
}

/// The queued work of the ticket's request.
async fn queued_work(world: &World, case: &Case) -> Run {
    let logical_key = ticket_key(&case.arg("connectionId"), TICKET);
    let requests = listed::<WorkRequest>(&world.ctx, &*world.context.store, None).await.unwrap();
    let request =
        requests.into_iter().map(|request| request.value).find(|request| request.logical_key == logical_key);
    let WorkRequest { id, project_id, .. } = request.expect("the ticket's request");
    Run {
        id: "queued-run".to_owned(),
        project_id,
        request_id: Some(id),
        ..Run::new(RunKind::Change, RunStatus::Queued)
    }
}

/// Ticket work a claim picks keeps its place while a read of its ticket sent after the pick is under way, and is claimed
/// once that landed. While a read of its connection failed within its project's interval it keeps no place.
#[tokio::test]
async fn a_claim_waits_for_a_read_of_the_ticket_sent_after_its_pick() {
    let case = lost_label();
    let Some((world, tracker)) = scripted(case, |store| store).await else { return };
    let ctx = &world.ctx;
    let run = queued_work(&world, case).await;
    let without_ticket = Run { request_id: None, ..run.clone() };
    let is_failing = Arc::new(AtomicBool::new(false));
    tracker.before({
        let is_failing = is_failing.clone();
        move |_| {
            let is_failing = is_failing.load(Ordering::SeqCst);
            async move { if is_failing { unavailable() } else { Ok(()) } }
        }
    });
    let notified = Pass { is_periodic: false, until: world.time.now() + 120_000, is_leased: true.into() };
    let session = reads_of(&world).open(Arc::new(notified));

    let mut claims = session.claims();
    assert_eq!(claims.pick(ctx, &without_ticket).await.unwrap(), ClaimPick::Claim);
    assert_eq!(claims.pick(ctx, &run).await.unwrap(), ClaimPick::Wait);
    claims.read(ctx).await.unwrap();
    until_landed(&session).await;
    let object_ids: Vec<_> = tracker.reads().into_iter().map(|read| read.object_ids).collect();
    assert_eq!(object_ids, [[TICKET]]);
    session.apply(ctx).await;
    assert_eq!(session.claims().pick(ctx, &run).await.unwrap(), ClaimPick::Claim, "the read landed");

    // Work a claim no longer picks gives its place up; picked again, only a read sent after that pick claims it.
    session.claims().read(ctx).await.unwrap();
    let mut claims = session.claims();
    assert_eq!(claims.pick(ctx, &run).await.unwrap(), ClaimPick::Wait, "picked again");
    is_failing.store(true, Ordering::SeqCst);
    claims.read(ctx).await.unwrap();
    until_landed(&session).await;
    session.apply(ctx).await;
    assert_eq!(session.claims().pick(ctx, &run).await.unwrap(), ClaimPick::Skip, "the read failed");
    world.time.set(world.time.now() + INTERVAL_MS);
    assert_eq!(session.claims().pick(ctx, &run).await.unwrap(), ClaimPick::Wait, "the interval passed");
}

/// A connection whose last answer landed just past the time a read may take is read again as one that took all of it: the
/// due read begins, and the pass does not wake for it at once again and again.
#[tokio::test]
async fn a_read_begins_whose_last_answer_took_longer_than_its_limit() {
    let case = lost_label();
    let Some((world, tracker)) = scripted(case, |store| store).await else { return };
    let gate = Gate::closed();
    tracker.behind(&gate);
    let reads = reads_of(&world);
    reads.answered(&case.arg("connectionId"), ReadKind::Reread, TICKET_READ_MS + 50);
    let session = reads.open(scheduled(&world, true));
    session.start(&world.ctx).await.unwrap();
    assert!(session.is_busy(), "the due read did not begin");
    assert!(wake_at(&world, &session).await.is_some_and(|at| at > world.time.now()));
    gate.open();
    until_idle(&session).await;
}

/// A read that panics ends like any other: the session is no longer busy with it, and the connection is read again at its
/// next interval.
#[tokio::test]
async fn a_read_that_panics_leaves_the_session() {
    let case = lost_label();
    let Some((world, tracker)) = scripted(case, |store| store).await else { return };
    tracker.before(|_| async { panic!("the tracker's connector is at fault") });
    let session = reads_of(&world).open(scheduled(&world, true));
    soon(session.start(&world.ctx)).await.unwrap();
    until_idle(&session).await;
    world.expect_state(case.before).await;
    tracker.before(|_| async { Ok(()) });
    world.time.set(world.time.now() + INTERVAL_MS);
    session.start(&world.ctx).await.unwrap();
    until_idle(&session).await;
    assert_eq!(tracker.reads().len(), 2);
}

/// Marks the context of a tick.
#[derive(Clone, Copy)]
struct Tick;

/// Notes of each transaction whether it runs in a tick.
struct Observed {
    store: Arc<dyn StateStore>,
    in_ticks: Arc<Mutex<Vec<bool>>>,
}

impl StateStore for Observed {
    fn inner(&self) -> &dyn StateStore {
        &*self.store
    }
}

impl Transactions for Observed {
    fn atomic_dyn<'a>(
        &'a self,
        ctx: &'a Ctx,
        operation: &'a (dyn Fn(Ctx) -> Boxed<'a, Result<()>> + Send + Sync),
    ) -> Boxed<'a, Result<()>> {
        let is_in_tick = ctx.value::<Tick>().is_some();
        self.in_ticks.lock().unwrap_or_else(PoisonError::into_inner).push(is_in_tick);
        self.store.atomic_dyn(ctx, operation)
    }
}

/// A read's writes go through the context of whoever holds the lease they are made under: the tick that gives the turn,
/// or the read's own, which goes on after the one it was started with was cancelled.
#[tokio::test]
async fn a_read_writes_under_the_lease_it_was_given() {
    let case = lost_label();
    for is_leased in [true, false] {
        let in_ticks = Arc::new(Mutex::new(Vec::new()));
        let observed = |store| Arc::new(Observed { store, in_ticks: in_ticks.clone() }) as Arc<dyn StateStore>;
        let Some((world, tracker)) = scripted(case, observed).await else { return };
        let gate = Gate::closed();
        tracker.behind(&gate);
        let session = reads_of(&world).open(scheduled(&world, is_leased));
        let (started_with, started) = world.ctx.with_cancel();
        session.start(&started_with).await.unwrap();
        started.cancel();
        gate.open();
        until(&session, ReadSession::is_due).await;
        assert_eq!(session.apply(&world.ctx.with_value(Tick)).await, !is_leased);
        until_idle(&session).await;
        world.expect_state(case.after).await;
        assert_eq!(*in_ticks.lock().unwrap(), [!is_leased], "leased: {is_leased}");
    }
}
