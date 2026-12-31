//! The lists one dispatcher tick reads: once each, and again only after a write changed them.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use base::Result;
use ctx::Ctx;
use jsjson::Raw;
use store::{Boxed, Kind, Transactions, atomic};

use crate::StateStore;

/// Whether the kind is part of the canonical work list, which a dispatcher tick reads again and again: requests, runs,
/// pull requests, operations, projects, event connections, control jobs and factory definitions. Other kinds, runtime
/// executions among them, which the runner writes through a store of its own, are always read from the store.
///
/// A change to one of these kinds is what a pass reacts to. The API announces it once the request that made it is
/// answered, so a pass dispatches it, judges its stops and keeps its deadlines without waiting for the schedule:
/// follow the request's writes with [`store::with_changes`] and ask `changes.wrote(is_work_list_kind)`. Signing in or
/// out, a read, or a change no tick reads (a user's name, a membership) is not announced.
pub fn is_work_list_kind(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::Runs
            | Kind::Requests
            | Kind::Pulls
            | Kind::Operations
            | Kind::Projects
            | Kind::EventConnections
            | Kind::ControlJobs
            | Kind::FactoryDefinitions
    )
}

#[derive(Default)]
struct Reads {
    /// The lists the tick read, by kind and project (None: of every project).
    lists: HashMap<(Kind, Option<String>), Vec<Raw>>,
    /// How often each kind was forgotten. A list that was on its way meanwhile may be older than the write, so it is not
    /// kept.
    changes: HashMap<Kind, u64>,
}

impl Reads {
    fn changes(&self, kind: Kind) -> u64 {
        self.changes.get(&kind).copied().unwrap_or_default()
    }
}

/// What the tick of a context read so far; None once the tick ended.
#[derive(Clone)]
struct TickSnapshot(Arc<Mutex<Option<Reads>>>);

/// The transaction the context belongs to, whose reads the snapshot must not answer, with the kinds put in it; None
/// outside one.
struct InTransaction(Option<Arc<Mutex<HashSet<Kind>>>>);

impl InTransaction {
    fn written(ctx: &Ctx) -> Option<&Arc<Mutex<HashSet<Kind>>>> {
        ctx.value::<InTransaction>()?.0.as_ref()
    }
}

impl TickSnapshot {
    /// The snapshot that answers the context's lists: none outside a tick, after it, or inside a transaction.
    fn answering(ctx: &Ctx) -> Option<&TickSnapshot> {
        let in_transaction = InTransaction::written(ctx).is_some();
        ctx.value::<TickSnapshot>().filter(|snapshot| !in_transaction && snapshot.reads().is_some())
    }

    fn reads(&self) -> MutexGuard<'_, Option<Reads>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Makes the tick read the kind again: a write changed what it lists.
    fn forget(ctx: &Ctx, kind: Kind) {
        if let Some(snapshot) = ctx.value::<TickSnapshot>()
            && let Some(reads) = &mut *snapshot.reads()
        {
            reads.lists.retain(|(listed, _), _| *listed != kind);
            *reads.changes.entry(kind).or_default() += 1;
        }
    }
}

/// Ends the tick's snapshot when the tick returns, however it does: work it started that goes on reads the store.
struct EndOfTick(TickSnapshot);

impl Drop for EndOfTick {
    fn drop(&mut self) {
        *self.0.reads() = None;
    }
}

/// Runs a dispatcher tick on a snapshot of the lists it reads through a [`SnapshotStore`].
pub async fn reading<Fut: Future>(ctx: &Ctx, work: impl FnOnce(Ctx) -> Fut) -> Fut::Output {
    let tick = EndOfTick(TickSnapshot(Arc::new(Mutex::new(Some(Reads::default())))));
    work(ctx.with_value(tick.0.clone()).with_value(InTransaction(None))).await
}

/// A store whose lists of the work list a tick reads once: each is answered from the tick's first read until the tick
/// ends or a write through this store changes the kind, so the tick decides from one state instead of listing again for
/// each decision. A list read while such a write was on its way answers its own reader only. Outside a tick, and inside a
/// transaction opened through it, it is the inner store itself, so conditional writes keep checking current revisions.
pub struct SnapshotStore(pub Arc<dyn StateStore>);

#[async_trait]
impl StateStore for SnapshotStore {
    fn inner(&self) -> &dyn StateStore {
        &*self.0
    }

    async fn list(&self, ctx: &Ctx, kind: Kind, project: Option<&str>) -> Result<Vec<Raw>> {
        let snapshot = TickSnapshot::answering(ctx).filter(|_| is_work_list_kind(kind));
        let Some(snapshot) = snapshot else { return self.0.list(ctx, kind, project).await };
        let key = (kind, project.map(str::to_owned));
        let known = snapshot.reads().as_ref().map(|reads| (reads.lists.get(&key).cloned(), reads.changes(kind)));
        let (known, changes) = known.unwrap_or_default();
        if let Some(known) = known {
            return Ok(known);
        }
        let list = self.0.list(ctx, kind, project).await?;
        if let Some(reads) = &mut *snapshot.reads()
            && reads.changes(kind) == changes
        {
            reads.lists.insert(key, list.clone());
        }
        Ok(list)
    }

    /// The kind is read again after the write whether it succeeded or not: one that fails may have left nothing, but
    /// the next read must see whatever it did. What a transaction puts is there once it ended, so the kind is forgotten
    /// again then.
    async fn put(&self, ctx: &Ctx, kind: Kind, value: Raw, expected: i64) -> Result<Raw> {
        if let Some(written) = InTransaction::written(ctx) {
            written.lock().unwrap_or_else(PoisonError::into_inner).insert(kind);
        }
        TickSnapshot::forget(ctx, kind);
        let stored = self.0.put(ctx, kind, value, expected).await;
        TickSnapshot::forget(ctx, kind);
        stored
    }
}

impl Transactions for SnapshotStore {
    fn atomic_dyn<'a>(
        &'a self,
        ctx: &'a Ctx,
        operation: &'a (dyn Fn(Ctx) -> Boxed<'a, Result<()>> + Send + Sync),
    ) -> Boxed<'a, Result<()>> {
        Box::pin(async move {
            // A transaction inside another one lands with it.
            let written = InTransaction::written(ctx).cloned().unwrap_or_default();
            let transaction = |ctx: Ctx| operation(ctx.with_value(InTransaction(Some(written.clone()))));
            let ended = atomic(&*self.0, ctx, transaction).await;
            for kind in written.lock().unwrap_or_else(PoisonError::into_inner).iter() {
                TickSnapshot::forget(ctx, *kind);
            }
            ended
        })
    }
}
