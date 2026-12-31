use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use base::{Result, bail, err};
use ctx::Ctx;
use domain::{Code, fail};
use jsjson::Raw;
use store::{Credential, Kind, PAGE_SIZE, REVISION_PAGE_SIZE, Store, Transactions, atomic, with_changes};
use storetest::Table;
use table::Refusal;
use tokio::sync::Barrier;

use crate::support::{assert_refused, document, ids, name_of, options, owner, put, revision_of, store, user, with};

#[tokio::test]
async fn a_store_opens_on_an_empty_table_and_reports_a_missing_one() {
    let Some(table) = Table::named().await else { return };
    let (ctx, store) = (Ctx::background(), store(&table));
    assert!(store.open(&ctx).await.unwrap_err().is(&Refusal::NoTable));
    let client = table::local_client(&storetest::endpoint(), "us-east-1");
    table::create(&ctx, &client, &table.name).await.unwrap();
    // An empty table needs no initialization, and creating it again keeps what it holds.
    store.open(&ctx).await.unwrap();
    put(&store, &ctx, Kind::Users, &user("0"), 0).await.unwrap();
    table::create(&ctx, &client, &table.name).await.unwrap();
    assert_eq!(owner(&store).await, "0");
}

#[tokio::test]
async fn a_store_needs_its_key() {
    let Some(table) = Table::named().await else { return };
    let short = store::Options { encryption_key: "11".to_owned(), ..options(&table) };
    assert_refused(Store::new(short), Code::NotReady);
}

#[tokio::test]
async fn a_document_its_revision_and_its_audit_entry_are_committed_together_or_not_at_all() {
    let Some(table) = Table::create().await else { return };
    let (ctx, store) = (Ctx::background(), store(&table));
    let store = &store;
    let before = atomic(&**store, &ctx, |ctx| async move {
        let stored = store.put(&ctx, Kind::Users, user("0"), 0).await?;
        store.audit(&ctx, "installation", "owner", "created", "owner", 1)?;
        Ok(stored)
    })
    .await
    .unwrap();
    let before = &before;
    let failed: Result<()> = atomic(&**store, &ctx, |ctx| async move {
        store.put(&ctx, Kind::Users, with(before, "name", "rejected"), revision_of(before)).await?;
        store.audit(&ctx, "installation", "owner", "changed", "owner", 2)?;
        bail!("injected failure")
    })
    .await;
    assert_eq!(failed.unwrap_err().to_string(), "injected failure");
    assert_eq!(store.require(&ctx, Kind::Users, "owner").await.unwrap(), *before);
    let revisions = store.revisions(&ctx, Kind::Users, "owner", "installation", 0, REVISION_PAGE_SIZE).await;
    assert_eq!(revisions.unwrap().len(), 1);
    assert_eq!(store.history(&ctx, "installation", 0, PAGE_SIZE).await.unwrap().len(), 1);
    assert_refused(put(store, &ctx, Kind::Users, &with(before, "name", "stale"), 99).await, Code::Conflict);
    assert_eq!(store.require(&ctx, Kind::Users, "owner").await.unwrap(), *before);
}

#[tokio::test]
async fn writes_need_a_transaction_that_has_not_ended() {
    let Some(table) = Table::create().await else { return };
    let (ctx, store) = (Ctx::background(), store(&table));
    let ended = atomic(&*store, &ctx, |ctx| async move { Ok(ctx) }).await.unwrap();
    let credential = Credential { token: "secret-token".to_owned(), ..Credential::default() };
    for ctx in [&ctx, &ended] {
        assert_refused(store.put(ctx, Kind::Users, user("0"), 0).await, Code::InternalError);
        assert_refused(store.audit(ctx, "p", "a", "x", "t", 1), Code::InternalError);
        assert_refused(store.save_secret(ctx, "p", "c", &credential).await, Code::InternalError);
        assert_refused(store.add_token(ctx, "a-session-token", "owner", None).await, Code::InternalError);
        assert_refused(store.remove_membership(ctx, "m").await, Code::InternalError);
    }
    assert_refused(store.get(&ended, Kind::Users, "owner").await, Code::InternalError);
    assert_refused(atomic(&*store, &ended, |_| async { Ok(()) }).await, Code::InternalError);
    assert_eq!(table.state().await, storetest::State::default());
}

