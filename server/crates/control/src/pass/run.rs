//! The course of a pass.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use base::Result;
use ctx::Ctx;
use platform::LogKeys;

use crate::jobs::Jobs;
use crate::pass::leases::PassLease;
use crate::pass::tick::Tick;
use crate::pass::{Pass, Status};
use crate::recovery::recovered;
use crate::repeating::Repeating;
use crate::times::LANDING_WAIT;

/// The control jobs beside the ticks and the renewal of the background lease they run under.
pub(crate) struct Background {
    pub(crate) jobs: Arc<Jobs>,
    renewal: Repeating,
}

/// Waits for the duration at most, or until `wake` ends. It fails when `ctx` ends.
async fn wait(ctx: &Ctx, duration: Duration, wake: impl Future<Output = ()>) -> Result<()> {
    // Nothing is lost with either wait.
    let _ = ctx.run(tokio::time::timeout(duration, wake)).await?;
    ctx.check()
}

impl Pass {
    /// Runs the pass and lets every lease go, whatever comes.
    pub(crate) async fn run(self: &Arc<Self>, ctx: &Ctx) -> Result<Status> {
        let detached = ctx.without_cancel();
        self.leases.guard_store();
        let renewal = self.leases.renewing(ctx, PassLease::Reads);
        let status = recovered(Box::pin(self.ticks(ctx))).await;
        renewal.stop().await;
        self.release_reads(&detached).await;
        self.release_background(&detached).await;
        self.leases.unguard_store();
        status
    }

    async fn ticks(self: &Arc<Self>, ctx: &Ctx) -> Result<Status> {
        let detached = ctx.without_cancel();
        // The pass's one tick of projects. With no project due it still judges work that has to stop and does the duties
        // every tick has; a pass a notification starts dispatches as well.
        let project_ticks = &self.application.project_ticks;
        let mut due = HashSet::new();
        if self.times.is_scheduled {
            due = project_ticks.due(ctx, &self.context, self.times.next).await?;
        }
        let is_dispatching = !self.times.is_scheduled || !due.is_empty();
        let first = if is_dispatching { Tick::Dispatch(due.clone()) } else { Tick::Duties };
        if !self.tick(ctx, first).await? {
            return Ok(Status::Standby);
        }
        loop {
            // A read that answers at once lands before the pass decides how long it waits.
            let landing = self.session.signal();
            if self.session.is_busy() {
                let _ = tokio::time::timeout(LANDING_WAIT, landing).await;
            }
            let is_quiet = self.is_quiet().await;
            // The projects' next ticks are scheduled once what the tick started beside itself and settled at once has
            // landed, a definition read among it, as Symphony reloads its workflow before it dispatches: a polling interval
            // that read applied times the next tick, and one a slower read applies the tick after that.
            project_ticks.ticked(ctx, &self.context, &std::mem::take(&mut due), self.times.instant).await?;
            if is_quiet {
                self.release_background(&detached).await;
            }
            // A tick that took no background lease announces the jobs it found waiting for a pass of their own at once.
            self.announce_deferred(&detached).await;
            let landing = self.session.signal();
            let Some(wake_at) = self.next_wake(ctx).await? else { break };
            let until_wake = wake_at - self.context.now();
            if until_wake > 0 {
                wait(ctx, Duration::from_millis(until_wake as u64), landing).await?;
            }
            // An invocation that ends takes the pass with it, and the next pass does what it leaves.
            ctx.check()?;
            if !self.act(ctx).await? {
                self.settle(&detached).await;
                return Ok(Status::Dispatched);
            }
        }
        // No read of the pass is left.
        self.release_reads(&detached).await;
        self.hand_over(ctx).await?;
        self.settle(&detached).await;
        Ok(Status::Dispatched)
    }

    /// When the pass next has something to do: at a stop or grace end it knows of, unless a later pass surely judges it,
    /// or once a tracker read it needs ends or landed. None once it waits for nothing: it waits for no tick, as the next
    /// scheduled pass runs the next one.
    async fn next_wake(&self, ctx: &Ctx) -> Result<Option<i64>> {
        let stop = self.times.stop().filter(|stop| *stop < self.times.end());
        let read = self.session.wake_at(ctx).await?;
        Ok(stop.into_iter().chain(read).min())
    }

    /// Does what is due now; false when a tick could not take the controller lease.
    async fn act(self: &Arc<Self>, ctx: &Ctx) -> Result<bool> {
        if self.session.is_due() {
            return self.tick(ctx, Tick::Claim).await;
        }
        if self.times.stop().is_some_and(|stop| stop <= self.context.now()) {
            return self.tick(ctx, Tick::Judge).await;
        }
        self.session.start(ctx).await?;
        Ok(true)
    }

    /// Lets the work beside the ticks of a scheduled pass go on until the handoff, and ends as soon as it settled. Then it
    /// detaches the validations, which the next tick continues.
    ///
    /// A pass that announces the other jobs runs none, so what still runs beside its ticks then is a definition read or a
    /// ticket write, and nothing more of either starts (see [`Loop::beside`](control_loop::Loop::beside)). It lets the
    /// background lease go at the handoff all the same, so neither the next scheduled pass's ticks nor a grace end that one
    /// knows of wait for that read or write. It ends on its own, and lands only by a write conditional on what it read.
    async fn hand_over(self: &Arc<Self>, ctx: &Ctx) -> Result<()> {
        if !self.times.is_scheduled || self.context.now() >= self.times.limit {
            return Ok(());
        }
        let Some(jobs) = self.jobs() else { return Ok(()) };
        if self.is_settled_by(ctx, &jobs, self.times.handoff).await? {
            return Ok(());
        }
        jobs.hand_over().await;
        if !self.is_quiet().await && self.announces_jobs() && jobs.is_quiet() {
            self.release_background(&ctx.without_cancel()).await;
        }
        Ok(())
    }

