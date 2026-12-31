use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use base::{Error, Result, err};
use ctx::Ctx;
use domain::Code;
use jsjson::{Raw, obj};
use platform::{Context, Dependencies, StateStore, is_work_list_kind};
use store::{Boxed, Kind, Transactions, atomic};
use tokio::sync::Notify;

use crate::support::{Memory, code, context, context_of};

fn work() -> (Context, Arc<Memory>) {
    let store = Arc::new(Memory::default());
    for (kind, id) in [(Kind::Runs, "run-1"), (Kind::RuntimeExecutions, "work-1"), (Kind::Requests, "request-1")] {
        store.add(kind, obj! { "id" => id, "projectId" => "p-1", "revision" => 0 });
    }
    (context_of(&store), store)
}

async fn listed(store: &dyn StateStore, ctx: &Ctx, kind: Kind) -> usize {
    store.list(ctx, kind, None).await.unwrap().len()
}

fn another_run() -> Raw {
    obj! { "id" => "run-2", "projectId" => "p-1", "revision" => 0 }.to_json().into()
}

#[tokio::test]
async fn a_tick_reads_each_work_list_once() {
    let (context, store) = work();
    let ctx = Ctx::background();
    let tick = async |ctx: Ctx| {
        for _ in 0..3 {
            listed(&*context.store, &ctx, Kind::Runs).await;
            listed(&*context.store, &ctx, Kind::RuntimeExecutions).await;
            context.store.list(&ctx, Kind::Runs, Some("p-1")).await.unwrap();
        }
    };
    context.reading(&ctx, tick).await;
    assert_eq!(store.lists(Kind::Runs), 2, "once of the installation and once of the project");
    assert_eq!(store.lists(Kind::RuntimeExecutions), 3, "the runner writes them elsewhere");

    listed(&*context.store, &ctx, Kind::Runs).await;
    listed(&*context.store, &ctx, Kind::Runs).await;
    assert_eq!(store.lists(Kind::Runs), 4, "outside a tick each list reads the store");
}

#[tokio::test]
async fn a_write_makes_the_tick_read_its_kind_again() {
    for failure in [None, Some(Code::Conflict)] {
        let (context, store) = work();
        let tick = async |ctx: Ctx| {
            listed(&*context.store, &ctx, Kind::Runs).await;
            listed(&*context.store, &ctx, Kind::Requests).await;
            if let Some(failure) = failure {
                store.fail_with(failure);
            }
            assert_eq!(code(&context.store.put(&ctx, Kind::Runs, another_run(), 0).await), failure);
            let runs = listed(&*context.store, &ctx, Kind::Runs).await;
            assert_eq!(runs, if failure.is_some() { 1 } else { 2 });
            listed(&*context.store, &ctx, Kind::Requests).await;
        };
        context.reading(&Ctx::background(), tick).await;
        assert_eq!((store.lists(Kind::Runs), store.lists(Kind::Requests)), (2, 1), "{failure:?}");
    }
}

/// The memory with a list that is held once it was read, and transactions whose writes land when they commit.
struct Slow {
    memory: Arc<Memory>,
    /// Taken by the first list: told when it was read, then waiting to answer.
    held: Mutex<Option<Arc<Held>>>,
    /// What a transaction put so far; None outside one.
    pending: Mutex<Option<Vec<(Kind, Raw)>>>,
    committing: Option<Arc<Held>>,
}

#[derive(Default)]
struct Held {
    is_reached: Notify,
    goes_on: Notify,
}

impl Held {
    async fn wait(&self) {
        self.is_reached.notify_one();
        self.goes_on.notified().await;
    }
}

#[async_trait]
impl StateStore for Slow {
    fn inner(&self) -> &dyn StateStore {
        &*self.memory
    }

    async fn list(&self, ctx: &Ctx, kind: Kind, project: Option<&str>) -> Result<Vec<Raw>> {
        let list = self.memory.list(ctx, kind, project).await;
        let held = self.held.lock().unwrap().take();
        if let Some(held) = held {
            held.wait().await;
        }
        list
    }

    async fn put(&self, ctx: &Ctx, kind: Kind, value: Raw, expected: i64) -> Result<Raw> {
        if let Some(pending) = &mut *self.pending.lock().unwrap() {
            pending.push((kind, value.clone()));
            return Ok(value);
        }
        self.memory.put(ctx, kind, value, expected).await
    }
}

impl Transactions for Slow {
    fn atomic_dyn<'a>(
        &'a self,
        ctx: &'a Ctx,
        operation: &'a (dyn Fn(Ctx) -> Boxed<'a, Result<()>> + Send + Sync),
    ) -> Boxed<'a, Result<()>> {
        Box::pin(async move {
            *self.pending.lock().unwrap() = Some(Vec::new());
            operation(ctx.clone()).await?;
            if let Some(committing) = &self.committing {
                committing.wait().await;
            }
            let written = self.pending.lock().unwrap().take().unwrap_or_default();
            for (kind, value) in written {
                self.memory.put(ctx, kind, value, 0).await?;
            }
            Ok(())
        })
    }
}

