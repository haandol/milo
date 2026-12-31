//! The resident worker's controller, which owns the installation's durable controller lease and admits background work
//! only while it holds it.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use base::{Result, system_now};
use ctx::{CancelGuard, Ctx, Settled};
use domain::Code;
use futures::FutureExt;
use futures::future::{BoxFuture, Shared};
use platform::random_uuid;
use store::{Guard, Lease, Store, guard};
use tokio::time::{Instant, MissedTickBehavior, interval_at};

use crate::recovery::recovered;

/// The name of the controller lease.
pub const LEASE_NAME: &str = "controller";

/// The part of the canonical store a controller uses; each is [`Store`]'s method of the name.
#[async_trait]
pub trait ControllerStore: Send + Sync {
    async fn acquire_lease(
        &self,
        ctx: &Ctx,
        name: &str,
        owner: &str,
        now: i64,
        duration: i64,
    ) -> Result<Option<Lease>>;
    async fn renew_lease(&self, ctx: &Ctx, lease: &Lease, now: i64, duration: i64) -> Result<Option<Lease>>;
    async fn release_lease(&self, ctx: &Ctx, lease: &Lease) -> Result<()>;
    async fn assert_lease(&self, ctx: &Ctx, lease: &Lease, now: i64) -> Result<()>;
    fn set_lease_guard(&self, guard: Guard);
    fn stop_admission(&self);
}

#[async_trait]
impl ControllerStore for Store {
    async fn acquire_lease(
        &self,
        ctx: &Ctx,
        name: &str,
        owner: &str,
        now: i64,
        duration: i64,
    ) -> Result<Option<Lease>> {
        Store::acquire_lease(self, ctx, name, owner, now, duration).await
    }

    async fn renew_lease(&self, ctx: &Ctx, lease: &Lease, now: i64, duration: i64) -> Result<Option<Lease>> {
        Store::renew_lease(self, ctx, lease, now, duration).await
    }

    async fn release_lease(&self, ctx: &Ctx, lease: &Lease) -> Result<()> {
        Store::release_lease(self, ctx, lease).await
    }

    async fn assert_lease(&self, ctx: &Ctx, lease: &Lease, now: i64) -> Result<()> {
        Store::assert_lease(self, ctx, lease, now).await
    }

    fn set_lease_guard(&self, guard: Guard) {
        Store::set_lease_guard(self, Some(guard));
    }

    fn stop_admission(&self) {
        Store::stop_admission(self);
    }
}

/// The background work a controller runs while it holds the lease: recovery once before any admission, a periodic tick,
/// and the stop and close of shutdown, which run side by side.
#[async_trait]
pub trait ControllerWork: Send + Sync {
    async fn recover(&self, ctx: &Ctx) -> Result<()>;
    async fn tick(&self, ctx: &Ctx) -> Result<()>;
    async fn stop(&self, ctx: &Ctx) -> Result<()>;
    async fn close(&self, ctx: &Ctx) -> Result<()>;
}

/// What a controller is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// It holds the lease.
    Running,
    /// It has none: it was not woken yet, or another owner holds it.
    Standby,
    /// It stopped for good.
    Stopped,
}

/// The times of a controller.
#[derive(Clone, Copy, Debug)]
pub struct ControllerTimes {
    /// How long each acquisition or renewal holds the lease.
    pub lease: Duration,
    /// How often the work ticks while the controller runs.
    pub tick: Duration,
    /// How often the lease is renewed while the controller holds it.
    pub renew: Duration,
    /// Bounds the drain on close together with the release of the lease after it.
    pub shutdown: Duration,
}

impl Default for ControllerTimes {
    fn default() -> ControllerTimes {
        ControllerTimes {
            lease: Duration::from_secs(60),
            tick: Duration::from_secs(1),
            renew: Duration::from_secs(10),
            shutdown: Duration::from_secs(30),
        }
    }
}

/// What tests observe of a controller.
#[doc(hidden)]
pub struct ControllerSeams {
    /// Called when a caller joins an operation already in flight.
    pub joined: Box<dyn Fn() + Send + Sync>,
    /// Makes the lease owner.
    pub new_owner: Box<dyn Fn() -> Result<String> + Send + Sync>,
}

impl Default for ControllerSeams {
    fn default() -> ControllerSeams {
        ControllerSeams { joined: Box::new(|| ()), new_owner: Box::new(random_uuid) }
    }
}

/// One operation in flight, in a task of its own, that concurrent callers share.
type Flight<T> = Shared<BoxFuture<'static, T>>;

fn fly<T: Clone + Send + Sync + 'static>(work: impl Future<Output = T> + Send + 'static) -> Flight<T> {
    Settled::spawn(work).join().boxed().shared()
}

