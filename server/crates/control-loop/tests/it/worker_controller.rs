//! The resident worker's controller over an in-memory lease and, where the lease is shared, the canonical store.

use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use base::{Result, system_now};
use control_loop::{
    ControllerSeams, ControllerStore, ControllerTimes, ControllerWork, LEASE_NAME, Status, WorkerController,
};
use ctx::Ctx;
use domain::Code;
use platform::random_uuid;
use store::{Guard, Lease};
use storetest::Table;
use tokio::sync::{oneshot, watch};
use tokio::time::Instant;

use crate::support::{Broken, code};

/// Long enough to keep the timers out of a test's counts.
const NEVER: Duration = Duration::from_secs(3_600);

fn quiet() -> ControllerTimes {
    ControllerTimes { tick: NEVER, renew: NEVER, ..ControllerTimes::default() }
}

/// Keeps one lease as the store does: an acquisition takes the next generation unless another owner holds it unexpired,
/// and renewals and checks need the current generation unexpired.
#[derive(Default)]
struct FakeStore(Mutex<Kept>);

#[derive(Default)]
struct Kept {
    lease: Option<Lease>,
    guard: Option<Guard>,
    /// How often admission was stopped.
    stops: usize,
    /// The owners of the acquisitions.
    acquired: Vec<String>,
    renewals: usize,
    releases: usize,
    /// What the next acquisition waits for and answers.
    acquisition: Option<oneshot::Receiver<Lease>>,
    /// Whether the next renewal finds the lease lost.
    loses_renewal: bool,
    /// What the answer of the next renewal waits for.
    renewal: Option<oneshot::Receiver<()>>,
}

impl FakeStore {
    fn kept(&self) -> MutexGuard<'_, Kept> {
        self.0.lock().unwrap()
    }

    /// Checks a write as the store does.
    async fn admit(&self) -> Result<()> {
        let guard = self.kept().guard.clone().expect("an installed guard");
        guard(Ctx::background()).await
    }
}

#[async_trait]
impl ControllerStore for FakeStore {
    async fn acquire_lease(
        &self,
        _: &Ctx,
        name: &str,
        owner: &str,
        now: i64,
        duration: i64,
    ) -> Result<Option<Lease>> {
        let waiting = {
            let mut kept = self.kept();
            kept.acquired.push(owner.to_owned());
            kept.acquisition.take()
        };
        if let Some(acquisition) = waiting {
            return Ok(Some(acquisition.await.expect("an acquisition")));
        }
        let mut kept = self.kept();
        if kept.lease.as_ref().is_some_and(|lease| lease.expires_at > now && lease.owner != owner) {
            return Ok(None);
        }
        let generation = kept.lease.as_ref().map_or(1, |lease| lease.generation + 1);
        let lease = Lease { name: name.into(), owner: owner.into(), expires_at: now + duration, generation };
        kept.lease = Some(lease.clone());
        Ok(Some(lease))
    }

    async fn renew_lease(&self, _: &Ctx, lease: &Lease, now: i64, duration: i64) -> Result<Option<Lease>> {
        let (renewed, waiting) = {
            let mut kept = self.kept();
            kept.renewals += 1;
            let held = kept.lease.as_ref();
            let is_held = held.is_some_and(|held| held.generation == lease.generation && held.expires_at > now);
            if std::mem::take(&mut kept.loses_renewal) || !is_held {
                return Ok(None);
            }
            let renewed = Lease { expires_at: now + duration, ..lease.clone() };
            kept.lease = Some(renewed.clone());
            (renewed, kept.renewal.take())
        };
        if let Some(waiting) = waiting {
            waiting.await.expect("a renewal");
        }
        Ok(Some(renewed))
    }

    async fn release_lease(&self, _: &Ctx, lease: &Lease) -> Result<()> {
        let mut kept = self.kept();
        kept.releases += 1;
        if kept.lease.as_ref().is_some_and(|held| held.generation == lease.generation) {
            kept.lease = None;
        }
        Ok(())
    }

