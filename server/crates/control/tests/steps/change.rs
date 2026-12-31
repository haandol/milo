use std::ops::Deref;
use std::sync::Arc;

use base::Result;
use control::{PassOptions, StepAnswer, StepLimits, conductor_step};
use control_testkit::{Case, Dispatch, World, recorded, text_at};
use jsjson::{Object, obj};
use store::Kind;

/// A recorded test's one change run, which waits for a conductor.
pub struct Change {
    pub dispatch: Arc<Dispatch>,
    pub run: String,
}

impl Deref for Change {
    type Target = Dispatch;

    fn deref(&self) -> &Dispatch {
        &self.dispatch
    }
}

/// A pass whose handoff has come: it runs one tick, and nothing beside it goes on.
pub fn one_tick() -> PassOptions {
    PassOptions { budget_ms: 0, handoff_by: Some(0), ..PassOptions::default() }
}

/// The state machine's input to a conductor's step after `steps_taken` others.
pub fn step_event(run_id: &str, conductor: &str, steps_taken: i64) -> Object {
    obj! { "runId" => run_id, "conductor" => conductor, "loop" => steps_taken }
}

/// Takes the step of the event in a process, for no longer than the limits let it.
pub async fn step_within(process: &World, event: &Object, limits: StepLimits) -> Result<StepAnswer> {
    let (runs, telemetry) = (&*process.services.runs, &*process.services.factory_telemetry);
    let event = event.to_json();
    conductor_step(&process.ctx, runs, telemetry, &*process.conductors, event.as_bytes(), limits).await
}

impl Change {
    /// The run of the test whose name contains `test`, as the test's first pass found it; None skips the test.
    pub async fn queued(test: &str) -> Option<Change> {
        let case = recorded().case(test);
        let world = World::at(case.call("dispatchPass", 0), |all| all).await?;
        Some(Change::over(world, case).await)
    }

    /// The run in a world whose services a test changed.
    pub async fn over(world: World, case: &'static Case) -> Change {
        let is_queued = |run: &Object| text_at(run, "kind") == "change" && text_at(run, "status") == "queued";
        let run = text_at(&world.one(Kind::Runs, is_queued).await, "id");
        Change { dispatch: Dispatch::over(world, case), run }
    }

    pub async fn record(&self) -> Object {
        self.dispatch.record(Kind::Runs, &self.run).await
    }

    /// The conductor the run names; empty for none.
    pub async fn conductor(&self) -> String {
        text_at(&self.record().await, "conductor.id")
    }

    /// Gives the run its conductor in a pass, and answers which.
    pub async fn claimed(&self) -> String {
        self.pass(one_tick()).await;
        let conductor = self.conductor().await;
        assert!(!conductor.is_empty(), "the pass started no conductor");
        conductor
    }

    /// The conductors started, in order.
    pub fn conductors_started(&self) -> Vec<String> {
        self.conductors.started().into_iter().map(|started| started.conductor).collect()
    }

    /// Takes the step of the event in a process.
    pub async fn step_in(&self, process: &World, event: &Object) -> Result<StepAnswer> {
        step_within(process, event, StepLimits::default()).await
    }

    /// Takes the step of the event.
    pub async fn step(&self, event: &Object) -> Result<StepAnswer> {
        self.step_in(self, event).await
    }

    /// Takes a step that ends as soon as the build it starts or follows runs, which it leaves running.
    pub async fn held_step(&self, process: &World, event: &Object) -> StepAnswer {
        self.runner.glance(true);
        let answer = self.step_in(process, event).await;
        self.runner.glance(false);
        answer.expect("a step that ends")
    }

    /// How often the source provider was asked for the operation.
    pub fn asked(&self, operation: &str) -> usize {
        self.source.operations().into_iter().filter(|asked| *asked == operation).count()
    }
}
