//! Transactions: their attempts, what one attempt has read and written, and why an attempt is made again.

use std::collections::HashMap;
use std::fmt;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use base::{Error, Result};
use ctx::Ctx;
use domain::{Code, WriteContention, ensure, fail};
use table::{Item, Key, Refusal};

use crate::commit::Write;
use crate::{Store, check_step};

/// A transaction that loses to another writer is made again after a wait drawn uniformly below
/// `RETRY_BASE` · 2^(n−1) for its n-th loss, at most `RETRY_CAP` ("full jitter"), so writers that lost to each other
/// spread out instead of retrying in step; the waits of one transaction add up to less than 375 ms.
pub const TRANSACTION_ATTEMPTS: u32 = 5;
const RETRY_BASE: Duration = Duration::from_millis(25);
const RETRY_CAP: Duration = Duration::from_millis(400);

pub type Boxed<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What a transaction runs: the operation of [`atomic`] behind a pointer.
pub type Operation<'a> = dyn Fn(Ctx) -> Boxed<'a, Result<()>> + Send + Sync + 'a;

/// A store that runs transactions, for an interface over the store to extend. Callers use [`atomic`].
pub trait Transactions: Send + Sync {
    fn atomic_dyn<'a>(
        &'a self,
        ctx: &'a Ctx,
        operation: &'a (dyn Fn(Ctx) -> Boxed<'a, Result<()>> + Send + Sync),
    ) -> Boxed<'a, Result<()>>;
}

/// Runs the operation in one canonical transaction under the lease and step guards and answers its value once its
/// writes are committed: `atomic(&*store, ctx, |ctx| async move { store.put(&ctx, …).await })`.
///
/// The operation gets the transaction's context and must use it for everything it does; naming it `ctx` hides the
/// outer one, through which it would write outside the transaction, or wait for itself. It may run several times, each
/// time as if for the first: it keeps external I/O out and returns what it found instead of changing what it
/// captured. An error, and only an error, rolls its writes back. Inside a transaction of the same store it joins that
/// transaction.
///
/// A transaction that loses every attempt to other writers fails with [`WriteContention`], a conflict that says nothing
/// about the operation.
pub async fn atomic<T, F, Fut>(store: &(impl Transactions + ?Sized), ctx: &Ctx, operation: F) -> Result<T>
where
    F: Fn(Ctx) -> Fut + Send + Sync,
    Fut: Future<Output = Result<T>> + Send,
    T: Send,
{
    // Holds the value of the latest attempt: only the committed one is the last.
    let latest = Mutex::new(None);
    let attempt = |ctx: Ctx| -> Boxed<'_, Result<()>> {
        let running = operation(ctx);
        let latest = &latest;
        Box::pin(async move {
            let value = running.await?;
            *latest.lock().unwrap_or_else(PoisonError::into_inner) = Some(value);
            Ok(())
        })
    };
    store.atomic_dyn(ctx, &attempt).await?;
    let value = latest.into_inner().unwrap_or_else(PoisonError::into_inner);
    value.ok_or_else(|| Code::InternalError.error())
}

impl Transactions for Store {
    fn atomic_dyn<'a>(
        &'a self,
        ctx: &'a Ctx,
        operation: &'a (dyn Fn(Ctx) -> Boxed<'a, Result<()>> + Send + Sync),
    ) -> Boxed<'a, Result<()>> {
        Box::pin(self.transaction(ctx, operation, true))
    }
}

/// The store's transactions without the lease and step guards: those of the leases the guards ask for.
pub struct Unguarded<'s>(pub &'s Store);

impl Transactions for Unguarded<'_> {
    fn atomic_dyn<'a>(
        &'a self,
        ctx: &'a Ctx,
        operation: &'a (dyn Fn(Ctx) -> Boxed<'a, Result<()>> + Send + Sync),
    ) -> Boxed<'a, Result<()>> {
        Box::pin(self.0.transaction(ctx, operation, false))
    }
}

/// A transaction that lost to another writer: the installation's epoch is no longer the one it began on.
#[derive(Debug, PartialEq)]
pub struct FenceMoved;

impl fmt::Display for FenceMoved {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("store: installation fence moved")
    }
}

impl std::error::Error for FenceMoved {}

/// One attempt of a transaction, which its context carries.
pub struct Attempt {
    /// The store whose transaction it is, so another store's is never mistaken for it.
    store: u64,
    /// None once the attempt ended.
    state: Mutex<Option<State>>,
}

/// What an attempt has read and will commit.
#[derive(Default)]
pub struct State {
    /// The writes in the order each item was first written.
    pub writes: Vec<Write>,
    index: HashMap<Key, usize>,
    /// The last revision of each document the transaction read or wrote, by partition.
    latest: HashMap<String, Option<Item>>,
    /// The audit sequence the transaction reached.
    pub sequence: i64,
}

impl Attempt {
    fn new(store: u64, sequence: i64) -> Attempt {
        Attempt { store, state: Mutex::new(Some(State { sequence, ..State::default() })) }
    }

    /// Reads or changes the state; an internal error once the attempt ended.
    pub fn with<T>(&self, step: impl FnOnce(&mut State) -> T) -> Result<T> {
        match self.state.lock().unwrap_or_else(PoisonError::into_inner).as_mut() {
            Some(state) => Ok(step(state)),
            None => fail(Code::InternalError),
        }
    }

    /// Ends the attempt: work that still holds its context can neither read nor write through it.
    fn end(&self) -> Option<State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

impl State {
    /// The item the transaction left at the key: `Some(None)` for one it deleted, None when it wrote none.
    pub fn written(&self, key: &Key) -> Option<Option<Item>> {
        self.index.get(key).map(|at| self.writes[*at].item.clone())
    }

