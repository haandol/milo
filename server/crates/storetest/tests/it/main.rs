//! The test tables themselves.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ctx::Ctx;
use storetest::{Audit, Document, Secret, State, Table, Token, in_project, of};
use table::name::{EPOCH, REMOVED, SEQUENCE};
use table::{Action, Key, Query, Range, number};

fn run(id: &str, revision: i64, body: &str) -> Document {
    Document::new("runs", id, "p", revision, body)
}

fn state() -> State {
    State {
        documents: vec![Document::new("projects", "a", "q", 1, "project"), run("a", 2, "second"), run("b", 1, "b")],
        revisions: vec![
            Document::new("projects", "a", "q", 1, "project"),
            run("a", 1, "first"),
            run("a", 2, "second"),
            run("b", 1, "b"),
        ],
        audit: vec![Audit {
            sequence: 7,
            project_id: "p".to_owned(),
            actor_id: "actor".to_owned(),
            action: "created".to_owned(),
            target_id: "a".to_owned(),
            at: 1000,
        }],
        secrets: vec![Secret { id: "c".to_owned(), project_id: "p".to_owned(), sealed: "x.y.z".to_owned() }],
        tokens: vec![
            Token { hash: "aa".to_owned(), user_id: "owner".to_owned(), expires_at: Some(9) },
            Token { hash: "bb".to_owned(), user_id: "owner".to_owned(), expires_at: None },
        ],
    }
}

/// The commits the table's fence counted, and its last audit entry.
async fn fence(table: &Table) -> (i64, i64) {
    let fence = table.item(&Key::fence()).await.unwrap();
    (fence.number(EPOCH), fence.number(SEQUENCE))
}

#[tokio::test]
async fn a_table_holds_the_state_it_was_seeded_with() {
    let Some(table) = Table::create().await else { return };
    assert_eq!(table.state().await, State::default());
    table.seed(&state()).await;
    assert_eq!(table.state().await, state());
    assert_eq!(fence(&table).await, (1, 7));
    assert_eq!(of(&state().documents, "runs").len(), 2);
    assert_eq!(in_project(&state().documents, "q").len(), 1);
}

#[tokio::test]
async fn a_replaced_state_is_the_only_one_left() {
    let Some(table) = Table::create().await else { return };
    table.seed(&state()).await;
    let other = State {
        documents: vec![run("a", 2, "changed")],
        revisions: vec![run("a", 2, "changed")],
        tokens: state().tokens,
        ..State::default()
    };
    table.replace(&other).await;
    assert_eq!(table.state().await, other);
    // Nothing is left of what was before, the audit sequence included: the next entry follows this state's last.
    assert_eq!(fence(&table).await, (1, 0));
}

#[tokio::test]
async fn an_outside_write_continues_the_history_and_moves_the_fence() {
    let Some(table) = Table::create().await else { return };
    table.seed(&state()).await;
    table.write(&[run("a", 4, "fourth"), run("new", 1, "new")]).await;
    // Only revisions before the last one are added.
    table.write_history(&[run("a", 3, "third"), run("a", 5, "fifth"), run("none", 1, "none")]).await;
    let held = table.state().await;
    let bodies = |documents: &[Document]| {
        of(documents, "runs").iter().map(|document| document.body.clone()).collect::<Vec<_>>()
    };
    assert_eq!(bodies(&held.documents), ["fourth", "b", "new"]);
    assert_eq!(bodies(&held.revisions), ["first", "second", "third", "fourth", "b", "new"]);
    assert_eq!(fence(&table).await, (2, 7));
    table.advance().await;
    assert_eq!(fence(&table).await, (3, 7));
}

#[tokio::test]
async fn a_removed_document_keeps_its_revisions_and_the_last_one_says_so() {
    let Some(table) = Table::create().await else { return };
    table.seed(&state()).await;
    table.remove("runs", "a").await;
    table.remove_secrets().await;
    let held = table.state().await;
    assert_eq!(held.revisions, state().revisions);
    assert_eq!((of(&held.documents, "runs").len(), held.secrets.len()), (1, 0));
    let removed = async |revision| table.item(&Key::revision("runs", "a", revision)).await.unwrap().has(REMOVED);
    assert_eq!((removed(1).await, removed(2).await), (false, true));
    // Seeding revisions without their document says the same.
    table.replace(&held).await;
    assert_eq!(table.state().await, held);
    assert_eq!((removed(1).await, removed(2).await), (false, true));
}

#[tokio::test]
async fn a_table_is_deleted_when_its_test_ends_also_by_a_panic() {
    let Some(table) = Table::named().await else { return };
    let client = table::local_client(&storetest::endpoint(), "us-east-1");
    table::create(&Ctx::background(), &client, &table.name).await.unwrap();
    let exists = async |name: &str| client.describe_table().table_name(name).send().await.is_ok();
    let name = table.name.clone();
    assert!(exists(&name).await);
    let test = tokio::spawn(async move {
        let _table = table;
        panic!("injected");
    });
    assert!(test.await.unwrap_err().is_panic());
    assert!(!exists(&name).await);
}

#[tokio::test(start_paused = true)]
async fn the_shortest_sleep_ends_only_when_all_calls_to_the_table_are_answered() {
    const TASKS: usize = 5;
    const CALLS: usize = 4;
    let Some(table) = Table::create().await else { return };
    let answered = Arc::new(AtomicUsize::new(0));
    for round in 1..=200 {
        for task in 0..TASKS {
            let (database, answered) = (table.database(), answered.clone());
            tokio::spawn(async move {
                let ctx = Ctx::background();
                let key = Key::new(format!("task#{task}"), round.to_string());
                let item = key.item().with(EPOCH, number(1));
                database.transact(&ctx, vec![Action::Put(item)]).await.unwrap();
                assert!(database.get(&ctx, &key).await.unwrap().is_some());
                database.transact(&ctx, vec![Action::Delete(key.clone())]).await.unwrap();
                let all = Query {
                    partition: key.partition,
                    range: Range::All,
                    descending: false,
                    limit: None,
                    from: None,
                };
                assert!(database.query(&ctx, &all).await.unwrap().items.is_empty());
                answered.fetch_add(CALLS, Ordering::Relaxed);
            });
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
        assert_eq!(answered.load(Ordering::Relaxed), round * TASKS * CALLS);
    }
}
