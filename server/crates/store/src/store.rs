use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use base::Result;
use bytes::Bytes;
use ctx::Ctx;
use domain::{Code, ensure, fail};
use schemaset::Invalid;
use table::Database;

use crate::codec::Codec;
use crate::{Boxed, CanonicalBlobs};

/// A check a transaction makes before its writes; an error refuses the transaction. It gets the transaction's
/// context, so what it reads belongs to the transaction.
pub type Guard = Arc<dyn Fn(Ctx) -> Boxed<'static, Result<()>> + Send + Sync>;

/// The [`Guard`] of a closure: `guard(move |ctx| { let runs = runs.clone(); async move { runs.check(&ctx).await } })`.
pub fn guard<F, Fut>(check: F) -> Guard
where
    F: Fn(Ctx) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<()>> + Send + 'static,
{
    Arc::new(move |ctx| Box::pin(check(ctx)))
}

/// What a [`Store`] is opened with.
pub struct Options {
    /// The canonical table.
    pub database: Arc<dyn Database>,
    /// The installation's data key: 32 bytes as hex.
    pub encryption_key: String,
    /// Where bodies too large for an item are kept; a store without it refuses to write one.
    pub blobs: Option<Arc<dyn CanonicalBlobs>>,
    /// The record contract the store keeps; None stores and returns bodies as given.
    pub records: Option<Records>,
}

/// The canonical-record contract of an installation's release: the store returns every body as the contract knows it
/// and writes none that it refuses.
#[derive(Clone, Copy)]
pub struct Records {
    /// A stored body of a kind without the members the contract does not know (a field a later release added), and
    /// otherwise as stored.
    pub known: fn(&str, Bytes) -> Bytes,
    /// Refuses a body of a kind that is not valid under the contract, unknown members included.
    pub check: fn(&str, &[u8]) -> Result<(), Invalid>,
}

/// The shared durable state of one installation.
pub struct Store {
    /// Tells this store's transactions from another's in a context.
    pub(crate) id: u64,
    pub(crate) database: Arc<dyn Database>,
    pub(crate) blobs: Option<Arc<dyn CanonicalBlobs>>,
    pub(crate) codec: Codec,
    pub(crate) records: Option<Records>,
    /// Queues this instance's transactions: the installation's epoch serializes them anyway, and queueing before the
    /// epoch is read keeps unrelated local writers from exhausting each other's retries.
    pub(crate) lane: tokio::sync::Mutex<()>,
    /// Draws a number below the one given, which is above 0, for a retry's wait.
    pub(crate) jitter: Box<dyn Fn(u64) -> u64 + Send + Sync>,
    control: Mutex<Control>,
}

struct Control {
    lease_guard: Option<Guard>,
    admits: bool,
}

impl Store {
    /// A store for the options. It does not connect; [`Store::open`] checks the table.
    pub fn new(options: Options) -> Result<Store> {
        static STORES: AtomicU64 = AtomicU64::new(0);
        Ok(Store {
            id: STORES.fetch_add(1, Ordering::Relaxed),
            database: options.database,
            blobs: options.blobs,
            codec: Codec::new(&options.encryption_key)?,
            records: options.records,
            lane: tokio::sync::Mutex::new(()),
            jitter: Box::new(|bound| fastrand::u64(..bound)),
            control: Mutex::new(Control { lease_guard: None, admits: true }),
        })
    }

    /// Checks that the canonical table can be read.
    pub async fn open(&self, ctx: &Ctx) -> Result<()> {
        self.read_fence(ctx).await.map(|_| ())
    }

    /// Sets the check every guarded transaction makes before its writes and again before it commits; None removes
    /// it. The store owns the check: one that uses this store holds it weakly, or neither is ever freed.
    pub fn set_lease_guard(&self, guard: Option<Guard>) {
        self.control.lock().unwrap_or_else(PoisonError::into_inner).lease_guard = guard;
    }

    /// Refuses [`Store::assert_control`] from now on.
    pub fn stop_admission(&self) {
        self.control.lock().unwrap_or_else(PoisonError::into_inner).admits = false;
    }

    /// Checks that this store still admits work under its lease guard.
    pub async fn assert_control(&self, ctx: &Ctx) -> Result<()> {
        ensure(self.control.lock().unwrap_or_else(PoisonError::into_inner).admits, Code::NotReady)?;
        match self.lease_guard() {
            Some(guard) => guard(ctx.clone()).await,
            None => fail(Code::NotReady),
        }
    }

    pub(crate) fn lease_guard(&self) -> Option<Guard> {
        self.control.lock().unwrap_or_else(PoisonError::into_inner).lease_guard.clone()
    }
}
