use std::sync::Arc;

use apitest::store;
use cstore::User;
use ctx::Ctx;
use domain::{Code, Failure};
use jsjson::{Object, Raw, obj};
use platform::StateStore;
use records::{Entry, listed, listed_objects, object, put, required, stored, stored_object};
use store::{Kind, atomic};
use storetest::Table;

fn user(id: &str, name: &str) -> Object {
    obj! {
        "id" => id, "projectId" => "installation", "revision" => 0, "createdAt" => 1, "updatedAt" => 1, "name" => name,
        "operator" => false, "enabled" => true,
    }
}

fn code<T>(result: base::Result<T>) -> Code {
    let error = result.err().expect("a failure");
    error.find::<Failure>().unwrap_or_else(|| panic!("not a public failure: {error}")).code
}

async fn write(store: &dyn StateStore, record: Object, expected: f64) -> base::Result<Entry<User>> {
    let ctx = Ctx::background();
    let write = atomic(store, &ctx, |ctx| {
        let record = record.clone();
        async move { put::<User>(&ctx, store, record, expected).await }
    });
    write.await
}

/// A write starts from the stored object, so what the contract's type does not hold, and where each member stands,
/// stays.
#[tokio::test]
async fn a_write_starts_from_the_stored_record() {
    let Some(table) = Table::create().await else { return };
    let canonical = store(&table);
    let (store, ctx): (Arc<dyn StateStore>, _) = (canonical, Ctx::background());
    let store = &*store;
    // Half a surrogate pair is no text for the contract's type, which reads it as the replacement character.
    let half = jsjson::parse(r#""Ann \ud83d""#).unwrap();
    let first = write(store, user("user-1", "").with("name", half), 0.0).await.unwrap();
    assert_eq!((first.value.name.as_str(), first.value.revision), ("Ann \u{fffd}", 1.0));

    let read = required::<User>(&ctx, store, "user-1").await.unwrap();
    assert_eq!(read.raw(), first.raw());
    let next = read.object().clone().with("operator", true).with("agent", true);
    let second = write(store, next, read.value.revision).await.unwrap();
    let expected = r#"{"id":"user-1","projectId":"installation","revision":2,"createdAt":1,"updatedAt":1,"name":"Ann \ud83d","operator":true,"enabled":true,"agent":true}"#;
    assert_eq!(second.object().to_json(), expected);
    assert_eq!(code(write(store, read.object().clone(), read.value.revision).await), Code::Conflict);
    let kept = stored::<User>(&ctx, store, "user-1").await.unwrap().unwrap();
    assert_eq!(kept.raw(), second.raw());
}

#[tokio::test]
async fn records_are_read_by_id_and_listed_by_project() {
    let Some(table) = Table::create().await else { return };
    let canonical = store(&table);
    let (store, ctx): (Arc<dyn StateStore>, _) = (canonical, Ctx::background());
    let store = &*store;
    for (id, project) in [("user-2", "installation"), ("user-1", "installation"), ("user-3", "elsewhere")] {
        write(store, user(id, id).with("projectId", project), 0.0).await.unwrap();
    }
    let ids = |entries: Vec<Entry<User>>| entries.into_iter().map(|entry| entry.value.id).collect::<Vec<_>>();
    assert_eq!(ids(listed(&ctx, store, Some("installation")).await.unwrap()), ["user-1", "user-2"]);
    assert_eq!(ids(listed(&ctx, store, None).await.unwrap()), ["user-1", "user-2", "user-3"]);
    let objects = listed_objects(&ctx, store, Kind::Users, Some("elsewhere")).await.unwrap();
    assert_eq!(objects.iter().map(|user| user.text("id")).collect::<Vec<_>>(), ["user-3"]);
    let one = stored_object(&ctx, store, Kind::Users, "user-3").await.unwrap();
    assert_eq!(one.as_ref(), objects.first());

    assert!(stored::<User>(&ctx, store, "nobody").await.unwrap().is_none());
    assert!(stored_object(&ctx, store, Kind::Users, "nobody").await.unwrap().is_none());
    assert_eq!(code(required::<User>(&ctx, store, "nobody").await), Code::NotFound);
}

#[test]
fn a_body_outside_the_contract_is_no_entry() {
    let raw = |text: &str| Raw::from(text.to_owned());
    assert!(Entry::<User>::read(raw(r#"{"id":"user-1"}"#)).is_err());
    assert_eq!(object(&raw(r#"{"id":"user-1"}"#)).unwrap().to_json(), r#"{"id":"user-1"}"#);
    for text in ["[]", "null", "{"] {
        assert_eq!(code(object(&raw(text))), Code::InternalError, "{text}");
    }
}
