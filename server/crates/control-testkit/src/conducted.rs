use std::sync::{Arc, OnceLock};

use control::TERMINATION_GRACE_MS;
use ctx::Ctx;
use jsjson::{Object, Value};
use ports::StepOutcome;
use store::Kind;

use crate::{Case, Dispatch, Happening, Schedule, Scheduled, World, assert_holds, number_at, recorded, text_at};

/// Code work whose conductor's first step started a round that goes on, what happens to it then, and the steps of the
/// conductor that takes the place of the first.
pub struct ConductedWork {
    pub dispatch: Arc<Dispatch>,
    pub run: String,
    /// The first conductor, which runs until the test ends it.
    pub conductor: String,
    pub execution: String,
    /// When its cancellation was asked for.
    stop: OnceLock<i64>,
}

impl ConductedWork {
    /// The code work of the one recorded test whose name contains `test`, whose first recorded call is its conductor's
    /// first step; None skips the test.
    pub async fn at(test: &str) -> Option<Arc<ConductedWork>> {
        let case = recorded().case(test);
        let world = World::at(case.call("runs.advance", 0), |all| all).await?;
        Some(ConductedWork::over(world, case).await)
    }

    /// The same in a world whose services a test changed.
    pub async fn over(world: World, case: &'static Case) -> Arc<ConductedWork> {
        let dispatch = Dispatch::over(world, case);
        let queued = dispatch.one(Kind::Runs, |run| text_at(run, "kind") == "change").await;
        let (run, conductor) = (text_at(&queued, "id"), text_at(&queued, "conductor.id"));
        // The dispatch that claimed the work came before the recorded test's first call.
        dispatch.conductors.keep(&run, &conductor);
        dispatch.runner.hold();
        dispatch.start_round(&run, &conductor).await;
        let running = dispatch.record(Kind::Runs, &run).await;
        assert_holds(&running, &[("rounds", 1.into())]);
        let execution = text_at(&running, "workId");
        Arc::new(ConductedWork { dispatch, run, conductor, execution, stop: OnceLock::new() })
    }

    pub async fn record(&self) -> Object {
        self.dispatch.record(Kind::Runs, &self.run).await
    }

    pub async fn is_running(&self) -> bool {
        text_at(&self.record().await, "status") == "running"
    }

    /// A person cancels the work. Answers when that was asked for.
    pub async fn cancel(&self) -> i64 {
        let stop = self.dispatch.cancel(&self.run).await;
        self.stop.set(stop).expect("the first cancellation");
        stop
    }

    /// When the cancellation was asked for.
    pub fn stop(&self) -> i64 {
        *self.stop.get().expect("a cancellation")
    }

    /// The cancellation as something that happens then.
    pub fn cancelled(self: &Arc<Self>, at: i64) -> Happening {
        let work = self.clone();
        Happening::new(at, async move {
            work.cancel().await;
        })
    }

    /// The execution of the first conductor ends then, after a step that failed past its retries for example.
    pub fn conductor_ends(self: &Arc<Self>, at: i64) -> Happening {
        let work = self.clone();
        Happening::new(at, async move { work.dispatch.conductors.end(&work.conductor) })
    }

    /// Runs passes as [`Dispatch::schedule`] does, and lets the conductor that replaces the first take its steps, whatever
    /// the passes do meanwhile.
    pub async fn schedule(self: &Arc<Self>, schedule: Schedule) -> Scheduled {
        let (goes_on, end) = self.dispatch.ctx.with_cancel();
        let steps = tokio::spawn(self.clone().take_steps_of_the_next(goes_on));
        let scheduled = self.dispatch.schedule(schedule).await;
        drop(end);
        steps.await.expect("the steps of the new conductor");
        scheduled
    }

    /// Takes the steps of the conductor that replaces the first as its execution does: the first two seconds after it was
    /// recorded, and each other ten seconds after the one before, until one ends the work.
    async fn take_steps_of_the_next(self: Arc<Self>, goes_on: Ctx) {
        let clock = &self.dispatch.clock;
        let next = loop {
            let started = self.dispatch.conductors.started();
            if let Some(next) = started.into_iter().find(|started| started.conductor != self.conductor) {
                break next.conductor;
            }
            if goes_on.run(clock.pass(10)).await.is_err() {
                return;
            }
        };
        let recorded_at = number_at(&self.record().await, "conductor.since");
        let mut next_step = recorded_at + 2_000;
        while goes_on.run(clock.until(next_step)).await.is_ok() {
            if self.dispatch.step(&self.run, &next, 2_000).await != StepOutcome::Continue {
                return;
            }
            next_step = clock.now() + 10_000;
        }
    }

    /// The conductors started, in order.
    pub fn conductors_started(&self) -> Vec<String> {
        self.dispatch.conductors.started().into_iter().map(|started| started.conductor).collect()
    }

    /// Fails unless the work ended with that status and its execution stopped, after one round and with nothing written
    /// outside. Answers when it ended.
    pub async fn assert_ended(&self, status: &str) -> i64 {
        let ended = self.record().await;
        assert_holds(&ended, &[("status", status.into()), ("rounds", 1.into()), ("conductor", Value::Null)]);
        self.assert_execution_stopped();
        self.assert_nothing_else();
        number_at(&ended, "updatedAt")
    }

    /// Fails unless the work shows an end that nobody could confirm, after one round and with nothing written outside.
    /// Answers when it was marked.
    pub async fn assert_marked(&self) -> i64 {
        let marked = self.record().await;
        let unconfirmed = [
            ("status", "unknown".into()),
            ("stage", "termination_unknown".into()),
            ("rounds", 1.into()),
            ("activeSince", Value::Null),
        ];
        assert_holds(&marked, &unconfirmed);
        self.assert_nothing_else();
        number_at(&marked, "updatedAt")
    }

    /// Fails unless the run still names its first conductor and no other was started.
    pub async fn assert_first_conductor_kept(&self) {
        assert_holds(&self.record().await, &[("conductor.id", (&*self.conductor).into())]);
        assert_eq!(self.conductors_started(), [&*self.conductor]);
    }

    /// Fails unless the passes left the stopping work to its first conductor past its grace, whose next step ends it. An end
    /// that late is unconfirmed, and the execution is cancelled by the time the step answers all the same.
    pub async fn assert_left_to_its_conductor(&self) {
        let clock = &self.dispatch.clock;
        let passed = clock.now() - self.stop();
        assert!(passed > TERMINATION_GRACE_MS, "the passes ended {passed} ms after the stop");
        assert_holds(&self.record().await, &[("status", "running".into()), ("stage", "stopping".into())]);
        self.assert_first_conductor_kept().await;
        assert_eq!(self.dispatch.step(&self.run, &self.conductor, 5_000).await, StepOutcome::End);
        self.assert_marked().await;
        assert_holds(&self.record().await, &[("conductor", Value::Null)]);
        self.assert_execution_stopped();
    }

    /// Fails unless the one execution of the work is stopped.
    #[track_caller]
    pub fn assert_execution_stopped(&self) {
        assert!(!self.dispatch.runner.is_running(&self.execution), "its execution still runs");
    }

    /// Fails if another round was started or anything was written outside.
    #[track_caller]
    pub fn assert_nothing_else(&self) {
        assert_eq!(self.dispatch.runner.builds(), [&*self.execution]);
        let written = |operation: &&str| matches!(*operation, "publish" | "merge");
        assert!(!self.dispatch.source.operations().iter().any(written));
    }
}