/// Owns the durable controller lease for a resident worker.
///
/// A wake is idempotent, and only a current durable lease permits admission or a canonical write: the guard the
/// controller installs on the store when it is made refuses every guarded transaction (`not_ready`) while it holds no
/// lease, and otherwise checks the lease against the store. The guard stays installed through draining and the lease's
/// release and after the controller is gone, so late work never becomes unguarded. Any failure of acquisition, recovery, a
/// tick or a renewal, a panic included, stops the controller for good; a stopped controller never runs again.
///
/// The lease, recovery, ticks and shutdown run in tasks of the controller's own, never in a caller's: a wake, tick or
/// heartbeat that callers share does not end because one of them went away. A drain that reaches its bound leaves
/// unfinished work running behind the guard, which refuses it once the lease is gone.
pub struct WorkerController {
    store: Arc<dyn ControllerStore>,
    work: Arc<dyn ControllerWork>,
    times: ControllerTimes,
    seams: ControllerSeams,
    /// Never ends.
    ctx: Ctx,
    /// Ends the timers.
    timers: (Ctx, CancelGuard),
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    lease: Option<Lease>,
    /// Made at the first wake, never before.
    owner: Option<String>,
    starting: Option<Flight<Status>>,
    ticking: Option<Flight<()>>,
    renewing: Option<Flight<()>>,
    /// The drain; the controller stopped once there is one.
    closing: Option<Flight<()>>,
}

impl WorkerController {
    /// A standby controller over the store, with its lease guard installed; nothing is acquired before the first wake.
    pub fn new(
        store: Arc<dyn ControllerStore>,
        work: Arc<dyn ControllerWork>,
        times: ControllerTimes,
    ) -> Arc<WorkerController> {
        WorkerController::with_seams(store, work, times, ControllerSeams::default())
    }

