//! A store that holds a recorded state, and a context over it.

use std::sync::atomic::{AtomicI64, Ordering::SeqCst};
use std::sync::{Arc, LazyLock};

use cruntime::RuntimeSnapshot;
use cstore::{Membership, Role, User};
use ctx::Ctx;
use jsjson::{Object, Value, obj};
use platform::{Context, Dependencies, membership_id};
use records::{Entry, listed, required, stored};
use replaytest::probe_result;
use serde::de::DeserializeOwned;
use store::{Credential, Store, atomic};
use storetest::{Document, State, Table};

use crate::provider::{Provider, Repository};

/// The administrator of every recorded project.
pub const ADMIN: &str = "admin";

/// What the profile features answered and wrote, each part with the state it started from.
pub fn recording() -> &'static Object {
    static RECORDING: LazyLock<Object> = LazyLock::new(|| {
        jsjson::decode(include_bytes!("../../testdata/typescript-profile-handler.json")).expect("the recording")
    });
    &RECORDING
}

/// A recorded observation of a project's definition.
pub fn observation(name: &str) -> &'static Object {
    objects(recording(), "observations").find(|case| case.text("name") == name).expect("a recorded observation")
}

pub fn objects(of: &'static Object, member: &str) -> impl Iterator<Item = &'static Object> {
    of.array(member).expect("a list").iter().map(|item| item.as_object().expect("an object"))
}

/// A recorded value as its type.
pub fn read<T: DeserializeOwned>(value: &Value) -> T {
    jsjson::from_value(value.clone()).expect("a recorded value")
}

/// The context of one test, over a store of its own.
pub struct World {
    pub table: Table,
    pub ctx: Ctx,
    pub store: Arc<Store>,
    pub context: Arc<Context>,
    pub provider: Arc<Provider>,
    /// The one project of a recorded part; empty when the world was made of something else.
    pub project_id: String,
    now: Arc<AtomicI64>,
}

impl World {
    /// Holds the state a recorded part started from, its provider answering as recorded; None skips the test.
    pub async fn of(part: &Object) -> Option<World> {
        let snapshot = part.object("snapshot").map(|snapshot| read::<RuntimeSnapshot>(&snapshot.into()));
        let repository = Repository {
            probe: part.object("probe").map(|probe| probe_result(probe.into())).unwrap_or_default(),
            snapshots: snapshot.into_iter().map(|snapshot| (snapshot.sha.clone(), snapshot)).collect(),
            ..Repository::default()
        };
        let documents = documents(part.object("state").expect("a state"));
        let now = recording().number("now").expect("the time") as i64;
        let mut world = World::holding(documents, repository, now).await?;
        world.project_id = part.text("project");
        let credential = part.object("credential").expect("a credential");
        let World { ctx, store, project_id, .. } = &world;
        save_secret(ctx, store, project_id, &credential.text("id"), &credential.text("token")).await;
        Some(world)
    }

    /// Holds these records; None skips the test.
    pub async fn holding(documents: Vec<Document>, repository: Repository, now: i64) -> Option<World> {
        let table = Table::create().await?;
        table.seed(&State { documents, ..State::default() }).await;
        let store = apitest::store(&table);
        let provider = Arc::new(Provider::of(repository));
        let now = Arc::new(AtomicI64::new(now));
        let clock = now.clone();
        let dependencies = Dependencies {
            source: Some(provider.clone()),
            clock: Arc::new(move || clock.load(SeqCst)),
            ..Dependencies::new(store.clone())
        };
        let context = Arc::new(Context::new(dependencies).expect("the context"));
        Some(World { table, ctx: Ctx::background(), store, context, provider, project_id: String::new(), now })
    }

    pub fn advance(&self, milliseconds: i64) {
        self.now.fetch_add(milliseconds, SeqCst);
    }

    pub async fn record<T: cstore::Document>(&self, id: &str) -> Entry<T> {
        required(&self.ctx, &*self.store, id).await.expect("a stored record")
    }

    pub async fn stored<T: cstore::Document>(&self, id: &str) -> Option<Entry<T>> {
        stored(&self.ctx, &*self.store, id).await.expect("the store's answer")
    }

    /// The records of every project.
    pub async fn list<T: cstore::Document>(&self) -> Vec<Entry<T>> {
        listed(&self.ctx, &*self.store, None).await.expect("the stored records")
    }

    /// Each record of every project as its JSON, sorted.
    pub async fn texts<T: cstore::Document>(&self) -> Vec<String> {
        sorted(self.list::<T>().await.iter().map(|record| record.object().to_json()))
    }

    pub async fn project(&self) -> Entry<cstore::Project> {
        self.record(&self.project_id).await
    }

    /// Writes a record over the stored one, or a new one at revision 0.
    pub async fn put<T: cstore::Document + Send>(&self, record: &Object) -> Entry<T> {
        let store = &*self.store;
        let expected = record.number("revision").unwrap_or_default();
        let put =
            atomic(
                store,
                &self.ctx,
                |ctx| async move { records::put(&ctx, store, record.clone(), expected).await },
            );
        put.await.expect("a stored record")
    }

    /// Gives a new enabled user the role in the project.
    pub async fn add_member(&self, user_id: &str, role: Role) {
        let user = obj! {
            "id" => user_id, "projectId" => "installation", "revision" => 0, "createdAt" => 1, "updatedAt" => 1,
            "name" => user_id, "operator" => false, "enabled" => true,
        };
        let membership = obj! {
            "id" => membership_id(&self.project_id, user_id), "projectId" => &self.project_id, "revision" => 0,
            "createdAt" => 1, "updatedAt" => 1, "userId" => user_id, "role" => role.as_str(),
        };
        self.put::<User>(&user).await;
        self.put::<Membership>(&membership).await;
    }

    /// The audit entries as `project actor action target time`, in their order.
    pub async fn audits(&self) -> Vec<String> {
        let entries = self.table.state().await.audit;
        let line = |entry: &storetest::Audit| {
            format!("{} {} {} {} {}", entry.project_id, entry.actor_id, entry.action, entry.target_id, entry.at)
        };
        entries.iter().map(line).collect()
    }
}

/// Keeps a credential of the project sealed.
pub async fn save_secret(ctx: &Ctx, store: &Store, project_id: &str, id: &str, token: &str) {
    let credential = &Credential { token: token.to_owned(), ..Credential::default() };
    let save = |ctx: Ctx| async move { store.save_secret(&ctx, project_id, id, credential).await };
    atomic(store, ctx, save).await.expect("a saved credential");
}

/// The records of a recorded state, each at its revision.
pub fn documents(state: &Object) -> Vec<Document> {
    state
        .iter()
        .flat_map(|(kind, records)| {
            let records = records.as_array().expect("the kind's records").iter();
            records.map(move |record| document(&kind.lossy(), record.as_object().expect("a record")))
        })
        .collect()
}

pub fn document(kind: &str, record: &Object) -> Document {
    let revision = record.number("revision").expect("a revision") as i64;
    Document::new(kind, record.text("id"), record.text("projectId"), revision, record.to_json())
}

pub fn sorted(texts: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut texts: Vec<String> = texts.into_iter().collect();
    texts.sort_unstable();
    texts
}
