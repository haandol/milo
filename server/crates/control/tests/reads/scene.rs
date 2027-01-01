use std::ops::Deref;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use control::SCHEDULE_MS;
use control_testkit::{Dispatch, Happening, Notice, Schedule, Scheduled, assert_holds, at, text_at, ticket};
use cstore::RunKind;
use futures::FutureExt;
use jsjson::{Object, Value, obj};
use platform::Dependencies;
use ports::{STEP_SLICE_MS, StepOutcome};
use store::Kind;

use crate::trackers::{Read, TimedTrackers};

/// How long a tick takes for the controller lease, and for the read of work whose end was not confirmed.
pub const LATENCY_MS: i64 = 200;

/// The dispatcher of a recorded test, whose trackers answer in their own time.
pub struct Scene {
    dispatch: Arc<Dispatch>,
    pub trackers: Arc<TimedTrackers>,
}

impl Deref for Scene {
    type Target = Arc<Dispatch>;

    fn deref(&self) -> &Arc<Dispatch> {
        &self.dispatch
    }
}

impl Scene {
    /// The one recorded test whose name contains `test` as its first pass found it, in an installation that runs that
    /// many runs at once; None skips the test.
    pub async fn at(test: &str, concurrency: usize) -> Option<Scene> {
        let dispatch = Dispatch::at(test, "dispatchPass", |all| Dependencies { concurrency, ..all }).await?;
        let trackers = TimedTrackers::of(&dispatch);
        Some(Scene { dispatch, trackers })
    }

    /// Runs as many scheduled passes a minute apart, which wait for no job: their announcements are lost.
    pub async fn passes(&self, start: i64, passes: usize, happenings: Vec<Happening>) -> Scheduled {
        let left = AtomicUsize::new(passes);
        let is_last = move || std::future::ready(left.fetch_sub(1, Ordering::Relaxed) == 1).boxed();
        let schedule = Schedule {
            start,
            passes,
            latency_ms: LATENCY_MS,
            happenings,
            is_settled: Some(Box::new(is_last)),
            announces: true,
            lost: usize::MAX,
            ..Schedule::default()
        };
        self.dispatch.schedule(schedule).await
    }

    /// Runs the pass that an announcement starts now.
    pub async fn announce(&self) {
        let notices = vec![Notice { at: self.clock.now(), ended: None }];
        self.dispatch.schedule(Schedule { notices, latency_ms: LATENCY_MS, ..Schedule::default() }).await;
    }

    /// Takes the first step of the run's conductor, which starts its work and leaves it running, and answers the conductor.
    pub async fn first_step(&self, run_id: &str) -> String {
        let conductor = self.conductor_of(run_id).await;
        self.runner.glance(true);
        assert_eq!(self.step(run_id, &conductor, STEP_SLICE_MS).await, StepOutcome::Continue);
        self.runner.glance(false);
        let run = self.record(Kind::Runs, run_id).await;
        assert_holds(&run, &[("status", "running".into())]);
        assert!(!text_at(&run, "workId").is_empty(), "no work started: {}", run.to_json());
        conductor
    }

    /// The conductor the run names, which it must.
    pub async fn conductor_of(&self, run_id: &str) -> String {
        let run = self.record(Kind::Runs, run_id).await;
        let conductor = text_at(&run, "conductor.id");
        assert!(!conductor.is_empty(), "no conductor: {}", run.to_json());
        conductor
    }

    pub async fn project_named(&self, name: &str) -> String {
        text_at(&self.one(Kind::Projects, |project| text_at(project, "name") == name).await, "id")
    }

    /// The request of the ticket.
    pub async fn request_of(&self, object_id: &str) -> Object {
        self.one(Kind::Requests, |request| text_at(request, "source.objectId") == object_id).await
    }

    pub async fn request_titled(&self, title: &str) -> Object {
        self.one(Kind::Requests, |request| text_at(request, "title") == title).await
    }

    /// The run of the kind for the request.
    pub async fn run_of(&self, kind: RunKind, request: &Object) -> Object {
        let request_id = request.text("id");
        let is_it = |run: &Object| text_at(run, "kind") == kind.as_str() && text_at(run, "requestId") == request_id;
        self.one(Kind::Runs, is_it).await
    }

    /// The project's records of the kind.
    pub async fn of_project(&self, kind: Kind, project_id: &str) -> Vec<Object> {
        self.matching(kind, |record| text_at(record, "projectId") == project_id).await
    }

    /// Changes an operation setting of the project's applied factory definition.
    pub async fn set_operation(&self, project_id: &str, name: &str, value: i64) {
        let is_product = |definition: &Object| {
            text_at(definition, "projectId") == project_id && text_at(definition, "goal") == "product"
        };
        let definition = self.one(Kind::FactoryDefinitions, is_product).await;
        self.edit(Kind::FactoryDefinitions, &definition.text("id"), |definition| {
            definition.object_mut("operations").expect("the operations").set(name, value);
        })
        .await;
    }

