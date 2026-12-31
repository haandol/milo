//! A store that keeps the record contract, as an installation's does.

use std::sync::Arc;

use ctx::Ctx;
use domain::{Code, safe};
use store::{Kind, Options, Records, Store};
use storetest::{Document, State, Table, of};

use crate::support::{fields, name_of, opened, options, put, revision_of, user, with};

fn contract_store(table: &Table) -> Arc<Store> {
    let records = Records { known: cstore::known, check: cstore::check };
    opened(Options { records: Some(records), ..options(table) })
}

async fn seed(table: &Table, revision: i64, body: &str) {
    let document = Document::new(Kind::Users.as_str(), "owner", "installation", revision, body);
    table.seed(&State { documents: vec![document], ..State::default() }).await;
}

#[tokio::test]
async fn a_field_a_later_release_added_is_neither_read_nor_written_again() {
    let Some(table) = Table::create().await else { return };
    let (ctx, store) = (Ctx::background(), contract_store(&table));
    put(&store, &ctx, Kind::Users, &user("0"), 0).await.unwrap();
    let later = r#"{"id":"owner","projectId":"installation","revision":2,"createdAt":1,"updatedAt":2,"name":"later","operator":true,"enabled":true,"nickname":"from the next release"}"#;
    seed(&table, 2, later).await;
    let read = store.require(&ctx, Kind::Users, "owner").await.unwrap();
    assert_eq!((name_of(&read), revision_of(&read)), ("later".to_owned(), 2));
    assert!(!fields(&read).has("nickname"));
    cstore::decode::<cstore::User>(&read).unwrap();
    assert!(store.list(&ctx, Kind::Users, None).await.unwrap().iter().eq([&read]));
    let revisions = store.revisions(&ctx, Kind::Users, "owner", "installation", 0, 10).await.unwrap();
    assert_eq!((revisions.len(), &revisions[1]), (2, &read));

    // Written again it has only this release's fields; the later release's revision keeps its own.
    let rewritten = put(&store, &ctx, Kind::Users, &with(&read, "name", "rolled back"), 2).await.unwrap();
    assert!(!fields(&rewritten).has("nickname"));
    assert_eq!(revision_of(&rewritten), 3);
    let state = table.state().await;
    let users = of(&state.documents, Kind::Users);
    assert_eq!(users[0].body.as_bytes(), &*rewritten);
    let revisions = of(&state.revisions, Kind::Users);
    assert_eq!((revisions.len(), &*revisions[1].body, &revisions[2].body), (3, later, &users[0].body));
}

#[tokio::test]
async fn a_record_that_breaks_the_contract_otherwise_is_read_with_its_fault() {
    let Some(table) = Table::create().await else { return };
    let store = contract_store(&table);
    seed(&table, 1, r#"{"id":"owner","projectId":"installation","revision":1,"createdAt":1,"updatedAt":1,"name":"U","operator":true,"nickname":"x"}"#).await;
    let read = store.require(&Ctx::background(), Kind::Users, "owner").await.unwrap();
    assert!(cstore::decode::<cstore::User>(&read).is_err(), "a user without `enabled` is valid");
}

#[tokio::test]
async fn a_write_the_contract_refuses_changes_nothing() {
    let Some(table) = Table::create().await else { return };
    let (ctx, store) = (Ctx::background(), contract_store(&table));
    let stored = put(&store, &ctx, Kind::Users, &user("0"), 0).await.unwrap();
    let before = table.state().await;
    let other = with(&with(&user("other"), "id", "other"), "token", "x");
    for (body, expected) in [
        (with(&stored, "nickname", "x"), 1),
        (with(&stored, "enabled", jsjson::Value::Null), 1),
        (with(&stored, "operator", "yes"), 1),
        (other, 0),
    ] {
        let refused = put(&store, &ctx, Kind::Users, &body, expected).await.unwrap_err();
        assert_eq!(safe(&refused).code, Code::InternalError, "{body:?}");
    }
    assert_eq!(table.state().await, before);
}
