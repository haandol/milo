//! What the tests share: stores of a table and the documents they write.

use std::sync::Arc;

use base::Result;
use ctx::Ctx;
use domain::{Code, Failure};
use jsjson::{Object, Raw, Value};
use store::{Kind, Options, Store, atomic};
use storetest::Table;

pub const KEY: &str = "1111111111111111111111111111111111111111111111111111111111111111";

pub fn options(table: &Table) -> Options {
    Options { database: table.database(), encryption_key: KEY.to_owned(), blobs: None, records: None }
}

/// A store on the test's table; the stores of one table are separate writers, as processes are.
pub fn store(table: &Table) -> Arc<Store> {
    opened(options(table))
}

pub fn opened(options: Options) -> Arc<Store> {
    Arc::new(Store::new(options).unwrap())
}

/// Writes one document in a transaction of its own.
pub async fn put(store: &Store, ctx: &Ctx, kind: Kind, body: &Raw, expected: i64) -> Result<Raw> {
    atomic(store, ctx, |ctx| async move { store.put(&ctx, kind, body.clone(), expected).await }).await
}

pub fn document(id: &str, project: &str) -> Raw {
    raw(&Object::new().with("id", id).with("projectId", project).with("revision", 0.0))
}

/// The installation's user `owner`, whose name a test reads and changes.
pub fn user(name: &str) -> Raw {
    let user = Object::new().with("id", "owner").with("projectId", "installation").with("revision", 0.0);
    let user = user.with("createdAt", 1.0).with("updatedAt", 1.0).with("name", name);
    raw(&user.with("operator", true).with("enabled", true))
}

pub fn with(body: &Raw, member: &str, value: impl Into<Value>) -> Raw {
    raw(&fields(body).with(member, value))
}

fn raw(object: &Object) -> Raw {
    Raw::new(Value::from(object.clone()).to_json())
}

pub fn fields(body: &Raw) -> Object {
    body.object().expect("a stored body is an object")
}

pub fn revision_of(body: &Raw) -> i64 {
    fields(body).number("revision").expect("a stored body has its revision") as i64
}

pub fn name_of(body: &Raw) -> String {
    fields(body).text("name")
}

pub fn ids(bodies: &[Raw]) -> Vec<String> {
    bodies.iter().map(|body| fields(body).text("id")).collect()
}

/// The name of the user `owner`.
pub async fn owner(store: &Store) -> String {
    name_of(&store.require(&Ctx::background(), Kind::Users, "owner").await.unwrap())
}

#[track_caller]
pub fn assert_refused<T>(answer: Result<T>, code: Code) {
    let error = answer.err().unwrap_or_else(|| panic!("answered, not refused with {code:?}"));
    assert!(error.is(&Failure { code }), "{error:?}, not {code:?}");
}
