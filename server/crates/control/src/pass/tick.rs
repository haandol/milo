//! One tick.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use base::Result;
use control_loop::{PassOptions as LoopPass, RemoteOptions};
use ctx::Ctx;
use platform::{LogKeys, random_uuid};
use ports::STOPPED_ADMISSION_MS;

use crate::jobs::{Admission, own_pass_waits};
use crate::pass::Pass;
use crate::pass::leases::PassLease;
use crate::recovery::recovered;
use crate::repeating::Repeating;
use crate::sweep::sweep;
use crate::times::LEASE_RETRY_MS;

/// What a tick does after it judged the work that has to stop and wrote what the tracker reads landed while the pass held
/// no lease for it. Every tick but a judgement also starts the tracker reads due by then.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Tick {
    /// Nothing more.
    Judge,
    /// Queues and claims work, once a read landed something a tick should see.
    Claim,
    /// The first tick of a scheduled pass without a project due: the duties every first tick has, starting nothing new.
    Duties,
    /// The first tick of any other pass: the duties; queues and claims work; reconciles the pull requests of the projects
    /// due; and admits jobs.
    Dispatch(HashSet<String>),
}

/// What a pass does beside its ticks and leaves out of the control loop's pass.
const BESIDE_THE_TICKS: LoopPass =
    LoopPass { skip_tickets: true, skip_polls: true, skip_remote: true, skip_beside: true };

impl Pass {
    /// Runs one tick, holding the controller lease while its own steps run; false when others held the lease for longer
    /// than the pass waits for it. What it starts beside itself goes on without that lease.
    pub(crate) async fn tick(self: &Arc<Self>, ctx: &Ctx, tick: Tick) -> Result<bool> {
        if !self.take_controller(ctx).await? {
            return Ok(false);
        }
        let detached = ctx.without_cancel();
        let renewal = self.leases.renewing(ctx, PassLease::Controller);
        // Beside a long tick, stops are judged as an announced pass would if it could take the lease.
        let watch = (tick != Tick::Judge).then(|| self.watching_stops(&detached));
        let steps = self.context.reading(ctx, |ctx| async move { self.steps(&ctx, tick).await });
        let outcome = recovered(Box::pin(steps)).await;
        if let Some(watch) = watch {
            watch.stop().await;
        }
        renewal.stop().await;
        self.leases.release(&detached, PassLease::Controller).await;
        outcome.map(|()| true)
    }

    async fn take_controller(&self, ctx: &Ctx) -> Result<bool> {
        let until = self.context.now() + self.options.lease_wait_ms;
        loop {
            // Each tick is an owner of its own, so no other tick of this pass goes by its lease.
            if self.leases.take(ctx, PassLease::Controller, &random_uuid()?).await? {
                return Ok(true);
            }
            let left = until - self.context.now();
            if left <= 0 {
                return Ok(false);
            }
            ctx.sleep(Duration::from_millis(left.min(LEASE_RETRY_MS) as u64)).await?;
        }
    }

    fn watching_stops(self: &Arc<Self>, detached: &Ctx) -> Repeating {
        let (pass, ctx) = (self.clone(), detached.clone());
        let work = move || {
            let (pass, ctx) = (pass.clone(), ctx.clone());
            async move {
                // The tick's own judgement needs none beside it.
                if let Ok(_judging) = pass.judging.try_lock() {
                    pass.judge(&ctx).await;
                }
            }
        };
        self.watching("stop_judgement", work)
    }

    /// Judges the work that has to stop and remembers when the next judgement is due. One that fails is made again at the
    /// next occasion.
    async fn judge(&self, ctx: &Ctx) {
        let now = self.context.now();
        let horizon = self.times.horizon(now) as f64;
        let judged = self.application.runs.judge_stops(ctx, &*self.conductors, horizon).await;
        if let Err(error) = &judged {
            self.context.log_unrecorded("stop_judgement", error, LogKeys::default());
        }
        // Only an instant after this judgement is a reason to judge again sooner.
        let next = judged.unwrap_or(None).filter(|next| *next > now as f64);
        self.expect_stop(next);
    }

    fn expect_stop(&self, at: Option<f64>) {
        self.times.expect_stop(at.map(|at| at.ceil() as i64), self.context.now());
    }

