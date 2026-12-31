//! The recorded records of a delivered request, on a store of the test's own.

use std::sync::Arc;

use cruntime::RuntimeDiscard;
use ctx::Ctx;
use jsjson::{Object, Value};
use platform::{Context, Dependencies};
use ports::Runner;
use records::object;
use store::{Credential, Kind, Store, atomic};
use storetest::{Document, State, Table};

use crate::workspace_discard::{Discards, Removal};

/// The clock of the contexts.
pub const NOW: i64 = 1_900_000_000_000;

/// The store with a context over it, whose runner only removes workspaces.
pub struct Scene {
    pub store: Arc<Store>,
    pub context: Context,
    pub runner: Arc<Discards>,
    pub project: String,
    pub request: String,
    _table: Table,
}

impl Scene {
    /// The records after `edit` changed them, each at the revision it has. None skips the test.
    pub async fn start(edit: impl Fn(&str, &mut Object)) -> Option<Scene> {
        Scene::answering(
            edit,
            vec![Box::new(|| Ok(RuntimeDiscard { discarded: true, ..RuntimeDiscard::default() }))],
        )
        .await
    }

    /// The same with a runner that gives these answers in turn, the last one again and again.
    pub async fn answering(edit: impl Fn(&str, &mut Object), answers: Vec<Removal>) -> Option<Scene> {
        let table = Table::create().await?;
        let recording = jsjson::parse(include_str!("../../testdata/typescript-runs-handler.json")).unwrap();
        table.seed(&State { documents: documents(recording.member("state"), edit), ..State::default() }).await;
        let id = |name: &str| recording.member("ids").as_object().unwrap().text(name);
        let (store, project) = (apitest::store(&table), id("project"));
        save_secret(&store, &project, recording.member("credential")).await;
        let runner = Arc::new(Discards::answering(answers));
        let context = context(&store, Some(runner.clone()));
        Some(Scene { store, context, runner, project, request: id("request"), _table: table })
    }

    /// Adds another request that is done, with the same work.
    pub async fn repeat_request(&self) {
        const REQUEST: &str = "other-request";
        let ctx = Ctx::background();
        let mut records = vec![(Kind::Requests, self.request().await.with("state", "done").with("id", REQUEST))];
        for run in self.store.list(&ctx, Kind::Runs, Some(&self.project)).await.unwrap() {
            let run = object(&run).unwrap();
            if run.text("requestId") == self.request {
                let id = format!("other-{}", run.text("id"));
                records.push((Kind::Runs, run.with("requestId", REQUEST).with("id", id)));
            }
        }
        for (kind, record) in records {
            let record = record.with("revision", 0).to_json();
            let saving = atomic(&*self.store, &ctx, |ctx| {
                let record = record.clone();
                async move { self.store.put(&ctx, kind, record.into(), 0).await }
            });
            saving.await.unwrap();
        }
    }

    /// The request as the store holds it.
    pub async fn request(&self) -> Object {
        let request = self.store.require(&Ctx::background(), Kind::Requests, &self.request).await.unwrap();
        object(&request).unwrap()
    }
}

pub fn context(store: &Arc<Store>, runner: Option<Arc<dyn Runner>>) -> Context {
    let dependencies = Dependencies { runner, clock: Arc::new(|| NOW), ..Dependencies::new(store.clone()) };
    Context::new(dependencies).expect("a context")
}

fn documents(state: &Value, edit: impl Fn(&str, &mut Object)) -> Vec<Document> {
    let mut documents = Vec::new();
    for (kind, records) in state.as_object().expect("the recorded state").iter() {
        let kind = kind.to_string();
        for record in records.as_array().expect("the records of a kind") {
            let mut record = record.as_object().expect("a record").clone();
            edit(&kind, &mut record);
            let revision = record.number("revision").expect("the record's revision") as i64;
            let project = record.text("projectId");
            documents.push(Document::new(&*kind, record.text("id"), project, revision, record.to_json()));
        }
    }
    documents
}

async fn save_secret(store: &Store, project: &str, credential: &Value) {
    let credential = credential.as_object().expect("the recorded credential");
    let (id, token) = (&credential.text("id"), credential.text("token"));
    let sealed = &Credential { token, ..Credential::default() };
    let ctx = Ctx::background();
    let saving = atomic(store, &ctx, |ctx| async move { store.save_secret(&ctx, project, id, sealed).await });
    saving.await.expect("the credential");
}