#[tokio::test]
async fn a_nested_transaction_joins_its_parent_and_no_other_store_sees_it() {
    let Some(table) = Table::create().await else { return };
    let (ctx, store, other) = (Ctx::background(), store(&table), store(&table));
    let (store, other, written) = (&store, &other, &AtomicBool::new(false));
    let failed: Result<()> = atomic(&**store, &ctx, |ctx| async move {
        put(store, &ctx, Kind::Users, &user("0"), 0).await?;
        assert!(store.get(&ctx, Kind::Users, "owner").await?.is_some());
        assert!(other.get(&ctx, Kind::Users, "owner").await?.is_none());
        // The other store's transaction is its own, also inside this one, which then lost to it.
        if !written.swap(true, Ordering::Relaxed) {
            put(other, &ctx, Kind::Examples, &document("other", "p"), 0).await?;
        }
        bail!("injected")
    })
    .await;
    assert_eq!(failed.unwrap_err().to_string(), "injected");
    let documents = table.state().await.documents;
    assert_eq!(documents.iter().map(|document| &*document.id).collect::<Vec<_>>(), ["other"]);
}

/// Counts the name of `owner` up after a wait, and records it.
async fn increment(store: &Store, ctx: &Ctx, pause: Duration) -> Result<()> {
    atomic(store, ctx, |ctx| async move {
        let current = store.require(&ctx, Kind::Users, "owner").await?;
        ctx.sleep(pause).await?;
        let next = name_of(&current).parse::<u32>()? + 1;
        store.put(&ctx, Kind::Users, with(&current, "name", next.to_string()), revision_of(&current)).await?;
        store.audit(&ctx, "installation", "owner", "increment", "owner", 2)
    })
    .await
}

