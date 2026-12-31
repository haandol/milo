//! How a commit ends when its writer stops, loses or gets no answer at each of its steps.

use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use async_trait::async_trait;
use base::{Error, Result, err};
use ctx::Ctx;
use domain::{Code, WriteContention};
use store::{Boxed, Credential, INLINE_BODY_BYTES, Kind, Options, Store, atomic};
use storetest::{Table, of};
use table::name::PENDING;
use table::{Action, Database, Item, Key, Page, Query, Refusal, Update};

use crate::support::{assert_refused, document, fields, opened, options, put, revision_of, store, with};

type Hook = Box<dyn Fn(Step) -> Boxed<'static, Result<()>> + Send + Sync>;

/// What a request of a commit does.
#[derive(Clone, Copy, PartialEq)]
enum Step {
    /// Decides a commit that is applied after it.
    Decide,
    /// Applies a part of a decided commit.
    Apply,
    /// Ends the pending commit.
    Clear,
    Other,
}

fn step(actions: &[Action]) -> Step {
    match actions {
        [Action::Update(_)] => Step::Decide,
        [Action::Check(check), ..] if check.condition.contains("pending") => Step::Apply,
        _ => Step::Other,
    }
}

/// The table as a process sees it whose requests fail: an error of `before` replaces the request, as when the process
/// stops or cannot connect there, and one of `after` the answer to a request that was made.
struct Interrupted {
    database: Arc<dyn Database>,
    before: Hook,
    after: Hook,
}

impl Interrupted {
    fn store(table: &Table, before: Option<Hook>, after: Option<Hook>) -> Arc<Store> {
        let nothing = || -> Hook { Box::new(|_| Box::pin(async { Ok(()) })) };
        let (before, after) = (before.unwrap_or_else(nothing), after.unwrap_or_else(nothing));
        let database = Arc::new(Interrupted { database: table.database(), before, after });
        opened(Options { database, ..options(table) })
    }
}

#[async_trait]
impl Database for Interrupted {
    async fn get(&self, ctx: &Ctx, key: &Key) -> Result<Option<Item>> {
        self.database.get(ctx, key).await
    }

    async fn query(&self, ctx: &Ctx, query: &Query) -> Result<Page> {
        self.database.query(ctx, query).await
    }

    async fn update(&self, ctx: &Ctx, update: Update) -> Result<()> {
        (self.before)(Step::Clear).await?;
        self.database.update(ctx, update).await?;
        (self.after)(Step::Clear).await
    }

    async fn transact(&self, ctx: &Ctx, actions: Vec<Action>) -> Result<()> {
        let step = step(&actions);
        (self.before)(step).await?;
        self.database.transact(ctx, actions).await?;
        (self.after)(step).await
    }
}

/// A hook that fails at the step, after it let `passed` of them through.
fn fails_at(step: Step, passed: usize) -> Option<Hook> {
    fails(step, passed..usize::MAX, err!("the process stopped"))
}

/// A hook that fails at these ones of the step.
fn fails(step: Step, which: Range<usize>, error: Error) -> Option<Hook> {
    let seen = AtomicUsize::new(0);
    Some(Box::new(move |current| {
        let fails = current == step && which.contains(&seen.fetch_add(1, Ordering::Relaxed));
        let error = error.clone();
        Box::pin(async move { if fails { Err(error) } else { Ok(()) } })
    }))
}

/// Creates the documents and an audit entry for each, three writes a document, in one transaction.
async fn fill(store: &Store, count: usize) -> Result<()> {
    atomic(store, &Ctx::background(), |ctx| async move {
        for number in 0..count {
            let id = format!("run-{number:04}");
            store.put(&ctx, Kind::Runs, document(&id, "p"), 0).await?;
            store.audit(&ctx, "p", "actor", "created", &id, 1)?;
        }
        Ok(())
    })
    .await
}

/// How many items belong to no record: a journal's, and the fence while it names a pending commit.
async fn leftovers(table: &Table) -> usize {
    let items = table.items().await;
    let left = items.iter().filter(|item| {
        let key = item.key();
        key.partition.starts_with("journal#") || key == Key::fence() && item.has(PENDING)
    });
    left.count()
}

#[tokio::test]
async fn a_commit_may_have_more_writes_than_one_database_transaction_holds() {
    let Some(table) = Table::create().await else { return };
    let (ctx, store) = (Ctx::background(), store(&table));
    fill(&store, 350).await.unwrap();
    let state = table.state().await;
    assert_eq!((state.documents.len(), state.revisions.len(), state.audit.len()), (350, 350, 350));
    assert_eq!(state.audit[349].sequence, 350);
    assert_eq!(leftovers(&table).await, 0);
    // Changing and removing in the same way.
    put(&store, &ctx, Kind::Memberships, &document("m", "p"), 0).await.unwrap();
    let store = &store;
    atomic(&**store, &ctx, |ctx| async move {
        for number in 0..350 {
            store.put(&ctx, Kind::Runs, document(&format!("run-{number:04}"), "p"), 1).await?;
        }
        store.remove_membership(&ctx, "m").await
    })
    .await
    .unwrap();
    assert!(store.get(&ctx, Kind::Memberships, "m").await.unwrap().is_none());
    let runs = store.list(&ctx, Kind::Runs, None).await.unwrap();
    assert_eq!(runs.len(), 350);
    assert!(runs.iter().all(|run| revision_of(run) == 2));
}

