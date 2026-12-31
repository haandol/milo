use std::sync::Arc;
use std::time::Duration;

use base::Result;
use control::{Application, PassOptions, ProjectTicks, Status, dispatch_pass};
use control_loop::{Loop, LoopServices};
use cstore::{ControlAction, ControlJob, Run, User};
use ctx::Ctx;
use jsjson::{Object, Raw};
use platform::Dependencies;
use replaytest::{RecordedSecret, Records};
use routes::Deferral;
use schemaset::Document as Contract;
use serde::de::DeserializeOwned;
use services::{Services, new_context};
use store::{Kind, Store, atomic};
use storetest::{Document, Table};

use crate::recorded::{Call, recorded};
use crate::{FakeConductors, FakeLeases, FakeRunner, FakeSource, FakeTracker, TestClock};

/// The composed services over a table of the test's own, with a clock and external ports that do as the test tells them.
///
/// The process of the world is one of a deployment: [`World::pass`] runs a dispatcher pass in it, and the runs' `advance`
/// a conductor's step. Another process over the same records is [`World::another`]'s.
pub struct World {
    /// A context that never ends.
    pub ctx: Ctx,
    pub table: Arc<Table>,
    pub store: Arc<Store>,
    pub clock: Arc<TestClock>,
    pub leases: Arc<FakeLeases>,
    pub conductors: Arc<FakeConductors>,
    pub tracker: Arc<FakeTracker>,
    pub runner: Arc<FakeRunner>,
    pub source: Arc<FakeSource>,
    pub services: Arc<Services>,
    /// What the services were composed with.
    pub dependencies: Dependencies,
    project_ticks: Arc<ProjectTicks>,
}

impl World {
    /// A world without a record whose clock shows `now`; None skips the test. `configure` changes what the services are
    /// composed with: two runs at once, the origins of GitHub and CodeCommit and the fake ports.
    pub async fn new(now: i64, configure: impl FnOnce(Dependencies) -> Dependencies) -> Option<World> {
        let table = Arc::new(Table::create().await?);
        let store = apitest::store(&table);
        let clock = TestClock::starting_at(now);
        let tracker = Arc::new(FakeTracker::new(clock.clone()));
        let (runner, source) = (Arc::new(FakeRunner::new()), Arc::new(FakeSource::new()));
        let origins = ["https://api.github.com", "https://codecommit.ap-northeast-1.amazonaws.com"];
        let dependencies = configure(Dependencies {
            source: Some(source.clone()),
            events: Some(tracker.clone()),
            runner: Some(runner.clone()),
            origins: origins.map(str::to_owned).to_vec(),
            concurrency: 2,
            clock: clock.read(),
            ..Dependencies::new(store.clone())
        });
        Some(World {
            ctx: Ctx::background(),
            leases: Arc::new(FakeLeases::new(clock.clone(), 0)),
            conductors: Arc::new(FakeConductors::new(clock.clone())),
            services: composed(&dependencies),
            table,
            store,
            clock,
            tracker,
            runner,
            source,
            dependencies,
            project_ticks: Arc::default(),
        })
    }

    /// A world with the records a recorded call began with, at its instant.
    pub async fn at(call: &Call, configure: impl FnOnce(Dependencies) -> Dependencies) -> Option<World> {
        let world = World::new(call.now, configure).await?;
        world.table.seed(&recorded().documents(call.before)).await;
        world.save_secrets(&call.secrets).await;
        world.register(&call.sensitive);
        Some(world)
    }

    /// Another process over the same records and ports, with a state of its own.
    pub fn another(&self) -> World {
        self.another_with(|all| all)
    }

    /// The same whose services `configure` composes with something else, such as a clock of its own.
    pub fn another_with(&self, configure: impl FnOnce(Dependencies) -> Dependencies) -> World {
        let dependencies = configure(self.dependencies.clone());
        World {
            ctx: self.ctx.clone(),
            table: self.table.clone(),
            store: self.store.clone(),
            clock: self.clock.clone(),
            leases: self.leases.clone(),
            conductors: self.conductors.clone(),
            tracker: self.tracker.clone(),
            runner: self.runner.clone(),
            source: self.source.clone(),
            services: composed(&dependencies),
            dependencies,
            project_ticks: Arc::default(),
        }
    }