    /// Records on the run, which ended, that its model used these tokens now.
    pub async fn spend(&self, run_id: &str, tokens: i64) {
        let used = |run: &mut Object| {
            run.set("model", "gpt-test");
            run.set("toolVersion", "codex-test");
            run.set("usage", obj! { "inputTokens" => tokens, "outputTokens" => 0, "totalTokens" => tokens });
            run.set("updatedAt", self.clock.now());
        };
        self.edit(Kind::Runs, run_id, used).await;
    }

    /// Fails unless the run runs under a conductor whose start was confirmed.
    pub async fn assert_started(&self, run_id: &str) {
        let run = self.record(Kind::Runs, run_id).await;
        assert_holds(&run, &[("status", "running".into()), ("conductor.confirmed", true.into())]);
    }

    /// Fails unless the queued run is as it was: queued, without a conductor and at its revision.
    pub async fn assert_still_queued(&self, before: &Object) {
        let run = self.record(Kind::Runs, &before.text("id")).await;
        let queued = [
            ("status", "queued".into()),
            ("conductor", Value::Null),
            ("revision", before.member("revision").clone()),
        ];
        assert_holds(&run, &queued);
    }

    /// Fails unless the request is as it was, and not held.
    pub async fn assert_unchanged(&self, before: &Object) {
        let request = self.record(Kind::Requests, &before.text("id")).await;
        let unchanged = |path| (path, at(before, path).clone());
        let expected = [unchanged("state"), unchanged("ticket"), unchanged("revision"), ("hold", Value::Null)];
        assert_holds(&request, &expected);
    }

    /// A person moves the ticket to the state at the instant, which nothing tells Milo.
    pub fn moves(&self, at: i64, object_id: &str, state: &str) -> Happening {
        let (tracker, object_id) = (self.tracker.clone(), object_id.to_owned());
        let moved = numbered(state, &object_id);
        Happening::new(at, async move { tracker.set_ticket(&object_id, moved) })
    }
}

/// The ticket in the state, whose key has the number of its id.
pub fn numbered(state: &str, object_id: &str) -> events::TicketMetadata {
    ticket(state, object_id.parse().expect("the number of a ticket"))
}

/// The code work of ticket 701, which the first scheduled pass gave a conductor and whose round then goes on, while Milo
/// reads the ticket again at its project's polling interval.
pub struct RunningWork {
    pub scene: Scene,
    /// When the first scheduled pass came.
    pub first: i64,
    pub project: String,
    pub run_id: String,
    earlier_reads: usize,
}

impl Deref for RunningWork {
    type Target = Scene;

    fn deref(&self) -> &Scene {
        &self.scene
    }
}

impl RunningWork {
    /// The work once its first round runs. What the trackers of other projects answer the first pass, a test sets before.
    pub async fn begin(scene: Scene) -> RunningWork {
        scene.tracker.set_ticket("701", numbered("In Progress", "701"));
        scene.runner.hold();
        let run = scene.run_of(RunKind::Change, &scene.request_of("701").await).await;
        let first = scene.clock.now();
        scene.passes(first, 1, Vec::new()).await;
        scene.first_step(&run.text("id")).await;
        let earlier_reads = scene.trackers.reads().len();
        RunningWork { first, project: run.text("projectId"), run_id: run.text("id"), earlier_reads, scene }
    }

    /// When the scheduled pass comes that follows the first one by as many minutes.
    pub fn minute(&self, minute: i64) -> i64 {
        self.first + minute * SCHEDULE_MS
    }

    /// Runs the scheduled passes of the first minutes after the first pass.
    pub async fn passes_after(&self, passes: usize, happenings: Vec<Happening>) -> Scheduled {
        self.passes(self.minute(1), passes, happenings).await
    }

    /// The run of the work.
    pub async fn run(&self) -> Object {
        self.scene.record(Kind::Runs, &self.run_id).await
    }

    /// The reads of tickets through the scope's connection since the work began.
    pub fn reads(&self, scope: &str) -> Vec<Read> {
        let mut reads = self.trackers.reads().split_off(self.earlier_reads);
        reads.retain(|read| read.scope == scope);
        reads
    }

    /// When each read of the ticket that was answered was sent.
    pub fn read_at(&self) -> Vec<i64> {
        let reads = self.reads(REPOSITORY);
        reads.iter().filter(|read| read.answered("701")).map(|read| read.sent).collect()
    }

    /// Fails unless the ticket's move out of the work states asked the work to stop within `ms`, and holds its request.
    pub async fn assert_stopped_within(&self, ms: i64, moved_at: i64) {
        let run = self.run().await;
        assert_holds(&run, &[("cancelRequested", true.into())]);
        let asked_after = control_testkit::number_at(&run, "cancelRequestedAt") - moved_at;
        assert!((0..=ms).contains(&asked_after), "the stop was asked for {asked_after} ms after the move");
        let request = self.scene.record(Kind::Requests, &text_at(&run, "requestId")).await;
        assert_holds(&request, &[("hold.reason", "inactive".into())]);
    }
}

/// The scope of the connection of the project whose work runs.
pub const REPOSITORY: &str = "team/repository";
