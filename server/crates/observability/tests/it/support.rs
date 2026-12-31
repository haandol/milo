//! What the tests of the services share: a store without records, telemetry ports, and the world of a delivered request.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use base::Result;
use ctx::Ctx;
use jsjson::Object;
use platform::{Context, Dependencies, StateStore};
use replaytest::Time;
use store::{Boxed, Kind, Redactor, Store, Transactions, atomic};
use storetest::Table;
use telemetry::{Batch, Port, Value};

use crate::recording::RECORDING;

/// What [`NoRecords`] redacts.
pub const SECRET: &str = "sk-live-123";

/// The store of a test that reads no record: it redacts [`SECRET`], and any other operation fails the test.
pub struct NoRecords;

impl Transactions for NoRecords {
    fn atomic_dyn<'a>(
        &'a self,
        _: &'a Ctx,
        _: &'a (dyn Fn(Ctx) -> Boxed<'a, Result<()>> + Send + Sync),
    ) -> Boxed<'a, Result<()>> {
        unreachable!("this test writes no record")
    }
}

#[async_trait]
impl StateStore for NoRecords {
    fn inner(&self) -> &dyn StateStore {
        unreachable!("this test reads no record")
    }

    async fn redactor(&self, _: &Ctx, _: &str) -> Result<Redactor> {
        Ok(Redactor::of([SECRET.to_owned()]))
    }
}

/// A telemetry port that keeps what it is given.
#[derive(Default)]
pub struct Kept {
    batches: Mutex<Vec<Batch>>,
}

impl Kept {
    pub fn batches(&self) -> Vec<Batch> {
        self.batches.lock().unwrap().clone()
    }
}

#[async_trait]
impl Port for Kept {
    fn enabled(&self) -> bool {
        true
    }

    fn region(&self) -> Option<&str> {
        None
    }

    fn emit(&self, batch: Batch) {
        self.batches.lock().unwrap().push(batch);
    }

    async fn flush(&self) {}

    async fn query(&self, _: &Ctx, _: &str) -> Value {
        Value::Unknown("fixture".to_owned())
    }
}

/// A context over a store without records, whose time is `time`.
pub fn context(telemetry: Arc<dyn Port>, time: &Time) -> Arc<Context> {
    let time = time.clone();
    let dependencies =
        Dependencies { telemetry, clock: Arc::new(move || time.now()), ..Dependencies::new(Arc::new(NoRecords)) };
    Arc::new(Context::new(dependencies).expect("a context"))
}

/// A project whose one request is delivered: its change run is completed, and its pull request is open with its registered
/// check and its required CI passed.
pub struct World {
    pub ctx: Ctx,
    pub table: Table,
    pub store: Arc<Store>,
    pub time: Time,
    pub project_id: String,
    pub request_id: String,
    pub run_id: String,
    pub pull_id: String,
}

impl World {
    /// The world on a table of the test's own; None skips the test.
    pub async fn start() -> Option<World> {
        let is_delivered = |test: &str| test.ends_with("with no project or request text");
        let case = RECORDING.cases.iter().rfind(|case| case.call == "snapshot" && is_delivered(&case.test));
        let case = case.expect("the recorded call of a delivered request");
        let table = Table::create().await?;
        let ctx = Ctx::background();
        table.replace(&RECORDING.state(case).expect("its records")).await;
        let store = apitest::store(&table);
        let secret = case.secrets.first().expect("the project's credential");
        let saved = atomic(&*store, &ctx, |ctx| {
            let store = &store;
            async move { store.save_secret(&ctx, &secret.project_id, &secret.id, &secret.credential).await }
        });
        saved.await.expect("the saved credential");
        let mut world = World {
            ctx,
            table,
            store,
            time: Time::new(case.now as i64),
            project_id: secret.project_id.clone(),
            request_id: String::new(),
            run_id: String::new(),
            pull_id: String::new(),
        };
        let pull = world.listed(Kind::Pulls).await.remove(0);
        world.request_id = world.listed(Kind::Requests).await[0].text("id");
        (world.pull_id, world.run_id) = (pull.text("id"), pull.text("runId"));
        Some(world)
    }

    /// The dependencies of a context over the world, for a test to add to.
    pub fn dependencies(&self) -> Dependencies {
        let time = self.time.clone();
        Dependencies { clock: Arc::new(move || time.now()), ..Dependencies::new(self.store.clone()) }
    }

    pub async fn listed(&self, kind: Kind) -> Vec<Object> {
        records::listed_objects(&self.ctx, &*self.store, kind, None).await.expect("the records")
    }

    pub async fn record(&self, kind: Kind, id: &str) -> Object {
        let record = records::stored_object(&self.ctx, &*self.store, kind, id).await.expect("a read");
        record.unwrap_or_else(|| panic!("no {kind} {id}"))
    }

    /// Changes the record as another writer does.
    pub async fn edit(&self, kind: Kind, id: &str, change: impl FnOnce(Object) -> Object) {
        let record = self.record(kind, id).await;
        let revision = record.number("revision").expect("a revision");
        self.put(&*self.store, kind, change(record), revision as i64).await;
    }

    /// Stores a changed copy of the record under another id.
    pub async fn copy(&self, kind: Kind, id: &str, copy_id: &str, change: impl FnOnce(Object) -> Object) {
        self.put(&*self.store, kind, change(self.record(kind, id).await.with("id", copy_id)), 0).await;
    }

    /// Stores the record's next revision after `expected` through the store; 0 creates it.
    pub async fn put(&self, store: &dyn StateStore, kind: Kind, record: Object, expected: i64) {
        let record = &record;
        let put = atomic(store, &self.ctx, |ctx| async move {
            store.put(&ctx, kind, record.to_json().into(), expected).await
        });
        put.await.unwrap_or_else(|error| panic!("{kind}: {error:?}"));
    }

    /// The canary's actions among the project's audit entries, oldest first.
    pub async fn canary_actions(&self) -> Vec<String> {
        let entries = self.store.history(&self.ctx, &self.project_id, 0, 100).await.expect("the audit entries");
        entries.into_iter().map(|entry| entry.action).filter(|action| action.starts_with("canary.")).collect()
    }
}