    /// Lets the control loop drive the features as `change` leaves them, for a test that observes or delays one. It is
    /// for a world whose services nothing shares yet.
    pub fn rewire(&mut self, change: impl FnOnce(&mut LoopServices)) {
        let services = Arc::get_mut(&mut self.services).expect("the services before anything shares them");
        change(&mut services.loop_services);
        services.control_loop = Arc::new(Loop::new(services.context.clone(), services.loop_services.clone()));
    }

    /// What the passes of this process run on. A test replaces a part of it with one of its own:
    /// `Application { runs, ..world.application() }`.
    pub fn application(&self) -> Application {
        let application = Application::new(self.store.clone(), self.services.clone());
        Application { leases: self.leases.clone(), project_ticks: self.project_ticks.clone(), ..application }
    }

    /// Runs a pass that does not wait for its telemetry.
    pub async fn pass(&self, options: PassOptions) -> Result<Status> {
        let options = PassOptions { telemetry_wait: Duration::ZERO, ..options };
        dispatch_pass(&self.ctx, &self.application(), self.conductors.clone(), options).await
    }

    /// Runs the pass the schedule starts now.
    pub async fn scheduled_pass(&self) -> Result<Status> {
        self.pass(PassOptions { scheduled_at: Some(self.clock.now()), ..PassOptions::default() }).await
    }

    /// Runs the pass of a notification.
    pub async fn notified_pass(&self) -> Result<Status> {
        self.pass(PassOptions { is_notified: true, ..PassOptions::default() }).await
    }

    /// Records the user's intent for the work, as the API does.
    pub async fn enqueue(&self, actor_id: &str, project_id: &str, work: Deferral<'_>) -> Result<ControlJob> {
        let context = &self.services.context;
        let job = routes::enqueue(&self.ctx, context, actor_id, project_id, &work).await?;
        Ok(job.value)
    }

    /// The same for work without a revision or examples.
    pub async fn ask(
        &self,
        actor_id: &str,
        project_id: &str,
        action: ControlAction,
        target_id: &str,
    ) -> Result<ControlJob> {
        self.enqueue(actor_id, project_id, Deferral::new(action, target_id)).await
    }

    /// Writes the record as the next revision of the one the store holds, and answers it as stored.
    pub async fn put(&self, kind: Kind, record: Object) -> Object {
        let (store, held, raw) = (&*self.store, revision(&record), Raw::from(record.to_json()));
        let stored = atomic(store, &self.ctx, |ctx| {
            let raw = raw.clone();
            async move { store.put(&ctx, kind, raw, held).await }
        });
        stored.await.expect("the record to put").object().expect("a record")
    }

    /// Changes the record the store holds.
    pub async fn edit(&self, kind: Kind, id: &str, change: impl FnOnce(&mut Object)) -> Object {
        let mut record = self.record(kind, id).await;
        change(&mut record);
        self.put(kind, record).await
    }

    /// The record, which must be there.
    pub async fn record(&self, kind: Kind, id: &str) -> Object {
        self.find(kind, id).await.unwrap_or_else(|| panic!("no {kind} {id}"))
    }

    pub async fn find(&self, kind: Kind, id: &str) -> Option<Object> {
        let record = self.store.get(&self.ctx, kind, id).await.expect("the store's answer");
        record.map(|record| record.object().expect("a record"))
    }

    /// Every record of the kind.
    pub async fn list(&self, kind: Kind) -> Vec<Object> {
        let records = self.store.list(&self.ctx, kind, None).await.expect("the store's answer");
        records.iter().map(|record| record.object().expect("a record")).collect()
    }

    /// The records of the kind that match.
    pub async fn matching(&self, kind: Kind, matches: impl Fn(&Object) -> bool) -> Vec<Object> {
        let mut records = self.list(kind).await;
        records.retain(matches);
        records
    }