    #[doc(hidden)]
    pub fn with_seams(
        store: Arc<dyn ControllerStore>,
        work: Arc<dyn ControllerWork>,
        times: ControllerTimes,
        seams: ControllerSeams,
    ) -> Arc<WorkerController> {
        let ctx = Ctx::background();
        let timers = ctx.with_cancel();
        let state = Mutex::default();
        let controller = Arc::new(WorkerController { store, work, times, seams, ctx, timers, state });
        // The store owns its guard and the controller the store: a strong reference here would free neither.
        let holder = Arc::downgrade(&controller);
        controller.store.set_lease_guard(guard(move |ctx| {
            let holder = holder.upgrade();
            async move {
                let holder = holder.ok_or(Code::NotReady)?;
                let lease = holder.state().lease.clone().ok_or(Code::NotReady)?;
                holder.store.assert_lease(&ctx, &lease, system_now()).await
            }
        }));
        controller
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn status(&self) -> Status {
        let state = self.state();
        match &state.lease {
            _ if state.closing.is_some() => Status::Stopped,
            Some(_) => Status::Running,
            None => Status::Standby,
        }
    }

    fn is_stopped(&self) -> bool {
        self.status() == Status::Stopped
    }

    /// Acquires the lease, recovers the work and then ticks it, answering running, or standby while another owner holds the
    /// lease. Concurrent wakes share one start; a running controller answers running at once and a stopped one stopped. The
    /// answer never waits for the first tick.
    pub async fn wake(self: &Arc<Self>) -> Status {
        let start = {
            let mut state = self.state();
            if state.closing.is_some() {
                return Status::Stopped;
            }
            if state.starting.is_none() && state.lease.is_some() {
                return Status::Running;
            }
            self.share(&mut state.starting, |controller| async move {
                let status = controller.or_stop(controller.start()).await.unwrap_or(Status::Stopped);
                controller.state().starting = None;
                status
            })
        };
        start.await
    }

    /// Checks the lease and then ticks the work, while the controller runs. Ticks never overlap: a call while one is in
    /// flight waits for that one. A failure stops the controller.
    pub async fn tick(self: &Arc<Self>) {
        let tick = {
            let mut state = self.state();
            let Some(lease) = state.lease.clone().filter(|_| state.closing.is_none()) else { return };
            self.share(&mut state.ticking, |controller| async move {
                controller.or_stop(controller.tick_under(&lease)).await;
                controller.state().ticking = None;
            })
        };
        tick.await;
    }

    /// Renews the lease while the controller runs; concurrent calls share one renewal. A lost lease or a failed renewal
    /// stops the controller.
    pub async fn heartbeat(self: &Arc<Self>) {
        let renewal = {
            let mut state = self.state();
            let Some(lease) = state.lease.clone().filter(|_| state.closing.is_none()) else { return };
            self.share(&mut state.renewing, |controller| async move {
                controller.or_stop(controller.renew(&lease)).await;
                controller.state().renewing = None;
            })
        };
        renewal.await;
    }

    /// Stops the controller for good and waits for its drain; every call shares the one drain.
    ///
    /// Admission stops at once and the timers end; then the work's stop and close run together, followed by the tick,
    /// renewal and start still in flight, all within the shutdown bound. The lease is then forgotten, so the guard refuses
    /// from here on, and released within what is left of the same bound; a failed release leaves it to expire.
    pub async fn close(self: &Arc<Self>) {
        self.begin_close().await;
    }

    /// The operation in flight, or the one `start` begins. The caller holds the state, which that one waits for.
    fn share<T, Work>(
        self: &Arc<Self>,
        flight: &mut Option<Flight<T>>,
        start: impl FnOnce(Arc<Self>) -> Work,
    ) -> Flight<T>
    where
        T: Clone + Send + Sync + 'static,
        Work: Future<Output = T> + Send + 'static,
    {
        if let Some(flight) = flight {
            (self.seams.joined)();
            return flight.clone();
        }
        flight.insert(fly(start(self.clone()))).clone()
    }

    /// Runs the work; None after a failure of it, which stops the controller for good.
    async fn or_stop<T>(self: &Arc<Self>, work: impl Future<Output = Result<T>>) -> Option<T> {
        let ended = recovered(work).await.ok();
        if ended.is_none() {
            drop(self.begin_close());
        }
        ended
    }

    async fn start(self: &Arc<Self>) -> Result<Status> {
        let owner = self.owner()?;
        let duration = self.times.lease.as_millis() as i64;
        let acquired = self.store.acquire_lease(&self.ctx, LEASE_NAME, &owner, system_now(), duration).await?;
        let Some(lease) = acquired else {
            return Ok(if self.is_stopped() { Status::Stopped } else { Status::Standby });
        };
        if !self.hold(&lease) {
            // An acquisition that arrives after the stop starts no work.
            self.store.release_lease(&self.ctx, &lease).await?;
            return Ok(Status::Stopped);
        }
        self.every(self.times.renew, |controller| async move { controller.heartbeat().await });
        self.work.recover(&self.ctx).await?;
        if self.is_stopped() {
            return Ok(Status::Stopped);
        }
        self.every(self.times.tick, |controller| async move { controller.tick().await });
        // Recovery precedes all new admission, but a wake never waits for the work's first tick.
        let controller = self.clone();
        tokio::spawn(async move { controller.tick().await });
        Ok(Status::Running)
    }

    fn owner(&self) -> Result<String> {
        let mut state = self.state();
        if let Some(owner) = &state.owner {
            return Ok(owner.clone());
        }
        let owner = (self.seams.new_owner)()?;
        state.owner = Some(owner.clone());
        Ok(owner)
    }

    /// Takes up the acquired lease unless the controller stopped meanwhile, and answers whether it did.
    fn hold(&self, lease: &Lease) -> bool {
        let mut state = self.state();
        if state.closing.is_some() {
            return false;
        }
        state.lease = Some(lease.clone());
        true
    }

    async fn tick_under(&self, lease: &Lease) -> Result<()> {
        self.store.assert_lease(&self.ctx, lease, system_now()).await?;
        if self.is_stopped() {
            return Ok(());
        }
        self.work.tick(&self.ctx).await
    }

    async fn renew(&self, lease: &Lease) -> Result<()> {
        let duration = self.times.lease.as_millis() as i64;
        let renewed = self.store.renew_lease(&self.ctx, lease, system_now(), duration).await?;
        let renewed = renewed.ok_or(Code::NotReady)?;
        // A renewal that ends after the drain gave the lease up does not take it up again.
        if let Some(held) = &mut self.state().lease {
            *held = renewed;
        }
        Ok(())
    }

    /// Runs the operation each period until the timers end; one still running delays the next.
    fn every<Work>(self: &Arc<Self>, period: Duration, run: impl Fn(Arc<Self>) -> Work + Send + 'static)
    where
        Work: Future<Output = ()> + Send,
    {
        let controller = self.clone();
        let mut timer = interval_at(Instant::now() + period, period);
        timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
        tokio::spawn(async move {
            while controller.timers.0.run(timer.tick()).await.is_ok() {
                run(controller.clone()).await;
            }
        });
    }

    fn begin_close(self: &Arc<Self>) -> Flight<()> {
        let mut state = self.state();
        let drain = state.closing.get_or_insert_with(|| {
            self.store.stop_admission();
            self.timers.1.cancel();
            let controller = self.clone();
            fly(async move { controller.drain().await })
        });
        drain.clone()
    }

    async fn drain(self: &Arc<Self>) {
        let bound = self.ctx.with_timeout(self.times.shutdown);
        let controller = self.clone();
        let settling = Settled::spawn(async move { controller.settle_work().await });
        // The bound leaves what is unfinished to its own ending.
        let _ = bound.run(settling.join()).await;
        let Some(lease) = self.state().lease.take() else { return };
        let controller = self.clone();
        let release = Settled::spawn(async move {
            let _ = recovered(controller.store.release_lease(&controller.ctx, &lease)).await;
        });
        let _ = bound.run(release.join()).await;
    }

    async fn settle_work(&self) {
        let _ = tokio::join!(recovered(self.work.stop(&self.ctx)), recovered(self.work.close(&self.ctx)));
        let (ticking, renewing, starting) = {
            let state = self.state();
            (state.ticking.clone(), state.renewing.clone(), state.starting.clone())
        };
        for flight in [ticking, renewing].into_iter().flatten() {
            flight.await;
        }
        if let Some(starting) = starting {
            starting.await;
        }
    }
}