fn slow_work(held: Option<Arc<Held>>, committing: Option<Arc<Held>>) -> Context {
    let (_, memory) = work();
    let slow = Slow { memory, held: Mutex::new(held), pending: Mutex::new(None), committing };
    context(Dependencies::new(Arc::new(slow)))
}

#[tokio::test]
async fn a_list_read_while_its_kind_is_written_never_answers_the_tick_again() {
    let held = Arc::new(Held::default());
    let context = slow_work(Some(held.clone()), None);
    let tick = async |ctx: Ctx| {
        let writing = async {
            held.is_reached.notified().await;
            context.store.put(&ctx, Kind::Runs, another_run(), 0).await.unwrap();
            held.goes_on.notify_one();
        };
        let (runs, ()) = tokio::join!(listed(&*context.store, &ctx, Kind::Runs), writing);
        assert_eq!(runs, 1, "read before the write");
        assert_eq!(listed(&*context.store, &ctx, Kind::Runs).await, 2);
    };
    context.reading(&Ctx::background(), tick).await;
}

#[tokio::test]
async fn a_list_read_before_a_transaction_commits_never_answers_the_tick_again() {
    let committing = Arc::new(Held::default());
    let context = slow_work(None, Some(committing.clone()));
    let state = &*context.store;
    let tick = async |ctx: Ctx| {
        let writing = atomic(state, &ctx, |ctx| async move { state.put(&ctx, Kind::Runs, another_run(), 0).await });
        let reading = async {
            committing.is_reached.notified().await;
            assert_eq!(listed(state, &ctx, Kind::Runs).await, 1, "nothing is written yet");
            committing.goes_on.notify_one();
        };
        let (written, ()) = tokio::join!(writing, reading);
        written.unwrap();
        assert_eq!(listed(state, &ctx, Kind::Runs).await, 2);
    };
    context.reading(&Ctx::background(), tick).await;
}

#[tokio::test]
async fn a_transaction_reads_the_store() {
    let (context, store) = work();
    let state = &*context.store;
    let tick = async |ctx: Ctx| {
        listed(state, &ctx, Kind::Runs).await;
        let twice = atomic(state, &ctx, |ctx| async move {
            listed(state, &ctx, Kind::Runs).await;
            listed(state, &ctx, Kind::Runs).await;
            state.put(&ctx, Kind::Runs, another_run(), 0).await
        });
        twice.await.unwrap();
        assert_eq!(store.lists(Kind::Runs), 3);
        // The write inside the transaction makes the tick read the kind again too.
        assert_eq!(listed(state, &ctx, Kind::Runs).await, 2);
        assert_eq!(store.lists(Kind::Runs), 4);
    };
    context.reading(&Ctx::background(), tick).await;

    let tick = async |ctx: Ctx| {
        atomic(state, &ctx, |ctx| async move { Ok(listed(state, &ctx, Kind::Runs).await) }).await.unwrap();
        listed(state, &ctx, Kind::Runs).await;
    };
    context.reading(&Ctx::background(), tick).await;
    assert_eq!(store.lists(Kind::Runs), 6, "what a transaction read never answers the tick");
}

#[tokio::test]
async fn work_that_outlives_its_tick_reads_the_store() {
    let (context, store) = work();
    let mut kept = None;
    let failed: Result<(), Error> = context
        .reading(&Ctx::background(), async |ctx: Ctx| {
            listed(&*context.store, &ctx, Kind::Runs).await;
            kept = Some(ctx);
            Err(err!("the work failed"))
        })
        .await;
    assert_eq!(failed.unwrap_err().to_string(), "the work failed");
    let kept = kept.unwrap();
    listed(&*context.store, &kept, Kind::Runs).await;
    listed(&*context.store, &kept, Kind::Runs).await;
    assert_eq!(store.lists(Kind::Runs), 3);
}

#[test]
fn the_work_list_is_what_a_tick_decides_from() {
    let listed: Vec<Kind> = Kind::ALL.iter().copied().filter(|kind| is_work_list_kind(*kind)).collect();
    let expected = [
        Kind::Runs,
        Kind::Requests,
        Kind::Pulls,
        Kind::Operations,
        Kind::Projects,
        Kind::EventConnections,
        Kind::ControlJobs,
        Kind::FactoryDefinitions,
    ];
    assert_eq!(listed.len(), expected.len());
    assert!(expected.iter().all(|kind| listed.contains(kind)));
}