#[tokio::test]
async fn a_commit_may_have_more_bytes_than_one_database_transaction_holds() {
    let Some(table) = Table::create().await else { return };
    let (ctx, store) = (Ctx::background(), store(&table));
    // 24 documents of almost the largest inline body, each written with its revision: 12 MB in 48 writes.
    let padding = "한".repeat(INLINE_BODY_BYTES / 3 - 100);
    let (store, body) = (&store, &with(&document("", "p"), "text", padding.clone()));
    atomic(&**store, &ctx, |ctx| async move {
        for number in 0..24 {
            store.put(&ctx, Kind::Runs, with(body, "id", format!("run-{number:02}")), 0).await?;
        }
        Ok(())
    })
    .await
    .unwrap();
    let listed = store.list(&ctx, Kind::Runs, None).await.unwrap();
    assert_eq!(listed.len(), 24);
    assert!(listed.iter().all(|run| fields(run).text("text") == padding));
    assert_eq!(leftovers(&table).await, 0);
}

/// The commit was decided before its writer stopped, so its transaction succeeded.
async fn finished_by_the_next_transactions(interrupted: impl Fn(&Table) -> Arc<Store>) {
    let Some(table) = Table::create().await else { return };
    fill(&interrupted(&table), 150).await.unwrap();
    assert!(leftovers(&table).await > 0, "nothing was interrupted");
    // Three other processes at once: the transactions of each see all of it, whoever finishes it.
    let others = (0..3).map(|number| {
        let other = store(&table);
        async move {
            let other = &other;
            atomic(&**other, &Ctx::background(), |ctx| async move {
                assert_eq!(other.list(&ctx, Kind::Runs, None).await?.len(), 150);
                other.put(&ctx, Kind::Examples, document(&format!("example-{number}"), "p"), 0).await
            })
            .await
        }
    });
    futures::future::try_join_all(others).await.unwrap();
    let state = table.state().await;
    assert_eq!((state.documents.len(), state.audit.len()), (153, 150));
    assert!(!table.item(&Key::fence()).await.unwrap().has(PENDING));
}

#[tokio::test]
async fn a_decided_commit_of_which_nothing_was_applied_is_finished_by_the_next_transactions() {
    finished_by_the_next_transactions(|table| Interrupted::store(table, fails_at(Step::Apply, 0), None)).await;
}

#[tokio::test]
async fn a_decided_commit_that_was_applied_in_part_is_finished_by_the_next_transactions() {
    finished_by_the_next_transactions(|table| Interrupted::store(table, fails_at(Step::Apply, 2), None)).await;
}

#[tokio::test]
async fn a_decided_commit_that_was_applied_but_not_ended_is_finished_by_the_next_transactions() {
    finished_by_the_next_transactions(|table| Interrupted::store(table, fails_at(Step::Clear, 0), None)).await;
}

#[tokio::test]
async fn a_commit_that_ended_without_an_answer_leaves_a_journal_nobody_reads() {
    finished_by_the_next_transactions(|table| Interrupted::store(table, None, fails_at(Step::Clear, 0))).await;
}

#[tokio::test(start_paused = true)]
async fn a_step_of_a_decided_commit_is_tried_again_while_another_process_makes_it() {
    for step in [Step::Apply, Step::Clear] {
        let Some(table) = Table::create().await else { return };
        fill(&Interrupted::store(&table, fails_at(Step::Apply, 0), None), 150).await.unwrap();
        // The step fails more often than a transaction has attempts.
        let other = &Interrupted::store(&table, fails(step, 0..7, Refusal::Conflict.into()), None);
        let ctx = Ctx::background();
        let read = atomic(&**other, &ctx, |ctx| async move { other.list(&ctx, Kind::Runs, None).await });
        assert_eq!(read.await.unwrap().len(), 150);
        assert_eq!(leftovers(&table).await, 0);
    }
}

#[tokio::test]
async fn a_commit_stopped_before_its_decision_is_never_read() {
    let Some(table) = Table::create().await else { return };
    let stopped = fill(&Interrupted::store(&table, fails_at(Step::Decide, 0), None), 150).await;
    assert_eq!(stopped.unwrap_err().to_string(), "the process stopped");
    put(&store(&table), &Ctx::background(), Kind::Examples, &document("example", "p"), 0).await.unwrap();
    let state = table.state().await;
    assert_eq!((state.documents.len(), state.audit.len()), (1, 0));
}