#[tokio::test(start_paused = true)]
async fn concurrent_changes_of_two_stores_are_made_one_after_the_other() {
    let Some(table) = Table::create().await else { return };
    let (ctx, first, second) = (Ctx::background(), store(&table), store(&table));
    put(&first, &ctx, Kind::Users, &user("0"), 0).await.unwrap();
    // The pause ends when both have read.
    let pause = Duration::from_millis(20);
    tokio::try_join!(increment(&first, &ctx, pause), increment(&second, &ctx, pause)).unwrap();
    assert_eq!(owner(&first).await, "2");
    assert_eq!(first.history(&ctx, "installation", 0, PAGE_SIZE).await.unwrap().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn writers_of_one_store_wait_for_each_other_and_lose_none_of_their_attempts() {
    let Some(table) = Table::create().await else { return };
    let (ctx, store) = (Ctx::background(), store(&table));
    put(&store, &ctx, Kind::Users, &user("0"), 0).await.unwrap();
    // More writers than a transaction has attempts, each slower than all its waits.
    let writers = (0..6).map(|_| increment(&store, &ctx, Duration::from_millis(500)));
    futures::future::try_join_all(writers).await.unwrap();
    let current = store.require(&ctx, Kind::Users, "owner").await.unwrap();
    assert_eq!(name_of(&current), "6");
    assert_eq!(store.history(&ctx, "installation", 0, PAGE_SIZE).await.unwrap().len(), 6);
    assert_refused(put(&store, &ctx, Kind::Users, &with(&current, "name", "stale"), 1).await, Code::Conflict);
    let next = with(&current, "name", "next");
    put(&store, &ctx, Kind::Users, &next, revision_of(&current)).await.unwrap();
    assert_eq!(owner(&store).await, "next");
}

#[tokio::test]
async fn writers_of_different_records_serialize() {
    let Some(table) = Table::create().await else { return };
    let (ctx, first, second) = (Ctx::background(), store(&table), store(&table));
    // Each may create its record only while the other's does not exist. Both read before either writes.
    let read = Barrier::new(2);
    let claim = async |store: &Store, mine: &str, others: &str| {
        let attempts = AtomicU32::new(0);
        let (read, attempts) = (&read, &attempts);
        atomic(store, &ctx, |ctx| async move {
            let taken = store.get(&ctx, Kind::Runs, others).await?;
            if attempts.fetch_add(1, Ordering::Relaxed) == 0 {
                read.wait().await;
            }
            if taken.is_some() {
                return fail(Code::Forbidden);
            }
            store.put(&ctx, Kind::Runs, document(mine, "p"), 0).await.map(|_| ())
        })
        .await
    };
    let claims = tokio::join!(claim(&first, "a", "b"), claim(&second, "b", "a"));
    match claims {
        (Ok(()), refused) | (refused, Ok(())) => assert_refused(refused, Code::Forbidden),
        (one, two) => panic!("both refused: {one:?}, {two:?}"),
    }
    assert_eq!(table.state().await.documents.len(), 1);
}

#[tokio::test]
async fn what_a_transaction_concluded_from_a_torn_read_does_not_count() {
    let Some(table) = Table::create().await else { return };
    let (ctx, store, other) = (Ctx::background(), store(&table), store(&table));
    let ctx = &ctx;
    let pair = async |store: &Store, revision| {
        atomic(store, ctx, |ctx| async move {
            store.put(&ctx, Kind::Runs, document("left", "p"), revision).await?;
            store.put(&ctx, Kind::Runs, document("right", "p"), revision).await
        })
        .await
        .unwrap()
    };
    pair(&store, 0).await;
    for conclusion in ["a write", "a failure", "an answer"] {
        let attempts = AtomicU32::new(0);
        let (store, other, pair, attempts) = (&store, &other, &pair, &attempts);
        let concluded = atomic(&**store, ctx, |ctx| async move {
            let left = store.require(&ctx, Kind::Runs, "left").await?;
            if attempts.fetch_add(1, Ordering::Relaxed) == 0 {
                pair(other, revision_of(&left)).await;
            }
            let right = store.require(&ctx, Kind::Runs, "right").await?;
            if revision_of(&left) == revision_of(&right) {
                return Ok("the halves agree");
            }
            match conclusion {
                "a write" => store.put(&ctx, Kind::Examples, document("torn", "p"), 0).await.map(|_| "written"),
                "a failure" => bail!("the halves disagree"),
                _ => Ok("the halves disagree"),
            }
        });
        assert_eq!(concluded.await.unwrap(), "the halves agree", "{conclusion}");
        assert_eq!(attempts.load(Ordering::Relaxed), 2, "{conclusion}");
    }
    assert!(store.get(ctx, Kind::Examples, "torn").await.unwrap().is_none());
}

#[tokio::test]
async fn a_transaction_reads_its_own_writes_and_nobody_else_does_before_its_end() {
    let Some(table) = Table::create().await else { return };
    let (ctx, store, other) = (Ctx::background(), store(&table), store(&table));
    let store = &store;
    atomic(&**store, &ctx, |ctx| async move {
        for number in 0..5 {
            let id = format!("run-{number:04}");
            store.put(&ctx, Kind::Runs, document(&id, "p"), 0).await?;
            store.audit(&ctx, "p", "actor", "created", &id, 1)?;
        }
        Ok(())
    })
    .await
    .unwrap();
    let other = &other;
    atomic(&**store, &ctx, |ctx| async move {
        store.put(&ctx, Kind::Runs, document("run-0002a", "p"), 0).await?;
        store.put(&ctx, Kind::Runs, document("run-0000", "p"), 1).await?;
        store.put(&ctx, Kind::Runs, document("run-0002a", "p"), 1).await?;
        let taken = store.put(&ctx, Kind::Runs, document("run-0003", "other"), 0).await;
        assert_refused(taken, Code::Conflict);
        store.audit(&ctx, "p", "actor", "changed", "run-0000", 2)?;
        let page = store.page(&ctx, Kind::Runs, Some("p"), "run-0001", 3).await?;
        assert_eq!(ids(&page), ["run-0002", "run-0002a", "run-0003"]);
        assert_eq!(store.list(&ctx, Kind::Runs, None).await?.len(), 6);
        let revisions = store.revisions(&ctx, Kind::Runs, "run-0002a", "p", 0, 10).await?;
        assert_eq!(revisions.iter().map(revision_of).collect::<Vec<_>>(), [1, 2]);
        let recent = store.recent_history(&ctx, "p", 2).await?;
        let recent: Vec<_> = recent.iter().map(|entry| (entry.sequence, &*entry.action)).collect();
        assert_eq!(recent, [(6, "changed"), (5, "created")]);
        let wanted = ["run-0000", "run-0002a", "none"].map(str::to_owned).to_vec();
        let found = store.get_many(&ctx, Kind::Runs, wanted).await?;
        assert_eq!((found.len(), revision_of(&found["run-0000"])), (2, 2));
        let credential = Credential { token: "a-long-enough-token".to_owned(), ..Credential::default() };
        store.save_secret(&ctx, "p", "credential", &credential).await?;
        assert!(store.secret(&ctx, "p", "credential").await? == credential);
        assert!(other.get(&Ctx::background(), Kind::Runs, "run-0002a").await?.is_none());
        Ok(())
    })
    .await
    .unwrap();
    let stored = other.require(&ctx, Kind::Runs, "run-0002a").await.unwrap();
    assert_eq!(revision_of(&stored), 2);
}

#[tokio::test]
async fn audit_entries_take_the_installations_next_numbers_and_are_paged_by_project() {
    let Some(table) = Table::create().await else { return };
    let (ctx, store) = (Ctx::background(), store(&table));
    let store = &store;
    for round in 0..3 {
        atomic(&**store, &ctx, |ctx| async move {
            for project in ["one", "two"] {
                store.audit(&ctx, project, "actor", &format!("act-{round}"), "target", round)?;
            }
            Ok(())
        })
        .await
        .unwrap();
    }
    let history = store.history(&ctx, "one", 1, PAGE_SIZE).await.unwrap();
    let expected = store::AuditEntry {
        sequence: 3,
        actor_id: "actor".to_owned(),
        action: "act-1".to_owned(),
        target_id: "target".to_owned(),
        at: 1,
    };
    assert_eq!(history[0], expected);
    assert_eq!(history.iter().map(|entry| entry.sequence).collect::<Vec<_>>(), [3, 5]);
    let recent = store.recent_history(&ctx, "two", 2).await.unwrap();
    assert_eq!(recent.iter().map(|entry| entry.sequence).collect::<Vec<_>>(), [6, 4]);
    assert!(store.history(&ctx, "none", 0, 1).await.unwrap().is_empty());
    for (after, limit) in [(-1, 1), (0, 0), (0, PAGE_SIZE + 1)] {
        assert_refused(store.history(&ctx, "one", after, limit).await, Code::InvalidInput);
    }
    for limit in [0, PAGE_SIZE + 1] {
        assert_refused(store.recent_history(&ctx, "one", limit).await, Code::InvalidInput);
    }
}

#[tokio::test]
async fn changes_are_the_kinds_written_through_their_context() {
    let Some(table) = Table::create().await else { return };
    let (background, store) = (Ctx::background(), store(&table));
    let (ctx, changes) = with_changes(&background);
    let wrote_a_run = || changes.wrote(|kind| kind == Kind::Runs);
    assert!(!wrote_a_run());
    put(&store, &ctx, Kind::Users, &user("Owner"), 0).await.unwrap();
    put(&store, &background, Kind::Runs, &document("elsewhere", "p"), 0).await.unwrap();
    assert!(!wrote_a_run());
    put(&store, &ctx, Kind::Runs, &document("r1", "p"), 0).await.unwrap();
    assert!(wrote_a_run());
}

/// An interface over the store as its callers have them.
#[async_trait]
trait Documents: Transactions {
    async fn read(&self, ctx: &Ctx, id: &str) -> Result<Option<Raw>>;
    async fn write(&self, ctx: &Ctx, body: Raw, expected: i64) -> Result<Raw>;
}

#[async_trait]
impl Documents for Store {
    async fn read(&self, ctx: &Ctx, id: &str) -> Result<Option<Raw>> {
        self.get(ctx, Kind::Runs, id).await
    }

    async fn write(&self, ctx: &Ctx, body: Raw, expected: i64) -> Result<Raw> {
        self.put(ctx, Kind::Runs, body, expected).await
    }
}

/// Creates the document unless it exists, in a transaction with borrowed captures, and answers the attempt that did.
async fn create(documents: &dyn Documents, ctx: &Ctx, other: &Store, id: &str) -> Result<(u32, i64)> {
    let attempts = AtomicU32::new(0);
    let attempts = &attempts;
    atomic(documents, ctx, |ctx| async move {
        let attempt = attempts.fetch_add(1, Ordering::Relaxed) + 1;
        let stored = documents.write(&ctx, document(id, "p"), 0).await?;
        if attempt == 1 {
            // Another writer makes this attempt lose after it had its value.
            put(other, &Ctx::background(), Kind::Examples, &document(id, "p"), 0).await?;
        }
        Ok((attempt, revision_of(&stored)))
    })
    .await
}

#[tokio::test]
async fn a_transaction_runs_in_a_task_through_an_interface_and_answers_its_committed_attempt() {
    let Some(table) = Table::create().await else { return };
    let (documents, other): (Arc<dyn Documents>, _) = (store(&table), store(&table));
    let tasks = ["a", "b"].map(|id| {
        let (documents, other) = (documents.clone(), other.clone());
        tokio::spawn(async move { create(&*documents, &Ctx::background(), &other, id).await })
    });
    for task in tasks {
        let (attempt, revision) = task.await.unwrap().unwrap();
        assert!(attempt >= 2, "the first attempt lost");
        assert_eq!(revision, 1);
    }
    for id in ["a", "b"] {
        assert!(documents.read(&Ctx::background(), id).await.unwrap().is_some());
    }
}

#[tokio::test]
async fn an_operation_that_panics_leaves_nothing_and_the_store_usable() {
    let Some(table) = Table::create().await else { return };
    let (ctx, store) = (Ctx::background(), store(&table));
    let panicking = store.clone();
    let task = tokio::spawn(async move {
        let store = &panicking;
        atomic(&**store, &Ctx::background(), |ctx| async move {
            store.put(&ctx, Kind::Users, user("0"), 0).await?;
            assert!(ctx.is_ended(), "injected");
            Err::<(), _>(err!("unreachable"))
        })
        .await
    });
    assert!(task.await.unwrap_err().is_panic());
    assert!(store.get(&ctx, Kind::Users, "owner").await.unwrap().is_none());
    put(&store, &ctx, Kind::Users, &user("1"), 0).await.unwrap();
}