    /// Records a write; a later one of the same item replaces it.
    pub fn write(&mut self, write: Write) {
        match self.index.get(&write.key) {
            Some(at) => self.writes[*at] = write,
            None => {
                self.index.insert(write.key.clone(), self.writes.len());
                self.writes.push(write);
            }
        }
    }

    /// The last revision in the document's partition as the transaction read or wrote it, so it reads each document
    /// once; None when it did neither.
    pub fn latest(&self, partition: &str) -> Option<Option<Item>> {
        self.latest.get(partition).cloned()
    }

    pub fn remember(&mut self, partition: String, latest: Option<Item>) {
        self.latest.insert(partition, latest);
    }
}

/// Ends the attempt when it is dropped, also by a panic of the operation.
struct Running(Arc<Attempt>);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.end();
    }
}

tokio::task_local! {
    /// The stores whose transactions the running future is part of.
    static INSIDE: Vec<u64>;
}

impl Store {
    /// The store's transaction the context carries; an internal error when that one already ended.
    pub(crate) fn transaction_of<'a>(&self, ctx: &'a Ctx) -> Result<Option<&'a Attempt>> {
        let attempt = ctx.values::<Arc<Attempt>>().find(|attempt| attempt.store == self.id);
        attempt.map(|attempt| attempt.with(|_| &**attempt)).transpose()
    }

    /// The store's transaction the context carries; an internal error when it carries none.
    pub(crate) fn require_transaction<'a>(&self, ctx: &'a Ctx) -> Result<&'a Attempt> {
        self.transaction_of(ctx)?.ok_or_else(|| Code::InternalError.error())
    }

    async fn transaction(&self, ctx: &Ctx, operation: &Operation<'_>, guarded: bool) -> Result<()> {
        if self.transaction_of(ctx)?.is_some() {
            return operation(ctx.clone()).await;
        }
        let inside = INSIDE.try_with(Vec::clone).unwrap_or_default();
        // It would wait for the end of the transaction it is part of.
        let waits_for_itself = inside.contains(&self.id);
        debug_assert!(
            !waits_for_itself,
            "a transaction was begun inside another of its store with the outer context"
        );
        ensure(!waits_for_itself, Code::InternalError)?;
        let _lane = ctx.run(self.lane.lock()).await?;
        for attempt in 0..TRANSACTION_ATTEMPTS {
            if attempt > 0 {
                ctx.sleep(retry_wait(attempt - 1, &self.jitter)).await?;
            }
            match self.attempt(ctx, operation, guarded, &inside).await {
                Err(error) if lost_to_another(&error) => {}
                answer => return answer,
            }
        }
        Err(WriteContention.into())
    }

    /// Runs the operation once on the current epoch and commits its writes if the epoch has not moved. The
    /// operation's reads are not one snapshot: each shows the records at its own time. So whatever it concluded, an
    /// error included, counts only when the epoch is still the one it began on.
    async fn attempt(&self, ctx: &Ctx, operation: &Operation<'_>, guarded: bool, inside: &[u64]) -> Result<()> {
        let began = self.settled_fence(ctx).await?;
        let running = Running(Arc::new(Attempt::new(self.id, began.sequence)));
        let within = ctx.with_value(running.0.clone());
        let stores = [inside, &[self.id]].concat();
        let ran = INSIDE.scope(stores, self.run_guarded(&within, operation, guarded)).await;
        let ended = running.0.end().unwrap_or_default();
        if let Err(error) = ran {
            // Without the epoch the error is all that is known.
            let moved = self.moved(ctx, &began).await.unwrap_or(false);
            return Err(if moved { FenceMoved.into() } else { error });
        }
        if !ended.writes.is_empty() {
            return self.commit(ctx, &began, &ended.writes, ended.sequence).await;
        }
        if self.moved(ctx, &began).await? { Err(FenceMoved.into()) } else { Ok(()) }
    }

    async fn run_guarded(&self, ctx: &Ctx, operation: &Operation<'_>, guarded: bool) -> Result<()> {
        if guarded {
            self.check_lease(ctx).await?;
            check_step(ctx).await?;
        }
        operation(ctx.clone()).await?;
        if guarded { self.check_lease(ctx).await } else { Ok(()) }
    }

    async fn check_lease(&self, ctx: &Ctx) -> Result<()> {
        match self.lease_guard() {
            Some(guard) => guard(ctx.clone()).await,
            None => Ok(()),
        }
    }
}

/// The wait after the (attempt+1)-th lost attempt: a draw of the jitter below the capped exponential bound.
pub fn retry_wait(attempt: u32, jitter: impl Fn(u64) -> u64) -> Duration {
    let bound = RETRY_BASE.saturating_mul(2_u32.saturating_pow(attempt)).min(RETRY_CAP);
    Duration::from_nanos(jitter(bound.as_nanos() as u64))
}

/// Whether a transaction failed because of another writer's, so making it again on the state that one left may
/// succeed.
pub fn lost_to_another(error: &Error) -> bool {
    error.is(&FenceMoved)
        || error.is(&Refusal::Conflict)
        || canceled_for(error, &["TransactionConflict", "ThrottlingError", "ProvisionedThroughputExceeded"])
}

/// Whether DynamoDB canceled a transaction for one of the reasons.
pub fn canceled_for(error: &Error, reasons: &[&str]) -> bool {
    let Some(Refusal::Canceled(given)) = error.find::<Refusal>() else { return false };
    given.iter().any(|reason| reasons.contains(&reason.as_str()))
}
