//! The claim a comparison takes on its batch while it starts, so that the batch is not ended meanwhile.

use base::Result;
use cstore::{Run, RunImprovement};
use ctx::Ctx;
use factory_loop_domain::{comparison_claimed, improvement_of};
use jsjson::obj;
use records::{Entry, listed, put, required};
use store::atomic;

use crate::Improvements;

/// A comparison's claim on its batch.
pub(crate) struct Claim {
    pub(crate) id: String,
    /// Since when.
    pub(crate) at: f64,
    /// The batch as the claim recorded it.
    pub(crate) run: Entry<Run>,
}

impl Improvements {
    /// Claims the batch for a comparison that is starting, in one transaction that sees it not ended; None when the batch
    /// ended first.
    ///
    /// While a claim lives, an administrator's end is refused. A later attempt takes the claim over, live or outlived.
    pub(crate) async fn claim_comparison(&self, ctx: &Ctx, run_id: &str) -> Result<Option<Claim>> {
        let store = &*self.context.store;
        let id = &self.evolutions.new_id()?;
        let claimed = atomic(store, ctx, |ctx| async move {
            let ctx = &ctx;
            let latest = required::<Run>(ctx, store, run_id).await?;
            if latest.value.improvement.as_ref().is_none_or(|batch| batch.ended.is_some()) {
                return Ok(None);
            }
            let at = self.context.now() as f64;
            let mut record = latest.object().clone();
            if let Some(improvement) = record.object_mut("improvement") {
                improvement.set("comparing", obj! { "id" => id, "at" => at });
            }
            let run = put::<Run>(ctx, store, record, latest.value.revision).await?;
            Ok(Some(Claim { id: id.clone(), at, run }))
        });
        claimed.await
    }

    /// Lets the claim go while the batch still holds it; a claim that was taken over stays.
    pub(crate) async fn release_comparison(&self, ctx: &Ctx, run_id: &str, claim_id: &str) -> Result<()> {
        self.release_claim(ctx, run_id, |batch| holds_claim(batch, claim_id)).await
    }

    /// Lets go of every comparison claim on the project's batches that outlived its lifetime (see
    /// [`COMPARISON_CLAIM_MS`](factory_loop_domain::COMPARISON_CLAIM_MS)): the attempt that made it can record nothing any
    /// more. A live claim, or one that was replaced meanwhile, stays, and nothing else is ended or recorded.
    pub(crate) async fn release_outlived_claims(&self, ctx: &Ctx, project_id: &str) -> Result<()> {
        let is_outlived = |batch: &RunImprovement| !comparison_claimed(batch, self.context.now() as f64);
        for run in listed::<Run>(ctx, &*self.context.store, Some(project_id)).await? {
            let Some(improvement) = improvement_of(&run.value) else { continue };
            let Some(claim) = improvement.comparing.as_ref().filter(|_| is_outlived(improvement)) else { continue };
            let is_released = |batch: &RunImprovement| holds_claim(batch, &claim.id) && is_outlived(batch);
            self.release_claim(ctx, &run.value.id, is_released).await?;
        }
        Ok(())
    }

    /// Lets the batch's claim go when the latest state of the batch says so.
    async fn release_claim(
        &self,
        ctx: &Ctx,
        run_id: &str,
        is_released: impl Fn(&RunImprovement) -> bool + Send + Sync,
    ) -> Result<()> {
        let store = &*self.context.store;
        let is_released = &is_released;
        let released = atomic(store, ctx, |ctx| async move {
            let latest = required::<Run>(&ctx, store, run_id).await?.value;
            if !latest.improvement.as_ref().is_some_and(is_released) {
                return Ok(());
            }
            self.change_improvement(&ctx, run_id, |improvement| {
                improvement.delete("comparing");
            })
            .await
        });
        released.await
    }
}

/// Whether the batch holds this very claim.
pub(crate) fn holds_claim(improvement: &RunImprovement, claim_id: &str) -> bool {
    improvement.comparing.as_ref().is_some_and(|claim| claim.id == claim_id)
}
