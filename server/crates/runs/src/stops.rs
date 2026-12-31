//! The stops of running work: when it has to stop, and what the dispatcher does with stopped work no live conductor follows.

use base::Result;
use cstore::{Run, RunConductor, RunStatus};
use ctx::Ctx;
use domain::TERMINATION_GRACE_MS;
use jsjson::obj;
use ports::{ConductorPort, LISTED_REJUDGE_MS};
use records::Entry;
use rules::budget::{run_budget, used};
use store::atomic;

use crate::dispatch::LiveConductors;
use crate::support::{has_known_usage, is_requeued, stop_since};
use crate::{Execution, Runs, Stop, values};

/// How long work asked to stop may take to end.
pub(crate) const GRACE_MS: f64 = TERMINATION_GRACE_MS as f64;

/// Who follows running work that has to stop.
enum Following {
    /// A conductor that is left to stop it: one the running executions list, which may already have ended (the list lags
    /// behind an end whose notice was lost), or one this judgement started or put in place, which may end before its first
    /// step does.
    Conductor,
    Nobody,
    /// The running conductors cannot be read now.
    Unknown,
}

impl Runs {
    /// When running work has to stop: its recorded cancellation or the end of its active-time allowance, whichever comes
    /// first. Without recorded usage only a recorded cancellation is known. Both are the same instant at every judgement of
    /// the work while it runs (see [`allowance_end`](Runs::allowance_end)).
    async fn stop_of(&self, ctx: &Ctx, run: &Run) -> Option<f64> {
        let cancelled = run.cancel_requested_at.get().copied().filter(|_| run.cancel_requested);
        if !has_known_usage(run) {
            return cancelled;
        }
        let Ok(end) = self.allowance_end(ctx, run).await else { return cancelled };
        Some(cancelled.map_or(end, |cancelled| js::min(cancelled, end)))
    }

    /// When running work's active-time allowance ends: its usage and the instant it is counted to come from one reading of
    /// the clock, so the answer — the instant the work became active plus what was left of its allowance then — is the same
    /// at every judgement while the work runs, however the clock moves meanwhile, and a stop recorded for it is found again
    /// (see [`judged_stop`](Runs::judged_stop)).
    pub(crate) async fn allowance_end(&self, ctx: &Ctx, run: &Run) -> Result<f64> {
        let now = self.now();
        let runs = self.listed_runs(ctx, Some(&run.project_id)).await?;
        let used = used(values(&runs), run, now)?;
        Ok(now + run_budget(run).limits.active_ms - used.active_ms)
    }

    /// Whether conducted running work's cancellation or allowance end has come (see [`judge_stops`](Runs::judge_stops)).
    pub(crate) async fn must_stop(&self, ctx: &Ctx, run: &Run) -> bool {
        run.status == RunStatus::Running
            && run.conductor.get().is_some()
            && self.stop_of(ctx, run).await.is_some_and(|stop| stop <= self.now())
    }

    /// Asks work this process runs to stop when it no longer passes its admission, or was cancelled and resumed elsewhere; the
    /// model call in progress keeps its input. The grace counts from a recorded cancellation or from the instant the
    /// active-time allowance ended, whichever came first.
    pub(crate) async fn stop_unadmitted(&self, ctx: &Ctx, run: &Entry<Run>, execution: &Execution) {
        if !is_requeued(&run.value) && self.check_admission(ctx, run, true).await.is_ok() {
            return;
        }
        let now = self.now();
        let end = self.allowance_end(ctx, &run.value).await.unwrap_or(now);
        execution.abort(Stop { since: js::min(stop_since(&run.value, now), end) });
    }

    /// The dispatcher's part in stopping conducted work that no live conductor may follow: its conductor's execution ended,
    /// or its start was never confirmed.
    ///
    /// Running work whose recorded cancellation or allowance end has come gets a new conductor at once when its own is known
    /// to have ended, without the takeover delay, so a step stops the work within the 30-second grace counted from that
    /// instant. Work no live conductor follows is recorded as having an unconfirmed end (unknown in stage
    /// `termination_unknown`, keeping its place and repository write reservation, publishing nothing) once its grace ends
    /// before `horizon` (now when None), the instant by which the dispatcher judges again, or once its grace is over while
    /// the running conductors cannot be read. Work a conductor the running executions list follows is left to it, and judged
    /// again within [`LISTED_REJUDGE_MS`] (at its deadline, if sooner), since the list may still name a conductor whose
    /// execution ended; so is work this judgement handed to a conductor it started again or put in place, whose execution may
    /// end before its first step.
    ///
    /// Once less than a new conductor's first-step time ([`ConductorPort::first_step_ms`]) is left before the work's deadline
    /// — its grace end, or 30 seconds after the first judgement of a stop first judged after its grace — work whose conductor
    /// ended gets no new conductor, and a conductor whose start was not confirmed is not started again, since its first step
    /// could stop the work only after the deadline: the work is marked so instead, by the deadline.
    ///
    /// Answers the next instant a judgement is due: a stop still to come, the grace end of work no live conductor follows, or
    /// that next look at listed or handed work. Judgements of one process never overlap: a dispatcher pass judges beside its
    /// other work, and two judgements of the same run at once could record an unconfirmed end for work the other just gave a
    /// new conductor.
    pub async fn judge_stops(
        &self,
        ctx: &Ctx,
        conductors: &dyn ConductorPort,
        horizon: Option<f64>,
    ) -> Result<Option<f64>> {
        let _judging = self.judging.lock().await;
        let horizon = horizon.unwrap_or_else(|| self.now());
        self.ensure_admitting()?;
        if self.is_stopping() {
            return Ok(None);
        }
        let mut live = LiveConductors::new(conductors);
        let mut next: Option<f64> = None;
        for run in &self.listed_runs(ctx, None).await? {
            let Some(conductor) = run.value.conductor.get() else { continue };
            if run.value.status != RunStatus::Running {
                continue;
            }
            if let Some(due) = self.judge_stop(ctx, &mut live, run, conductor, horizon).await? {
                next = Some(next.map_or(due, |next| js::min(next, due)));
            }
        }
        Ok(next)
    }