    async fn assert_lease(&self, _: &Ctx, lease: &Lease, now: i64) -> Result<()> {
        let kept = self.kept();
        let held = kept.lease.as_ref();
        let is_held = held.is_some_and(|held| held.generation == lease.generation && held.expires_at > now);
        if is_held { Ok(()) } else { Err(Broken.into()) }
    }

    fn set_lease_guard(&self, guard: Guard) {
        self.kept().guard = Some(guard);
    }

    fn stop_admission(&self) {
        self.kept().stops += 1;
    }
}

/// Counts what a test waits for.
#[derive(Clone)]
struct Count(Arc<watch::Sender<usize>>);

impl Default for Count {
    fn default() -> Count {
        Count(Arc::new(watch::Sender::new(0)))
    }
}

impl Count {
    fn add(&self) {
        self.0.send_modify(|count| *count += 1);
    }

    fn get(&self) -> usize {
        *self.0.borrow()
    }

    async fn reaches(&self, count: usize) {
        self.0.subscribe().wait_for(|now| *now >= count).await.expect("the count");
    }
}

/// A gate a call waits at while it is closed.
struct Gate(watch::Sender<bool>);

impl Default for Gate {
    fn default() -> Gate {
        Gate(watch::Sender::new(true))
    }
}

impl Gate {
    fn set_open(&self, is_open: bool) {
        self.0.send_replace(is_open);
    }

    async fn pass(&self) {
        self.0.subscribe().wait_for(|is_open| *is_open).await.expect("the gate");
    }
}

/// Counts its calls; recovery, ticks and the stop wait at their gates.
#[derive(Default)]
struct FakeWork {
    recoveries: Count,
    ticks: Count,
    stops: Count,
    closes: Count,
    recovery: Gate,
    ticking: Gate,
    stopping: Gate,
    fails: Mutex<Option<Failure>>,
}

#[derive(Clone, Copy)]
enum Failure {
    Error,
    Panic,
}

#[async_trait]
impl ControllerWork for FakeWork {
    async fn recover(&self, _: &Ctx) -> Result<()> {
        self.recoveries.add();
        self.recovery.pass().await;
        Ok(())
    }

    async fn tick(&self, _: &Ctx) -> Result<()> {
        self.ticks.add();
        self.ticking.pass().await;
        let fails = *self.fails.lock().unwrap();
        match fails {
            None => Ok(()),
            Some(Failure::Error) => Err(Broken.into()),
            Some(Failure::Panic) => panic!("a tick"),
        }
    }

    async fn stop(&self, _: &Ctx) -> Result<()> {
        self.stops.add();
        self.stopping.pass().await;
        Ok(())
    }

    async fn close(&self, _: &Ctx) -> Result<()> {
        self.closes.add();
        Ok(())
    }
}

/// A controller with what it works over.
struct Scene {
    store: Arc<FakeStore>,
    work: Arc<FakeWork>,
    /// The callers that joined an operation in flight.
    joined: Count,
    controller: Arc<WorkerController>,
}

fn scene(times: ControllerTimes) -> Scene {
    let (store, work, joined) = (Arc::<FakeStore>::default(), Arc::<FakeWork>::default(), Count::default());
    let joins = joined.clone();
    let seams = ControllerSeams { joined: Box::new(move || joins.add()), ..ControllerSeams::default() };
    let controller = WorkerController::with_seams(store.clone(), work.clone(), times, seams);
    Scene { store, work, joined, controller }
}