    async fn steps(self: &Arc<Self>, ctx: &Ctx, tick: Tick) -> Result<()> {
        // Running work is reconciled first, from the canonical store alone: no tick waits for a tracker (Symphony SPEC
        // 8.5). The stops that what landed asks for are judged next.
        {
            let _judging = self.judging.lock().await;
            self.judge(ctx).await;
            if self.session.apply(ctx).await {
                self.judge(ctx).await;
            }
        }
        if tick == Tick::Judge {
            return Ok(());
        }
        self.take_reads(ctx).await;
        match tick {
            Tick::Judge => Ok(()),
            Tick::Claim => {
                let control_loop = &self.application.services.control_loop;
                control_loop.pass(ctx, Some(&HashSet::new()), BESIDE_THE_TICKS).await?;
                self.claim(ctx).await
            }
            Tick::Duties => {
                self.session.start(ctx).await?;
                self.observe(ctx).await?;
                self.recover_work(ctx).await?;
                self.reconcile_remote(ctx, &HashSet::new(), true).await?;
                self.defer_jobs(ctx).await;
                Ok(())
            }
            Tick::Dispatch(due) => self.dispatch(ctx, &due).await,
        }
    }

    /// Takes the reads lease for a scheduled pass, or renews it. Another process may hold it.
    async fn take_reads(&self, ctx: &Ctx) {
        if self.leases.holds(PassLease::Reads) {
            self.leases.renew(ctx, PassLease::Reads).await;
        } else if self.times.is_scheduled {
            let _ = self.leases.take(ctx, PassLease::Reads, &self.owner).await;
        }
    }

    /// Ends the executions nothing follows and records the gauges, once a pass. A scheduled pass also runs the canary's
    /// duty, and then records the alarm gauges, which show what the duty did, and by their absence that the passes stopped.
    async fn observe(&self, ctx: &Ctx) -> Result<()> {
        let services = &self.application.services;
        let telemetry = &self.application.telemetry;
        if self.times.is_scheduled {
            sweep(ctx, services).await?;
        }
        self.try_part("telemetry_snapshot", telemetry.snapshot(ctx)).await;
        if self.times.is_scheduled {
            self.try_part("canary", services.canary.due(ctx)).await;
            self.try_part("alarm_snapshot", telemetry.alarm_snapshot(ctx)).await;
        }
        Ok(())
    }

    /// Does the part of the tick; one that fails is logged and left to the next pass.
    async fn try_part(&self, part: &str, work: impl Future<Output = Result<()>>) {
        if let Err(error) = recovered(work).await {
            self.context.log_unrecorded(part, &error, LogKeys::default());
        }
    }

    /// Recovers the publications whose invocation surely ended, as no resident controller restarts here, and reads the work
    /// again whose end could not be confirmed: once its end shows, its place goes to waiting work in this same tick.
    async fn recover_work(&self, ctx: &Ctx) -> Result<()> {
        let runs = &self.application.runs;
        runs.recover_publications(ctx, (self.context.now() - STOPPED_ADMISSION_MS) as f64).await?;
        runs.confirm_ends(ctx).await
    }

    async fn dispatch(self: &Arc<Self>, ctx: &Ctx, due: &HashSet<String>) -> Result<()> {
        let control_loop = &self.application.services.control_loop;
        self.observe(ctx).await?;
        let jobs = self.take_background(ctx).await?;
        self.recover_work(ctx).await?;
        control_loop.pass(ctx, Some(due), BESIDE_THE_TICKS).await?;
        self.claim(ctx).await?;
        self.reconcile_remote(ctx, due, false).await?;
        if let Some(jobs) = jobs {
            jobs.tick(ctx, if self.announces_jobs() { Admission::Detachable } else { Admission::All }).await?;
            // What they leave, the next pass reads or writes.
            let until = if self.times.is_scheduled { self.times.handoff } else { self.budget_end };
            control_loop.beside(ctx, Some(until));
        }
        self.defer_jobs(ctx).await;
        Ok(())
    }

    /// Claims queued work for new conductors: the work that would take the free places now is picked in order, ticket work
    /// keeping its place while a read of its ticket goes on beside the tick, and a later tick claims it once that read
    /// lands (see [`Claims`](tickets::Claims)). Then the tracker reads due now start.
    async fn claim(&self, ctx: &Ctx) -> Result<()> {
        let mut claims = self.session.claims();
        let dispatched = self.application.runs.dispatch(ctx, &*self.conductors, &mut claims).await;
        if let Ok(next_stop) = &dispatched {
            self.expect_stop(*next_stop);
        }
        claims.read(ctx).await?;
        dispatched.map(|_| ())
    }

    async fn reconcile_remote(&self, ctx: &Ctx, due: &HashSet<String>, cleanup: bool) -> Result<()> {
        let options = RemoteOptions { cleanup, heads: self.times.is_scheduled };
        self.application.services.control_loop.remote(ctx, Some(due), options).await
    }

    /// Notes whether jobs that only a pass of their own runs wait, for the pass to announce. The first tick of every
    /// scheduled pass does, so a lost announcement delays them by one pass at most.
    async fn defer_jobs(&self, ctx: &Ctx) {
        if self.announces_jobs() && own_pass_waits(ctx, &self.context).await.unwrap_or(false) {
            self.is_deferring.store(true, Ordering::Relaxed);
        }
    }
}
