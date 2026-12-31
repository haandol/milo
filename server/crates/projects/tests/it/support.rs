//! The recorded behaviour in `testdata/typescript-approvals.json`, and a store that holds its records.

use std::sync::{Arc, LazyLock};

use base::Error;
use cstore::Document as Contract;
use ctx::Ctx;
use domain::Failure;
use jsjson::{Object, Value};
use platform::{Context, Dependencies, StateStore};
use records::{Entry, listed, required};
use storetest::{Document, State, Table};

/// The administrator of the recorded project.
pub const ADMIN: &str = "admin";

/// What the services wrote and answered over two approved decisions, one resting on the other, with the code work of the
/// dependent one.
pub fn recording() -> &'static Object {
    static RECORDING: LazyLock<Object> = LazyLock::new(|| {
        jsjson::decode(include_bytes!("../../testdata/typescript-approvals.json")).expect("the recording")
    });
    &RECORDING
}

/// The recorded id of the name.
pub fn recorded_id(name: &str) -> String {
    recording().member("ids").as_object().expect("the recorded ids").text(name)
}

/// The recorded records in a table of the test's own, and the context of services over it.
pub struct World {
    pub table: Table,
    pub ctx: Ctx,
    pub context: Arc<Context>,
    /// The recorded project.
    pub project: String,
}

impl World {
    /// None skips the test.
    pub async fn create() -> Option<World> {
        World::edited(|_, _| {}).await
    }

    /// The recorded records as `edit` leaves each, given its kind; None skips the test.
    pub async fn edited(edit: impl Fn(&str, &mut Object)) -> Option<World> {
        World::over(|store| store, edit).await
    }

    /// The services work through the store that `layer` makes of the canonical one; None skips the test.
    pub async fn over(
        layer: impl FnOnce(Arc<dyn StateStore>) -> Arc<dyn StateStore>,
        edit: impl Fn(&str, &mut Object),
    ) -> Option<World> {
        let table = Table::create().await?;
        table.seed(&State { documents: recorded_documents(edit), ..State::default() }).await;
        let now = recording().number("now").expect("the recorded time") as i64;
        let store = layer(apitest::store(&table));
        let dependencies = Dependencies {
            clock: Arc::new(move || now),
            decision_basis: Some(Arc::new(requests::relevant_decision_basis)),
            ..Dependencies::new(store)
        };
        let context = Arc::new(Context::new(dependencies).expect("the context"));
        Some(World { table, ctx: Ctx::background(), context, project: recorded_id("project") })
    }

    pub async fn record<T: Contract>(&self, id: &str) -> Entry<T> {
        required(&self.ctx, &*self.context.store, id).await.expect("a stored record")
    }

    /// The project's records.
    pub async fn records<T: Contract>(&self) -> Vec<Entry<T>> {
        listed(&self.ctx, &*self.context.store, Some(&self.project)).await.expect("the stored records")
    }
}

fn recorded_documents(edit: impl Fn(&str, &mut Object)) -> Vec<Document> {
    let state = recording().object("state").expect("the recorded state");
    let mut documents = Vec::new();
    for (kind, records) in state.iter() {
        let kind = &*kind.well_formed();
        for record in records.as_array().expect("records") {
            let mut record = record.as_object().expect("a record").clone();
            edit(kind, &mut record);
            documents.push(document(kind, &record));
        }
    }
    documents
}

/// The record as a table holds it.
pub fn document(kind: &str, record: &Object) -> Document {
    let revision = record.number("revision").expect("a revision") as i64;
    Document::new(kind, record.text("id"), record.text("projectId"), revision, record.to_json())
}

/// Edits the record of the kind with the id.
pub fn edit_record(kind: &'static str, id: String, edit: impl Fn(&mut Object)) -> impl Fn(&str, &mut Object) {
    move |held, record| {
        if held == kind && record.text("id") == id {
            edit(record);
        }
    }
}

/// The code of a public failure, and the text of any other error.
pub fn failure(error: &Error) -> String {
    error.find::<Failure>().map_or_else(|| format!("thrown: {error}"), |failure| failure.code.to_string())
}

/// The members of the value on the path; undefined where there are none.
pub fn at<'a>(value: &'a Object, path: &[&str]) -> &'a Value {
    let (first, rest) = path.split_first().expect("a path");
    rest.iter().fold(value.member(first), |value, key| value.member(key))
}
