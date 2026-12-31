//! What a recorded call is made on.

use std::sync::atomic::{AtomicI64, Ordering::SeqCst};
use std::sync::{Arc, Mutex, PoisonError};

use ctx::Ctx;
use platform::{Context, Dependencies};
use store::{Kind, Store, atomic};
use storetest::Table;

use crate::{Case, Fixture, RecordedSecret, RecordedSource, Records};

/// What one recorded call is made on: a store that holds the records, credentials and sensitive values it started from,
/// and a context over it with the time of the call and a source provider that answers as recorded.
pub struct World {
    pub table: Arc<Table>,
    pub ctx: Ctx,
    /// The store itself; the services use the context's, which wraps it.
    pub store: Arc<Store>,
    pub context: Arc<Context>,
    pub source: Arc<RecordedSource>,
    pub time: Time,
    pub hooks: HookCalls,
}

/// The time of a call, in milliseconds since the epoch. Its clones share it.
#[derive(Clone)]
pub struct Time(Arc<AtomicI64>);

impl Time {
    pub fn new(now: i64) -> Time {
        Time(Arc::new(AtomicI64::new(now)))
    }

    pub fn now(&self) -> i64 {
        self.0.load(SeqCst)
    }

    pub fn set(&self, now: i64) {
        self.0.store(now, SeqCst);
    }
}

/// Notes the functions of other features that a call uses, in order. Its clones share the notes.
#[derive(Clone, Default)]
pub struct HookCalls(Arc<Mutex<Vec<String>>>);

impl HookCalls {
    /// Notes that the hook was called for the record `id`.
    pub fn note(&self, hook: &str, id: &str) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).push(format!("{hook} {id}"));
    }

    /// The calls as [`Case::hooks`] tells the recorded ones.
    pub fn all(&self) -> Vec<String> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl World {
    /// The world of a recorded call on a table of the test's own; None skips the test. `configure` completes or wraps the
    /// dependencies of the context, such as with the rule of a request's decision basis.
    pub async fn start(
        fixture: &Fixture,
        case: &Case,
        configure: impl FnOnce(Dependencies) -> Dependencies,
    ) -> Option<World> {
        let table = Arc::new(Table::create().await?);
        Some(World::on(table, fixture, case, configure).await)
    }

    /// The world of a recorded call on this table, which then holds nothing of a call before it (see
    /// [`on_threads`](crate::on_threads)).
    pub async fn on(
        table: Arc<Table>,
        fixture: &Fixture,
        case: &Case,
        configure: impl FnOnce(Dependencies) -> Dependencies,
    ) -> World {
        table.replace(&fixture.documents(case.before)).await;
        let store = apitest::store(&table);
        let ctx = Ctx::background();
        save_secrets(&ctx, &store, &case.secrets).await;
        for value in &case.sensitive {
            store.register_sensitive_value(value);
        }

        let time = Time::new(case.now);
        let source = Arc::new(RecordedSource::new(case.source.clone(), time.clone()));
        let clock = time.clone();
        let dependencies = Dependencies {
            source: Some(source.clone()),
            origins: case.origins.clone(),
            concurrency: case.concurrency,
            clock: Arc::new(move || clock.now()),
            ..Dependencies::new(store.clone())
        };
        let context = Arc::new(Context::new(configure(dependencies)).expect("the context of a recorded call"));
        World { table, ctx, store, context, source, time, hooks: HookCalls::default() }
    }

    /// The store's records of the kinds.
    pub async fn records(&self, kinds: &[Kind]) -> Records {
        records(&self.store, kinds).await
    }

    /// Every audit entry in the table as `project actor action target time`, sorted.
    pub async fn audits(&self) -> Vec<String> {
        let entries = self.table.state().await.audit.into_iter().map(|entry| {
            format!("{} {} {} {} {}", entry.project_id, entry.actor_id, entry.action, entry.target_id, entry.at)
        });
        let mut audits: Vec<String> = entries.collect();
        audits.sort_unstable();
        audits
    }
}

/// The store's records of the kinds.
pub(crate) async fn records(store: &Store, kinds: &[Kind]) -> Records {
    let mut records = Records::default();
    for &kind in kinds {
        for raw in store.list(&Ctx::background(), kind, None).await.expect("the store's records") {
            let record = raw.object().expect("a stored record");
            records.insert(kind, record.text("id"), record.to_json());
        }
    }
    records
}

pub(crate) async fn save_secrets<'a>(
    ctx: &Ctx,
    store: &Store,
    secrets: impl IntoIterator<Item = &'a RecordedSecret>,
) {
    let secrets: Vec<&RecordedSecret> = secrets.into_iter().collect();
    let secrets = &secrets;
    let saved = atomic(store, ctx, |ctx| async move {
        for secret in secrets {
            store.save_secret(&ctx, &secret.project_id, &secret.id, &secret.credential).await?;
        }
        Ok(())
    });
    saved.await.expect("the saved credentials");
}
