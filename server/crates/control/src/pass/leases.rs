//! The leases a pass holds.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use base::Result;
use ctx::Ctx;
use domain::Code;
use platform::{Context, LogKeys};
use store::{Guard, Lease, guard};

use crate::ports::LeaseStore;
use crate::repeating::Repeating;
use crate::times::{BACKGROUND_LEASE, CONTROLLER_LEASE, LEASE_MS, READS_LEASE};

/// A lease of a pass, in the order in which its writes are admitted: a tick writes under the controller lease, the work
/// beside the ticks under the background lease once the tick let the controller lease go, and what the tracker reads
/// landed is written under the reads lease.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PassLease {
    Controller,
    Background,
    Reads,
}

impl PassLease {
    fn name(self) -> &'static str {
        match self {
            PassLease::Controller => CONTROLLER_LEASE,
            PassLease::Background => BACKGROUND_LEASE,
            PassLease::Reads => READS_LEASE,
        }
    }
}

/// The leases one pass holds. One whose release fails expires.
pub(crate) struct PassLeases {
    store: Arc<dyn LeaseStore>,
    context: Arc<Context>,
    renew_every: Duration,
    /// By [`PassLease`].
    held: Mutex<[Option<Lease>; 3]>,
}

impl PassLeases {
    pub(crate) fn new(store: Arc<dyn LeaseStore>, context: Arc<Context>, renew_every: Duration) -> PassLeases {
        PassLeases { store, context, renew_every, held: Mutex::default() }
    }

    fn held(&self) -> MutexGuard<'_, [Option<Lease>; 3]> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Has the store refuse every guarded write (`not_ready`) that no lease of the pass admits.
    pub(crate) fn guard_store(self: &Arc<Self>) {
        // The store owns its guard, and these leases own the store.
        let leases = Arc::downgrade(self);
        let guard: Guard = guard(move |ctx| {
            let leases = leases.upgrade();
            async move {
                let leases = leases.ok_or(Code::NotReady)?;
                let lease = leases.held().iter().flatten().next().cloned().ok_or(Code::NotReady)?;
                leases.store.assert_lease(&ctx, &lease, leases.context.now()).await
            }
        });
        self.store.set_lease_guard(Some(guard));
    }

    /// Leaves the store without a guard, as the pass ends.
    pub(crate) fn unguard_store(&self) {
        self.store.set_lease_guard(None);
    }

    /// Takes the lease for the owner; false while another owner holds it.
    pub(crate) async fn take(&self, ctx: &Ctx, lease: PassLease, owner: &str) -> Result<bool> {
        let taken = self.store.acquire_lease(ctx, lease.name(), owner, self.context.now(), LEASE_MS).await?;
        let is_taken = taken.is_some();
        self.held()[lease as usize] = taken;
        Ok(is_taken)
    }

    pub(crate) fn holds(&self, lease: PassLease) -> bool {
        self.held()[lease as usize].is_some()
    }

    /// Renews the lease if the pass holds it. A reads lease that was lost is let go, and the pass's ticks write what its
    /// reads land; under any other lease that was lost, writes are refused until it is released.
    pub(crate) async fn renew(&self, ctx: &Ctx, lease: PassLease) {
        let Some(current) = self.held()[lease as usize].clone() else { return };
        let renewed = self.store.renew_lease(ctx, &current, self.context.now(), LEASE_MS).await.ok().flatten();
        let mut held = self.held();
        let held = &mut held[lease as usize];
        // A renewal that ends after another one, or after the release, leaves what that one did.
        if held.as_ref() == Some(&current) && (renewed.is_some() || lease == PassLease::Reads) {
            *held = renewed;
        }
    }

    /// Renews the lease every [`renew_every`](Self::renew_every) until stopped, which comes before its release.
    pub(crate) fn renewing(self: &Arc<Self>, ctx: &Ctx, lease: PassLease) -> Repeating {
        let (leases, ctx, every) = (self.clone(), ctx.without_cancel(), self.renew_every);
        let context = self.context.clone();
        let renew = move || {
            let (leases, ctx) = (leases.clone(), ctx.clone());
            async move { leases.renew(&ctx, lease).await }
        };
        let panicked = move |error: &_| context.log_unrecorded("lease_renewal", error, LogKeys::default());
        Repeating::start(move || every, renew, panicked)
    }

    /// Whether the pass holds the reads lease, renewed first when less than half its time is left.
    pub(crate) async fn keep_reads(&self, ctx: &Ctx) -> bool {
        let expires_at = self.held()[PassLease::Reads as usize].as_ref().map(|lease| lease.expires_at);
        if expires_at.is_some_and(|at| at - self.context.now() < LEASE_MS / 2) {
            self.renew(ctx, PassLease::Reads).await;
        }
        self.holds(PassLease::Reads)
    }

    pub(crate) async fn release(&self, ctx: &Ctx, lease: PassLease) {
        let held = self.held()[lease as usize].take();
        if let Some(lease) = held {
            let _ = self.store.release_lease(ctx, &lease).await;
        }
    }
}
