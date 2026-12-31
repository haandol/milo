//! The scheduling passes: the one of a process that executes work itself, and the one of the dispatcher, whose conductors
//! advance it.

use std::collections::HashSet;

use base::Result;
use cstore::{Run, RunStatus};
use ctx::Ctx;
use domain::Code;
use jsjson::Value;
use ports::{CONDUCTOR_TAKEOVER_MS, ConductorPort};
use records::Entry;
use review::sync_review_targets;
use rules::budget::ended_active_time;
use store::atomic;

use crate::claims::{ClaimPicks, Claimant};
use crate::publication::is_unpublished;
use crate::{ExecutionEnd, Runs, Stop};

/// The running conductors, read at most once per pass.
pub(crate) struct LiveConductors<'a> {
    pub(crate) conductors: &'a dyn ConductorPort,
    /// None before they were read; the inner None when they cannot be read now.
    read: Option<Option<HashSet<String>>>,
}

impl<'a> LiveConductors<'a> {
    pub(crate) fn new(conductors: &'a dyn ConductorPort) -> LiveConductors<'a> {
        LiveConductors { conductors, read: None }
    }

    pub(crate) async fn read(&mut self, ctx: &Ctx) -> Option<&HashSet<String>> {
        if self.read.is_none() {
            self.read = Some(self.conductors.live(ctx).await.ok().flatten());
        }
        self.read.as_ref()?.as_ref()
    }
}

impl Runs {
    /// One scheduling pass of a process that executes work itself.
    ///
    /// Work this process executes is checked first: work cancelled and resumed elsewhere, or no longer admitted by current
    /// authority, request, project, basis or allowance, is asked to stop and gets its termination grace (the model call in
    /// progress keeps its input).
    ///
    /// Queued work then starts in its ticket's priority order (oldest first among equals) while the installation has a free
    /// place and its runs recorded fewer tokens within the last 24 hours than its daily token cap, its project stays under its
    /// own concurrency and the limit of its ticket's state, a code change only while no other code change of the same logical
    /// change holds its write reservation, and never two executions of one allowance at once. Work waiting for an
    /// infrastructure retry starts once it is due, and work of a held request does not start, nor is its completed change
    /// published before the hold ends. Queued work that was cancelled,
    /// or whose project is not active, ends as cancelled; work that fails its admission check ends with that reason without
    /// starting; queued analysis keeps waiting, without failing, while its baseline's model re-evaluation is pending. Starting
    /// marks the work running, starts its active time and fixes the operational settings of its executions; rounds are counted
    /// when each round begins.
    pub async fn tick(&self, ctx: &Ctx) -> Result<()> {
        self.ensure_admitting()?;
        if self.is_stopping() {
            return Ok(());
        }
        sync_review_targets(ctx, &self.context, None).await?;
        for (run_id, execution) in self.running_now() {
            match self.stored_run(ctx, &run_id).await {
                Ok(Some(run)) => self.stop_unadmitted(ctx, &run, &execution).await,
                _ => execution.abort(Stop { since: self.now() }),
            }
        }
        self.publish_left(ctx).await?;
        self.claim_queued(ctx, Claimant::Process, None).await.map(drop)
    }

    /// The dispatcher's pass. Queued work is claimed in the order and under the limits of [`tick`](Runs::tick), each claim
    /// recording the run's new conductor, which `conductors` then starts; the run advances only by that conductor's steps.
    ///
    /// A conductor whose start was not confirmed is started again, which never starts a second one — but for running work that
    /// has to stop, which [`judge_stops`](Runs::judge_stops) starts again only while the conductor's first step could still
    /// stop it by its deadline. A run whose confirmed conductor no longer runs gets a new conductor that continues from where
    /// the run stands, so a lost conductor neither ends nor repeats the run's work; queued work whose conductor is gone is
    /// claimed again like any queued work.
    ///
    /// Running work that has to stop is judged by [`judge_stops`](Runs::judge_stops), whose next due instant is the answer.
    /// With `picks`, the queued work that would take the free places now, in that order, is claimed as they answer: ticket
    /// work is claimed only on a read of its ticket made after it was picked, keeping its place meanwhile.
    pub async fn dispatch(
        &self,
        ctx: &Ctx,
        conductors: &dyn ConductorPort,
        picks: Option<&mut dyn ClaimPicks>,
    ) -> Result<Option<f64>> {
        self.ensure_admitting()?;
        if self.is_stopping() {
            return Ok(None);
        }
        sync_review_targets(ctx, &self.context, None).await?;
        // The running conductors are read only once a recorded one is old enough to have been lost.
        let mut live = LiveConductors::new(conductors);
        for run in self.listed_runs(ctx, None).await? {
            self.keep_conducted(ctx, &mut live, &run.value).await?;
        }
        let next = self.judge_stops(ctx, conductors, None).await?;
        self.claim_queued(ctx, Claimant::NewConductor(conductors), picks).await?;
        Ok(next)
    }