#[tokio::test]
async fn owners_are_made_on_a_wake_and_one_controller_runs() {
    let made = Arc::new(AtomicUsize::new(0));
    let seams = || {
        let made = made.clone();
        let new_owner = move || {
            made.fetch_add(1, SeqCst);
            random_uuid()
        };
        ControllerSeams { new_owner: Box::new(new_owner), ..ControllerSeams::default() }
    };
    let (store, work) = (Arc::<FakeStore>::default(), Arc::<FakeWork>::default());
    let first = WorkerController::with_seams(store.clone(), work.clone(), quiet(), seams());
    let second = WorkerController::with_seams(store.clone(), work.clone(), quiet(), seams());
    assert_eq!(made.load(SeqCst), 0);

    assert_eq!(first.wake().await, Status::Running);
    assert_eq!(second.wake().await, Status::Standby);

    assert_eq!(made.load(SeqCst), 2);
    let owners: HashSet<String> = store.kept().acquired.iter().cloned().collect();
    assert_eq!(owners.len(), 2);
    assert_eq!(work.recoveries.get(), 1);
    first.close().await;
    second.close().await;
}

#[tokio::test]
async fn concurrent_wakes_recover_once_before_work_is_admitted() {
    let Scene { store, work, joined, controller } = scene(quiet());
    work.recovery.set_open(false);
    let wake = |controller: Arc<WorkerController>| tokio::spawn(async move { controller.wake().await });
    let first = wake(controller.clone());
    work.recoveries.reaches(1).await;
    let second = wake(controller.clone());
    joined.reaches(1).await;
    assert_eq!(work.ticks.get(), 0);

    work.recovery.set_open(true);
    assert_eq!((first.await.unwrap(), second.await.unwrap()), (Status::Running, Status::Running));
    controller.tick().await;
    assert_eq!((store.kept().acquired.len(), work.recoveries.get()), (1, 1));

    controller.close().await;
    assert_eq!(store.kept().releases, 1);
}

#[tokio::test]
async fn a_lost_renewal_drains_once_and_stays_stopped() {
    let Scene { store, work, controller, .. } = scene(quiet());
    controller.wake().await;
    store.kept().loses_renewal = true;

    controller.heartbeat().await;
    controller.close().await;

    assert_eq!((store.kept().stops, work.stops.get(), work.closes.get()), (1, 1, 1));
    assert_eq!(controller.wake().await, Status::Stopped);
    assert_eq!(code(store.admit().await), Some(Code::NotReady));
}

#[tokio::test]
async fn ticks_never_overlap_and_a_failed_one_stops_the_controller() {
    for failure in [Failure::Error, Failure::Panic] {
        let Scene { work, joined, controller, .. } = scene(quiet());
        work.ticking.set_open(false);
        controller.wake().await;
        // The wake's own tick is in flight; both calls join it.
        work.ticks.reaches(1).await;
        let tick = |controller: Arc<WorkerController>| tokio::spawn(async move { controller.tick().await });
        let ticks = [tick(controller.clone()), tick(controller.clone())];
        joined.reaches(2).await;
        assert_eq!(work.ticks.get(), 1);
        work.ticking.set_open(true);
        for tick in ticks {
            tick.await.unwrap();
        }
        assert_eq!(work.ticks.get(), 1);

        *work.fails.lock().unwrap() = Some(failure);
        controller.tick().await;
        controller.close().await;
        assert_eq!(controller.status(), Status::Stopped);
    }
}

#[tokio::test]
async fn an_acquisition_after_the_stop_is_released_without_work() {
    let Scene { store, work, controller, .. } = scene(quiet());
    let (acquire, acquisition) = oneshot::channel();
    store.kept().acquisition = Some(acquisition);
    let waking = tokio::spawn({
        let controller = controller.clone();
        async move { controller.wake().await }
    });
    while store.kept().acquired.is_empty() {
        tokio::task::yield_now().await;
    }
    let closing = tokio::spawn({
        let controller = controller.clone();
        async move { controller.close().await }
    });
    work.closes.reaches(1).await;
    assert_eq!(controller.status(), Status::Stopped);

    let expires_at = system_now() + 60_000;
    let late = Lease { name: LEASE_NAME.into(), owner: "late".into(), generation: 1, expires_at };
    acquire.send(late).expect("the acquisition waits");
    assert_eq!(waking.await.unwrap(), Status::Stopped);
    closing.await.unwrap();

    assert_eq!(store.kept().releases, 1);
    assert_eq!((work.recoveries.get(), work.ticks.get()), (0, 0));
}