    /// The one record of the kind that matches.
    pub async fn one(&self, kind: Kind, matches: impl Fn(&Object) -> bool) -> Object {
        let mut found = self.matching(kind, matches).await;
        assert_eq!(found.len(), 1, "matching {kind}: {found:?}");
        found.remove(0)
    }

    /// The record as the contract's type.
    pub async fn read<T: Contract + DeserializeOwned>(&self, id: &str) -> T {
        jsjson::from_value(self.record(Kind::of::<T>(), id).await.into()).expect("a record of the contract")
    }

    pub async fn run(&self, id: &str) -> Run {
        self.read(id).await
    }

    pub async fn user(&self, id: &str) -> User {
        self.read(id).await
    }

    /// Every record.
    pub async fn records(&self) -> Records {
        let mut records = Records::default();
        for document in self.table.state().await.documents {
            records.insert(Kind::parse(&document.kind).expect("a record's kind"), document.id, document.body);
        }
        records
    }

    /// Writes what the recorded test wrote between two of its calls, outside the control plane: each record that differs
    /// between the end of `from` and the start of `to`, as `to` began with it.
    pub async fn replay(&self, from: &Call, to: &Call) {
        self.replay_where(from, to, |_, _| true).await;
    }

    /// Writes the part of it that `picks` takes, asked with a record's kind and whether the test made the record, for a
    /// test that lets the services do the rest themselves.
    pub async fn replay_where(&self, from: &Call, to: &Call, picks: impl Fn(Kind, bool) -> bool) {
        let (left, met) = (recorded().records(from.after), recorded().records(to.before));
        for kind in met.kinds() {
            let changed = met.of(kind).filter(|(id, json)| {
                let earlier = left.json(kind, id);
                earlier != Some(json) && picks(kind, earlier.is_none())
            });
            self.write(kind, changed.map(|(id, _)| met.object(kind, id)).collect()).await;
        }
        if picks(Kind::Memberships, false) {
            let removed = left.of(Kind::Memberships).map(|(id, _)| id);
            self.remove_memberships(removed.filter(|id| met.json(Kind::Memberships, id).is_none())).await;
        }
        self.save_secrets(&to.secrets).await;
        self.register(&to.sensitive);
    }

    /// Removes the memberships, the one kind of record that ends by being removed.
    async fn remove_memberships<'a>(&self, ids: impl Iterator<Item = &'a str>) {
        let store = &*self.store;
        for id in ids {
            let removed = atomic(store, &self.ctx, |ctx| async move { store.remove_membership(&ctx, id).await });
            removed.await.expect("a membership to remove");
        }
    }

    /// Writes recorded records as another process did: each at its own revision, or as the next of the one the store
    /// holds.
    pub async fn write(&self, kind: Kind, records: Vec<Object>) {
        let mut documents = Vec::new();
        for mut record in records {
            let (id, project_id) = (record.text("id"), record.text("projectId"));
            let next = self.find(kind, &id).await.map_or(1, |held| revision(&held) + 1);
            let revision = revision(&record).max(next);
            record.set("revision", revision as f64);
            documents.push(Document::new(kind.as_str(), id, project_id, revision, record.to_json()));
        }
        self.table.write(&documents).await;
    }

    /// Saves the credentials the store does not hold yet.
    async fn save_secrets(&self, secrets: &[RecordedSecret]) {
        let store = &*self.store;
        let saved = atomic(store, &self.ctx, |ctx| async move {
            for RecordedSecret { project_id, id, credential } in secrets {
                if store.secret(&ctx, project_id, id).await.is_err() {
                    store.save_secret(&ctx, project_id, id, credential).await?;
                }
            }
            Ok(())
        });
        saved.await.expect("the project credentials");
    }

    fn register(&self, sensitive: &[String]) {
        for value in sensitive {
            self.store.register_sensitive_value(value);
        }
    }
}

fn revision(record: &Object) -> i64 {
    record.number("revision").unwrap_or_default() as i64
}

/// The services of a process.
fn composed(dependencies: &Dependencies) -> Arc<Services> {
    Arc::new(Services::new(new_context(dependencies.clone()).expect("the context of the services")))
}