#[tokio::test]
async fn a_commit_whose_decision_got_no_answer_is_kept_for_the_next_transaction() {
    let Some(table) = Table::create().await else { return };
    let unknown = fill(&Interrupted::store(&table, None, fails_at(Step::Decide, 0)), 150).await;
    assert_eq!(unknown.unwrap_err().to_string(), "the process stopped");
    assert_eq!(table.state().await.documents.len(), 0);
    let other = store(&table);
    put(&other, &Ctx::background(), Kind::Examples, &document("example", "p"), 0).await.unwrap();
    let state = table.state().await;
    assert_eq!((state.documents.len(), state.audit.len()), (151, 150));
    assert_eq!(leftovers(&table).await, 0);
}

#[tokio::test]
async fn a_large_commit_loses_whole_to_another_writer() {
    let Some(table) = Table::create().await else { return };
    let (other, lost) = (store(&table), Arc::new(AtomicBool::new(false)));
    let store = Interrupted::store(
        &table,
        Some(Box::new(move |step| {
            let (other, lost) = (other.clone(), lost.clone());
            Box::pin(async move {
                if step == Step::Decide && !lost.swap(true, Ordering::Relaxed) {
                    put(&other, &Ctx::background(), Kind::Runs, &document("run-0000", "p"), 0).await?;
                }
                Ok(())
            })
        })),
        None,
    );
    // Its journal was complete when the other writer took one of its documents: run again, it finds the document.
    let refused = fill(&store, 150).await;
    assert!(!refused.as_ref().is_err_and(|error| error.is(&WriteContention)));
    assert_refused(refused, Code::Conflict);
    let state = table.state().await;
    assert_eq!((state.documents.len(), state.audit.len(), leftovers(&table).await), (1, 0, 0));
}

#[tokio::test(start_paused = true)]
async fn only_what_another_writer_or_a_full_table_refused_is_tried_again() {
    let Some(table) = Table::create().await else { return };
    let canceled = |reason: &str| Refusal::Canceled(vec!["None".to_owned(), reason.to_owned()]);
    for (number, (failure, attempts)) in [
        (Error::from(Refusal::Conflict), 2),
        (canceled("TransactionConflict").into(), 2),
        (canceled("ThrottlingError").into(), 2),
        (canceled("ProvisionedThroughputExceeded").into(), 2),
        (canceled("ConditionalCheckFailed").into(), 2),
        (canceled("ValidationError").into(), 1),
        (canceled("ItemCollectionSizeLimitExceeded").into(), 1),
        (Refusal::ConditionFailed.into(), 1),
        (err!("no connection"), 1),
    ]
    .into_iter()
    .enumerate()
    {
        let requests = Arc::new(AtomicUsize::new(0));
        let (counted, refusal) = (requests.clone(), failure.clone());
        let refuses_first: Hook = Box::new(move |_| {
            let first = counted.fetch_add(1, Ordering::Relaxed) == 0;
            let refusal = refusal.clone();
            Box::pin(async move { if first { Err(refusal) } else { Ok(()) } })
        });
        let store = Interrupted::store(&table, Some(refuses_first), None);
        let id = number.to_string();
        let written = put(&store, &Ctx::background(), Kind::Runs, &document(&id, "p"), 0).await;
        assert_eq!(requests.load(Ordering::Relaxed), attempts, "{failure:?}");
        assert_eq!(written.is_ok(), attempts == 2, "{failure:?}");
        let stored = store.get(&Ctx::background(), Kind::Runs, &id).await.unwrap();
        assert_eq!(stored.is_some(), attempts == 2, "{failure:?}");
    }
}

#[tokio::test]
async fn a_pending_commit_without_its_journal_stops_the_store() {
    let Some(table) = Table::create().await else { return };
    let interrupted = Interrupted::store(&table, fails_at(Step::Apply, 0), None);
    fill(&interrupted, 150).await.unwrap();
    let mut keys = table.items().await.into_iter().map(|item| item.key());
    let lost = keys.find(|key| key.partition.starts_with("journal#")).unwrap();
    table.database().transact(&Ctx::background(), vec![Action::Delete(lost)]).await.unwrap();
    let refused = put(&store(&table), &Ctx::background(), Kind::Runs, &document("late", "p"), 0).await;
    assert!(refused.is_err());
    assert_eq!(table.state().await.documents.len(), 0);
}

#[tokio::test]
async fn a_credential_and_a_session_are_recorded_once() {
    let Some(table) = Table::create().await else { return };
    let (ctx, store) = (Ctx::background(), store(&table));
    let (ctx, store) = (&ctx, &store);
    let save = async |project: &str, token: &str| {
        let credential = Credential { token: token.to_owned(), ..Credential::default() };
        let (credential, session) = (&credential, &format!("session-{token}"));
        atomic(&**store, ctx, |ctx| async move {
            store.save_secret(&ctx, project, "credential", credential).await?;
            store.add_token(&ctx, session, "owner", None).await
        })
        .await
    };
    save("one", "first-token").await.unwrap();
    let before = table.state().await;
    assert_refused(save("two", "second-token").await, Code::Conflict);
    let again =
        atomic(
            &**store,
            ctx,
            |ctx| async move { store.add_token(&ctx, "session-first-token", "other", None).await },
        );
    assert_refused(again.await, Code::Conflict);
    assert_eq!(table.state().await, before);
    assert!(of(&before.documents, Kind::Users).is_empty());
}