#[tokio::test(start_paused = true)]
async fn a_shutdown_is_bounded_and_fences_unfinished_work() {
    let bound = ControllerTimes::default().shutdown;
    assert_eq!(bound, Duration::from_secs(30));
    let Scene { store, work, controller, .. } = scene(quiet());
    work.stopping.set_open(false);
    controller.wake().await;

    let began = Instant::now();
    controller.close().await;

    assert_eq!(began.elapsed(), bound);
    assert_eq!(controller.status(), Status::Stopped);
    assert_eq!(code(store.admit().await), Some(Code::NotReady));
}

/// The drain gave the lease up at its bound, so the stopped controller holds none again and its guard refuses without
/// asking the store.
#[tokio::test(start_paused = true)]
async fn a_renewal_answered_after_the_drain_takes_no_lease_up_again() {
    let Scene { store, controller, .. } = scene(quiet());
    controller.wake().await;
    let (answer, renewal) = oneshot::channel();
    store.kept().renewal = Some(renewal);
    let renewing = tokio::spawn({
        let controller = controller.clone();
        async move { controller.heartbeat().await }
    });
    while store.kept().renewals == 0 {
        tokio::task::yield_now().await;
    }
    controller.close().await;
    assert_eq!(store.kept().releases, 1);

    answer.send(()).expect("the renewal waits");
    renewing.await.unwrap();

    assert_eq!(code(store.admit().await), Some(Code::NotReady));
    assert_eq!(controller.status(), Status::Stopped);
}

#[tokio::test(start_paused = true)]
async fn a_running_controller_ticks_and_renews_at_their_intervals() {
    let times = ControllerTimes::default();
    let Scene { store, work, controller, .. } = scene(times);
    controller.wake().await;
    work.ticks.reaches(1).await;

    // A tick that takes longer than its interval delays the next, and the ticks missed meanwhile are one.
    let began = Instant::now();
    work.ticking.set_open(false);
    work.ticks.reaches(2).await;
    assert_eq!(began.elapsed(), times.tick);
    tokio::time::sleep(times.tick * 5 / 2).await;
    assert_eq!(work.ticks.get(), 2);
    work.ticking.set_open(true);
    work.ticks.reaches(4).await;
    assert_eq!(began.elapsed(), times.tick * 4);

    tokio::time::sleep_until(began + times.renew + times.tick / 2).await;
    assert_eq!(store.kept().renewals, 1);
    controller.close().await;
    let ticks = work.ticks.get();
    tokio::time::sleep(times.renew * 2).await;
    assert_eq!((work.ticks.get(), store.kept().renewals), (ticks, 1));
}

#[tokio::test]
async fn the_guard_of_a_dropped_controller_still_refuses() {
    let Scene { store, controller, .. } = scene(quiet());
    let held = Arc::downgrade(&controller);
    drop(controller);
    assert!(held.upgrade().is_none());
    assert_eq!(code(store.admit().await), Some(Code::NotReady));
}

#[tokio::test]
async fn controllers_share_the_durable_lease() {
    let Some(table) = Table::create().await else { return };
    let ctx = &Ctx::background();
    let stores = [apitest::store(&table), apitest::store(&table)];
    let [first, second] =
        stores.each_ref().map(|store| WorkerController::new(store.clone(), Arc::<FakeWork>::default(), quiet()));
    let [first_store, second_store] = &stores;

    assert_eq!(first.wake().await, Status::Running);
    assert_eq!(second.wake().await, Status::Standby);
    first_store.assert_control(ctx).await.expect("the running controller admits");
    assert_eq!(code(second_store.assert_control(ctx).await), Some(Code::NotReady));

    first.close().await;
    assert_eq!(code(first_store.assert_control(ctx).await), Some(Code::NotReady));
    assert_eq!(first.status(), Status::Stopped);

    // The released lease lets the standby controller take over.
    assert_eq!(second.wake().await, Status::Running);
    second_store.assert_control(ctx).await.expect("the controller that took over admits");
    second.close().await;
}