    /// Starts the run's conductor again while its start is unconfirmed, and replaces a lost one.
    async fn keep_conducted(&self, ctx: &Ctx, live: &mut LiveConductors<'_>, run: &Run) -> Result<()> {
        let Some(conductor) = run.conductor.get() else { return Ok(()) };
        if !conductor.confirmed {
            if self.must_stop(ctx, run).await {
                return Ok(());
            }
            return self.start_conductor(ctx, live.conductors, &run.id, &conductor.id).await;
        }
        // Work that has to stop is judged by its stop, without the takeover delay.
        let is_new = self.now() - conductor.since < CONDUCTOR_TAKEOVER_MS as f64;
        if is_new || self.must_stop(ctx, run).await || self.waits_for_hold(ctx, run).await? {
            return Ok(());
        }
        if conductor.ended != Some(true) {
            match live.read(ctx).await {
                Some(listed) if !listed.contains(&conductor.id) => {}
                _ => return Ok(()),
            }
        }
        // Plain queued work, cancelled and resumed or never claimed again, waits for an ordinary claim. A completed change whose
        // publication is still to be made is published by its new conductor, once its request is not held.
        let resumes = run.status == RunStatus::Running || matches!(&*run.stage, "worker_waiting" | "retry_waiting");
        let continues = |current: &Run| {
            is_unpublished(current) || (resumes && matches!(current.status, RunStatus::Running | RunStatus::Queued))
        };
        self.reassign(ctx, live.conductors, &run.id, &conductor.id, continues).await.map(drop)
    }

    /// Starts a recorded conductor and confirms it; an unconfirmed start is repeated by the next pass.
    pub(crate) async fn start_conductor(
        &self,
        ctx: &Ctx,
        conductors: &dyn ConductorPort,
        run_id: &str,
        conductor: &str,
    ) -> Result<()> {
        if conductors.start(ctx, run_id, conductor).await.is_err() {
            return Ok(());
        }
        let confirmed = self.change_run(ctx, run_id, |current| {
            let is_unconfirmed = current
                .value
                .conductor
                .get()
                .is_some_and(|recorded| recorded.id == conductor && !recorded.confirmed);
            is_unconfirmed.then(|| with_conductor(current, "confirmed", true).with("updatedAt", self.now()))
        });
        confirmed.await.map(drop)
    }

    /// Records that the executions of the conductors ended, as the end of each reported when it started a dispatcher pass: a
    /// run that still names one of them is no longer followed by it, whatever the running executions list — which may lag
    /// behind an execution's end — in this pass and every later one. Its stop is then judged like that of any run whose
    /// conductor ended, and its conductor is replaced as for a lost one. An execution's name is never started again, so the
    /// record never needs undoing.
    pub async fn conductors_ended(&self, ctx: &Ctx, ended: &[String]) -> Result<()> {
        if ended.is_empty() {
            return Ok(());
        }
        for run in self.listed_runs(ctx, None).await? {
            let Some(conductor) = run.value.conductor.get() else { continue };
            if conductor.id.is_empty() || conductor.ended == Some(true) || !ended.contains(&conductor.id) {
                continue;
            }
            self.change_run(ctx, &run.value.id, |current| {
                let recorded = current.value.conductor.get();
                let is_open =
                    recorded.is_some_and(|recorded| recorded.id == conductor.id && recorded.ended != Some(true));
                is_open.then(|| with_conductor(current, "ended", true))
            })
            .await?;
        }
        Ok(())
    }

    /// Records running work as having an unconfirmed end (unknown in stage `termination_unknown`), with its active time up to
    /// now; see [`judge_stops`](Runs::judge_stops). Its conductor stays recorded, so a step that still comes ends the work it
    /// follows. Nothing happens to work that is no longer running, or when the record cannot be written.
    ///
    /// The execution segment this ends — from the claim, or from the earliest active start or conductor of the work — gets its
    /// one span here, with the outcome unknown, as a step that marks its own work does; confirming the end later counts the end
    /// and adds no second span. The same write records that the segment's span went under the conductor the work names
    /// (`segmentSpanned`), so a step of that conductor still inside its execution, which ends the same segment later, sends
    /// none.
    pub async fn unconfirmed_end(&self, ctx: &Ctx, run_id: &str) {
        let marked = atomic(&*self.context.store, ctx, |ctx| async move {
            let current = self.required_run(&ctx, run_id).await?;
            let run = &current.value;
            if run.status != RunStatus::Running {
                return Ok(None);
            }
            let now = self.now();
            let conductor = run.conductor.get();
            let begins = [run.active_since, conductor.map(|conductor| conductor.since)];
            let segment_start = begins.into_iter().flatten().fold(now, js::min);
            let mut next = ended_active_time(current.object().clone(), run, now)
                .with("status", RunStatus::Unknown.as_str())
                .with("stage", "termination_unknown")
                .with("reason", Code::OutcomeUnknown.as_str());
            if run.retry.get().is_some() {
                next.set("retry", Value::Null);
            }
            let next = next
                .with("segmentSpanned", Value::or_null(conductor.map(|conductor| &conductor.id)))
                .with("updatedAt", now);
            Ok(Some((self.put_run(&ctx, next, run.revision).await?, segment_start)))
        });
        let Ok(Some((marked, segment_start))) = marked.await else { return };
        self.log_end(ctx, &marked).await;
        let end = ExecutionEnd {
            started: Some(segment_start),
            earlier_rounds: marked.value.attempts.len() as f64,
            ended: true,
            first_end: true,
        };
        self.observe_end(&marked.value, end);
    }
}

/// The run's record with a member of its conductor set.
pub(crate) fn with_conductor(run: &Entry<Run>, key: &str, value: impl Into<Value>) -> jsjson::Object {
    let conductor = run.object().object("conductor").cloned().unwrap_or_default();
    run.object().clone().with("conductor", conductor.with(key, value))
}
