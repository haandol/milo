//! Named leases of the controllers.

use base::Result;
use ctx::Ctx;
use domain::{Code, ensure};
use serde::{Deserialize, Serialize};
use table::name::{EXPIRES_AT, GENERATION, OWNER};
use table::{Item, Key, number, text};

use crate::transaction::Unguarded;
use crate::{Store, atomic};

/// A named lease that one owner holds until `expires_at` (milliseconds). Each acquisition takes the next generation,
/// which fences writes of an earlier holder; a local copy cannot repair lost ownership.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Lease {
    pub name: String,
    pub owner: String,
    pub generation: i64,
    pub expires_at: i64,
}

impl Lease {
    /// Whether the lease is still the one its holder took.
    fn is_held_by(&self, holder: &Lease) -> bool {
        self.owner == holder.owner && self.generation == holder.generation
    }
}

/// The transactions of leases run without the guards, which depend on the leases.
impl Store {
    /// Takes the lease for the owner until `now` + `duration`, in milliseconds; None when another owner holds it
    /// unexpired. Every acquisition, even by the same owner, takes the next generation.
    pub async fn acquire_lease(
        &self,
        ctx: &Ctx,
        name: &str,
        owner: &str,
        now: i64,
        duration: i64,
    ) -> Result<Option<Lease>> {
        atomic(&Unguarded(self), ctx, |ctx| async move {
            let held = self.lease(&ctx, name).await?;
            if held.as_ref().is_some_and(|held| held.expires_at > now && held.owner != owner) {
                return Ok(None);
            }
            let generation = held.map_or(0, |held| held.generation) + 1;
            let lease = Lease { name: name.into(), owner: owner.into(), generation, expires_at: now + duration };
            self.put_lease(&ctx, &lease)?;
            Ok(Some(lease))
        })
        .await
    }

    /// Extends a lease its holder still holds unexpired at `now` to `now` + `duration`; None when it lost it.
    pub async fn renew_lease(&self, ctx: &Ctx, lease: &Lease, now: i64, duration: i64) -> Result<Option<Lease>> {
        atomic(&Unguarded(self), ctx, |ctx| async move {
            if !self.holds(&ctx, lease, now).await? {
                return Ok(None);
            }
            let renewed = Lease { expires_at: now + duration, ..lease.clone() };
            self.put_lease(&ctx, &renewed)?;
            Ok(Some(renewed))
        })
        .await
    }

    /// Ends the holder's lease, keeping its generation so a later holder's is never the same.
    pub async fn release_lease(&self, ctx: &Ctx, lease: &Lease) -> Result<()> {
        atomic(&Unguarded(self), ctx, |ctx| async move {
            match self.lease(&ctx, &lease.name).await? {
                Some(held) if held.is_held_by(lease) => self.put_lease(&ctx, &Lease { expires_at: 0, ..held }),
                _ => Ok(()),
            }
        })
        .await
    }

    /// Not ready unless the holder still holds the lease unexpired at `now`.
    pub async fn assert_lease(&self, ctx: &Ctx, lease: &Lease, now: i64) -> Result<()> {
        ensure(self.holds(ctx, lease, now).await?, Code::NotReady)
    }

    async fn holds(&self, ctx: &Ctx, lease: &Lease, now: i64) -> Result<bool> {
        let held = self.lease(ctx, &lease.name).await?;
        Ok(held.is_some_and(|held| held.is_held_by(lease) && held.expires_at > now))
    }

    /// Reads the lease; None when nobody ever held it.
    async fn lease(&self, ctx: &Ctx, name: &str) -> Result<Option<Lease>> {
        let stored = self.item(ctx, &Key::lease(name)).await?;
        Ok(stored.map(|stored| Lease {
            name: name.to_owned(),
            owner: stored.text(OWNER).to_owned(),
            generation: stored.number(GENERATION),
            expires_at: stored.number(EXPIRES_AT),
        }))
    }

    fn put_lease(&self, ctx: &Ctx, lease: &Lease) -> Result<()> {
        let attributes = Item::from([
            (OWNER, text(&*lease.owner)),
            (GENERATION, number(lease.generation)),
            (EXPIRES_AT, number(lease.expires_at)),
        ]);
        self.put_item(ctx, Key::lease(&lease.name), attributes)
    }
}