    /// Judges one conducted running run, and answers when it is due again.
    async fn judge_stop(
        &self,
        ctx: &Ctx,
        live: &mut LiveConductors<'_>,
        run: &Entry<Run>,
        conductor: &RunConductor,
        horizon: f64,
    ) -> Result<Option<f64>> {
        let Some(stop) = self.stop_of(ctx, &run.value).await else { return Ok(None) };
        if stop > self.now() {
            return Ok(Some(stop));
        }
        let grace_end = stop + GRACE_MS;
        // By when the work stops or is marked: the end of its grace, or, for a stop first judged only after its grace was over
        // — every notice of it was lost — 30 seconds after that first judgement.
        let judged = self.judged_stop(ctx, run, stop).await;
        let deadline = if judged < grace_end { grace_end } else { judged + GRACE_MS };
        let run_id = &run.value.id;
        let following = if !conductor.confirmed {
            // A start that was not confirmed is tried again while its first step could still stop the work in time; only a
            // confirmed one follows the work. One left unstarted stays recorded, so a step of it that still comes — its start
            // went through after all — ends the work it follows.
            if self.has_first_step(live.conductors, deadline) {
                self.start_conductor(ctx, live.conductors, run_id, &conductor.id).await?;
                let started = self.stored_run(ctx, run_id).await?;
                followed_by(started.as_ref())
            } else {
                Following::Nobody
            }
        } else if conductor.ended == Some(true) {
            // Its execution is known to have ended, whatever the running executions list.
            self.replace_conductor(ctx, live.conductors, run_id, &conductor.id, deadline).await?
        } else {
            match live.read(ctx).await {
                None => Following::Unknown,
                Some(listed) if listed.contains(&conductor.id) => Following::Conductor,
                Some(_) => self.replace_conductor(ctx, live.conductors, run_id, &conductor.id, deadline).await?,
            }
        };
        let limit = match following {
            // Judged again soon, and at its deadline: a new conductor stops it within 30 seconds of the stop, or of a first
            // judgement after the grace, or it is marked then.
            Following::Conductor => {
                let now = self.now();
                let soon = now + LISTED_REJUDGE_MS as f64;
                return Ok(Some(if deadline > now { js::min(soon, deadline) } else { soon }));
            }
            Following::Nobody => horizon,
            // Work that may still have a live conductor is judged only once its grace is over.
            Following::Unknown => self.now(),
        };
        if grace_end > limit {
            return Ok(Some(grace_end));
        }
        self.unconfirmed_end(ctx, run_id).await;
        Ok(None)
    }

    /// Whether a conductor started now could still stop the work by its deadline. It stops it only at its first step, which
    /// comes up to the port's first-step time after it is recorded or started.
    fn has_first_step(&self, conductors: &dyn ConductorPort, deadline: f64) -> bool {
        deadline - self.now() >= conductors.first_step_ms() as f64
    }

    /// Gives running work whose conductor ended a new one at once, instead of after the takeover delay, while its first step
    /// could still stop the work in time.
    async fn replace_conductor(
        &self,
        ctx: &Ctx,
        conductors: &dyn ConductorPort,
        run_id: &str,
        ended: &str,
        deadline: f64,
    ) -> Result<Following> {
        if !self.has_first_step(conductors, deadline) {
            return Ok(Following::Nobody);
        }
        let is_running = |run: &Run| run.status == RunStatus::Running;
        let current = self.reassign(ctx, conductors, run_id, ended, is_running).await?;
        Ok(followed_by(current.as_ref()))
    }

    /// When a judgement first found the run's stop come, recorded on the run the first time, so every later judgement, in this
    /// process or another, counts the stop's deadline from the same instant. A record that cannot be written leaves this
    /// judgement's own instant.
    async fn judged_stop(&self, ctx: &Ctx, run: &Entry<Run>, stop: f64) -> f64 {
        let judged_at =
            |run: &Run| run.stop_judged.get().filter(|judged| judged.stop == stop).map(|judged| judged.at);
        if let Some(at) = judged_at(&run.value) {
            return at;
        }
        let (at, run_id) = (self.now(), &run.value.id);
        let recorded = atomic(&*self.context.store, ctx, |ctx| async move {
            let current = self.required_run(&ctx, run_id).await?;
            if let Some(at) = judged_at(&current.value) {
                return Ok(at);
            }
            if current.value.status == RunStatus::Running {
                let judged = current.object().clone().with("stopJudged", obj! { "stop" => stop, "at" => at });
                self.put_run(&ctx, judged, current.value.revision).await?;
            }
            Ok(at)
        });
        recorded.await.unwrap_or(at)
    }
}

/// Whether the run's conductor, just started or put in place, follows it: only a confirmed one does.
fn followed_by(run: Option<&Entry<Run>>) -> Following {
    let conductor = run.and_then(|run| run.value.conductor.get());
    if conductor.is_some_and(|conductor| conductor.confirmed) { Following::Conductor } else { Following::Nobody }
}