    /// Waits for the work beside the ticks within what is left of the pass's budget. Then it detaches what can continue in
    /// a later pass and waits for the rest to end, which the invocation must not outlive, and lets the background lease
    /// go. Stops are judged beside both waits.
    async fn settle(self: &Arc<Self>, detached: &Ctx) {
        let Some(jobs) = self.jobs() else { return };
        if self.is_settled_by(detached, &jobs, self.budget_end).await.is_ok() {
            let watch = self.judging_ticks(detached);
            jobs.detach().await;
            watch.stop().await;
        }
        self.release_background(detached).await;
    }

    /// Whether the work beside the ticks settled by `until`, which it waits for. Meanwhile stops are judged as often as
    /// beside a long tick, which the next scheduled pass would only do later.
    async fn is_settled_by(self: &Arc<Self>, ctx: &Ctx, jobs: &Jobs, until: i64) -> Result<bool> {
        loop {
            let now = self.context.now();
            if until <= now {
                return Ok(self.is_quiet().await);
            }
            let until_judgement = self.times.next_judgement(until, now) - now;
            wait(ctx, Duration::from_millis(until_judgement as u64), self.settled(jobs)).await?;
            if self.has_settled(jobs) {
                return Ok(true);
            }
            self.tick(ctx, Tick::Judge).await?;
        }
    }

    fn judging_ticks(self: &Arc<Self>, detached: &Ctx) -> Repeating {
        let (pass, ctx) = (self.clone(), detached.clone());
        let work = move || {
            let (pass, ctx) = (pass.clone(), ctx.clone());
            async move {
                if let Err(error) = pass.tick(&ctx, Tick::Judge).await {
                    pass.context.log_unrecorded("judge_tick", &error, LogKeys::default());
                }
            }
        };
        self.watching("judge_tick", work)
    }

    /// Work made beside another wait each time stops have to be judged. `part` is what a panic of it is logged as.
    pub(crate) fn watching<Work>(
        self: &Arc<Self>,
        part: &'static str,
        work: impl Fn() -> Work + Send + 'static,
    ) -> Repeating
    where
        Work: Future<Output = ()> + Send,
    {
        let (pass, context) = (self.clone(), self.context.clone());
        let next = move || pass.times.judge_wait(pass.options.judge_every, pass.context.now());
        Repeating::start(next, work, move |error| context.log_unrecorded(part, error, LogKeys::default()))
    }

    /// Takes the background lease for the work beside the ticks and recovers the jobs an ended process left (see
    /// [`Jobs::recover`]): none of its own runs yet. None while another process holds it.
    pub(crate) async fn take_background(&self, ctx: &Ctx) -> Result<Option<Arc<Jobs>>> {
        let is_taken = self.leases.take(ctx, PassLease::Background, &self.owner).await.unwrap_or(false);
        if !is_taken {
            return Ok(None);
        }
        let jobs = Jobs::new(self.application.services.clone());
        let renewal = self.leases.renewing(ctx, PassLease::Background);
        *self.background() = Some(Background { jobs: jobs.clone(), renewal });
        jobs.recover(ctx).await?;
        Ok(Some(jobs))
    }

    /// The control jobs beside the ticks, while the pass holds the background lease.
    fn jobs(&self) -> Option<Arc<Jobs>> {
        self.background().as_ref().map(|background| background.jobs.clone())
    }

    /// Ends once the control jobs and what the control loop started beside the ticks ended.
    async fn settled(&self, jobs: &Jobs) {
        // The next tick of the jobs answers a failure of theirs.
        let _ = jobs.idle().await;
        self.application.services.control_loop.settled().await;
    }

    /// Whether nothing runs beside the ticks, once what settles at once did.
    async fn is_quiet(&self) -> bool {
        let Some(jobs) = self.jobs() else { return true };
        if !self.has_settled(&jobs) {
            let _ = tokio::time::timeout(LANDING_WAIT, self.settled(&jobs)).await;
        }
        self.has_settled(&jobs)
    }

    fn has_settled(&self, jobs: &Jobs) -> bool {
        jobs.is_quiet() && self.application.services.control_loop.is_quiet()
    }

    /// Announces the queued jobs the pass found that only a pass of their own runs, once it holds no background lease, so
    /// that pass can take it. An announcement that is lost is made again by the next scheduled pass, which finds them still
    /// queued.
    async fn announce_deferred(&self, detached: &Ctx) {
        let Some(announce) = &self.options.announce else { return };
        if self.background().is_some() || !self.is_deferring.swap(false, Ordering::Relaxed) {
            return;
        }
        if let Err(error) = recovered(announce(detached)).await {
            self.context.log_unrecorded("job_announcement", &error, LogKeys::default());
        }
    }

    /// Lets the background lease go, if the pass holds it, and announces the jobs it left queued.
    async fn release_background(&self, detached: &Ctx) {
        let background = self.background().take();
        let Some(background) = background else { return };
        background.renewal.stop().await;
        self.leases.release(detached, PassLease::Background).await;
        self.announce_deferred(detached).await;
    }

    /// Closes the reads: what they still land is let go, a write in progress ends, and then the reads lease goes.
    async fn release_reads(&self, detached: &Ctx) {
        self.session.close();
        self.session.drain().await;
        self.leases.release(detached, PassLease::Reads).await;
    }
}
