//! The canonical store with what happens around the runner's own transactions.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use base::Result;
use ctx::Ctx;
use domain::WriteContention;
use futures::FutureExt;
use futures::future::BoxFuture;
use jsjson::Raw;
use runtime_client::ExecutionStore;
use store::{Boxed, Kind, Transactions, atomic};
use tokio::sync::Semaphore;

use crate::fixture::locked;

type Operation<'a> = dyn Fn(Ctx) -> Boxed<'a, Result<()>> + Send + Sync + 'a;
type Created = Arc<dyn Fn(String) -> BoxFuture<'static, ()> + Send + Sync>;

/// The reads and writes of a store that changes only its transactions.
macro_rules! delegated {
    ($store:ident) => {
        #[async_trait]
        impl ExecutionStore for $store {
            async fn get(&self, ctx: &Ctx, kind: Kind, id: &str) -> Result<Option<Raw>> {
                self.store.get(ctx, kind, id).await
            }

            async fn list(&self, ctx: &Ctx, kind: Kind, project: Option<&str>) -> Result<Vec<Raw>> {
                self.store.list(ctx, kind, project).await
            }

            async fn put(&self, ctx: &Ctx, kind: Kind, value: Raw, expected: i64) -> Result<Raw> {
                self.store.put(ctx, kind, value, expected).await
            }
        }
    };
}

/// Runs a hook with the identity of each execution record a transaction created, once it committed: right after a call
/// recorded its execution and before it marks it sent, where another process may settle the record.
pub struct Recording {
    store: Arc<dyn ExecutionStore>,
    on_created: Created,
    created: Mutex<Option<String>>,
}

impl Recording {
    pub fn new<F>(
        store: Arc<dyn ExecutionStore>,
        on_created: impl Fn(String) -> F + Send + Sync + 'static,
    ) -> Arc<Recording>
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let on_created: Created = Arc::new(move |id| on_created(id).boxed());
        Arc::new(Recording { store, on_created, created: Mutex::default() })
    }
}

impl Transactions for Recording {
    fn atomic_dyn<'a>(&'a self, ctx: &'a Ctx, operation: &'a Operation<'a>) -> Boxed<'a, Result<()>> {
        Box::pin(async move {
            atomic(&*self.store, ctx, operation).await?;
            let created = locked(&self.created).take();
            if let Some(id) = created {
                (self.on_created)(id).await;
            }
            Ok(())
        })
    }
}

#[async_trait]
impl ExecutionStore for Recording {
    async fn get(&self, ctx: &Ctx, kind: Kind, id: &str) -> Result<Option<Raw>> {
        self.store.get(ctx, kind, id).await
    }

    async fn list(&self, ctx: &Ctx, kind: Kind, project: Option<&str>) -> Result<Vec<Raw>> {
        self.store.list(ctx, kind, project).await
    }

    async fn put(&self, ctx: &Ctx, kind: Kind, value: Raw, expected: i64) -> Result<Raw> {
        let stored = self.store.put(ctx, kind, value, expected).await?;
        if kind == Kind::RuntimeExecutions && expected == 0 {
            *locked(&self.created) = stored.object().map(|record| record.text("id"));
        }
        Ok(stored)
    }
}

/// Loses its next transactions to other writers.
pub struct Contended {
    store: Arc<dyn ExecutionStore>,
    losses: Arc<AtomicU32>,
}

impl Contended {
    /// The store, and how many of its next transactions are lost, one each.
    pub fn new(store: Arc<dyn ExecutionStore>) -> (Arc<Contended>, Arc<AtomicU32>) {
        let losses = Arc::<AtomicU32>::default();
        (Contended::losing(store, &losses), losses)
    }

    pub fn losing(store: Arc<dyn ExecutionStore>, losses: &Arc<AtomicU32>) -> Arc<Contended> {
        Arc::new(Contended { store, losses: losses.clone() })
    }
}

impl Transactions for Contended {
    fn atomic_dyn<'a>(&'a self, ctx: &'a Ctx, operation: &'a Operation<'a>) -> Boxed<'a, Result<()>> {
        let lost = self.losses.try_update(Ordering::SeqCst, Ordering::SeqCst, |losses| losses.checked_sub(1));
        if lost.is_ok() {
            return Box::pin(async { Err(WriteContention.into()) });
        }
        self.store.atomic_dyn(ctx, operation)
    }
}

delegated!(Contended);

/// Holds back its transactions until the test lets them go on, after what they decide on was read.
pub struct HeldBack {
    store: Arc<dyn ExecutionStore>,
    waiting: AtomicU32,
    gate: Semaphore,
}

impl HeldBack {
    pub fn new(store: Arc<dyn ExecutionStore>) -> Arc<HeldBack> {
        Arc::new(HeldBack { store, waiting: AtomicU32::default(), gate: Semaphore::new(0) })
    }

    /// How many transactions wait or went on.
    pub fn waiting(&self) -> u32 {
        self.waiting.load(Ordering::SeqCst)
    }

    /// Lets this and every later transaction go on.
    pub fn release(&self) {
        self.gate.close();
    }
}

impl Transactions for HeldBack {
    fn atomic_dyn<'a>(&'a self, ctx: &'a Ctx, operation: &'a Operation<'a>) -> Boxed<'a, Result<()>> {
        Box::pin(async move {
            self.waiting.fetch_add(1, Ordering::SeqCst);
            let _released = self.gate.acquire().await;
            self.store.atomic_dyn(ctx, operation).await
        })
    }
}

delegated!(HeldBack);
