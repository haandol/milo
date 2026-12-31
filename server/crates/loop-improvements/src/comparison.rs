//! The comparison of the definition that a batch's pull request holds.

use base::Result;
use cstore::{Benchmark, Evolution, Pull, Review, Run};
use ctx::Ctx;
use domain::{Code, ensure};
use factory_loop_domain::{COMPARISON_CLAIM_MS, COMPARISON_READ_MS, improvement_of};
use jsjson::{Object, Value, arr, obj};
use loop_evolutions::StartOptions;
use records::{Entry, listed, required};
use store::atomic;

use crate::Improvements;
use crate::claims::{Claim, holds_claim};
use crate::improvements::{bundle_id, comparison_id};

const COMPARISON_PENDING_REASON: &str = "정의 비교가 끝나지 않았습니다.";
const REPLACED_REASON: &str = "다른 정의로 다시 비교해 이 묶음을 대신합니다.";

impl Improvements {
    /// Compares the definition the batch's pull request holds now, its head while open or the default branch once merged, and
    /// answers the comparison. The definition's `MILO.md` yields the candidate; without one the candidate keeps the active
    /// profile's settings.
    ///
    /// None means that nothing started: the batch ended first, or its comparison already compared this very `MILO.md`,
    /// whatever commit holds it and whichever profile is active now. The bundle of a different definition replaces the
    /// batch's earlier one, which ends with that reason.
    ///
    /// The comparison and an administrator's end exclude each other. The comparison first claims the batch in one transaction
    /// that sees it not ended. It then records the bundle, its link to the batch and the comparison together in one
    /// transaction that sees the batch still not ended and still claimed by it. A read that took longer than
    /// [`COMPARISON_READ_MS`] records nothing (None), and a record that would end past the claim's lifetime is undone
    /// (`not_ready`). The claim is let go however the attempt ends.
    pub(crate) async fn compare_definition(
        &self,
        ctx: &Ctx,
        administrator_id: &str,
        run_id: &str,
        pull: &Pull,
    ) -> Result<Option<Entry<Benchmark>>> {
        let Some(claim) = self.claim_comparison(ctx, run_id).await? else { return Ok(None) };
        let compared = self.compare_claimed(ctx, administrator_id, &claim, pull).await;
        self.release_comparison(ctx, run_id, &claim.id).await?;
        compared
    }

    async fn compare_claimed(
        &self,
        ctx: &Ctx,
        administrator_id: &str,
        claim: &Claim,
        pull: &Pull,
    ) -> Result<Option<Entry<Benchmark>>> {
        let run = &claim.run.value;
        let held = self.held_definition(ctx, administrator_id, run, pull).await?;
        if !self.is_new_definition(ctx, run, held.file.as_ref()).await? {
            return Ok(None);
        }
        let candidate = &self.held_candidate(ctx, &held).await?;
        let store = &*self.context.store;
        let recorded = atomic(store, ctx, |ctx| async move {
            let ctx = &ctx;
            let latest = required::<Run>(ctx, store, &run.id).await?;
            // It ended first, or the claim was taken over or let go.
            let is_claimed = latest
                .value
                .improvement
                .as_ref()
                .is_some_and(|batch| batch.ended.is_none() && holds_claim(batch, &claim.id));
            let age = || self.context.now() as f64 - claim.at;
            if !is_claimed || age() >= COMPARISON_READ_MS as f64 {
                return Ok(None);
            }
            let benchmark = self.record_comparison(ctx, administrator_id, &latest.value, candidate).await?;
            // Past the claim's lifetime an end may take the claim as no one's, so the record is undone.
            ensure(age() < COMPARISON_CLAIM_MS as f64, Code::NotReady)?;
            Ok(Some(benchmark))
        });
        recorded.await
    }

    /// Records, in the comparison's transaction, the bundle of the candidate for the batch, its link to the batch and its
    /// comparison, and lets the claim go. Answers the comparison: the batch's own when the bundle is the one it already
    /// compared.
    async fn record_comparison(
        &self,
        ctx: &Ctx,
        administrator_id: &str,
        run: &Run,
        candidate: &Object,
    ) -> Result<Entry<Benchmark>> {
        let store = &*self.context.store;
        let project_id = run.project_id.as_str();
        let improvement = improvement_of(run).ok_or(Code::NotFound)?;
        let review = required::<Review>(ctx, store, &improvement.review_id).await?.value;
        let bundle = self.prepare_bundle(ctx, administrator_id, project_id, &review, candidate).await?.value.id;
        let previous = bundle_id(improvement);
        if let Some(compared) = comparison_id(improvement).filter(|_| previous == Some(&bundle)) {
            self.change_improvement(ctx, &run.id, |improvement| {
                improvement.delete("comparing");
            })
            .await?;
            return required(ctx, store, compared).await;
        }
        if let Some(previous) = previous.filter(|previous| *previous != bundle) {
            self.end_bundle(ctx, project_id, previous, REPLACED_REASON).await?;
        }
        // The batch names its bundle first: only a batch's bundle may start a comparison.
        self.change_improvement(ctx, &run.id, |improvement| {
            improvement.delete("benchmarkId");
            improvement.set("evolutionId", &bundle).set("draftReason", COMPARISON_PENDING_REASON);
        })
        .await?;
        // The cases are the grouped requests' fixed probes and the kept cases that were fixed when the batch started, and the
        // allowance is the batch's: the comparison takes both from the batch itself.
        let options = StartOptions::default();
        let benchmark = self.benchmarks.start(ctx, administrator_id, project_id, &bundle, options).await?;
        self.change_improvement(ctx, &run.id, |improvement| {
            improvement.delete("comparing");
            improvement.set("benchmarkId", &benchmark.value.id);
        })
        .await?;
        Ok(benchmark)
    }

    /// Prepares the bundle of the candidate for all of the pattern review's proposals.
    pub(crate) async fn prepare_bundle(
        &self,
        ctx: &Ctx,
        administrator_id: &str,
        project_id: &str,
        review: &Review,
        candidate: &Object,
    ) -> Result<Entry<Evolution>> {
        let proposals = review.assessment.iter().flat_map(|assessment| &assessment.proposals);
        let preparation = obj! {
            "revision" => review.revision,
            "targets" => arr![],
            "proposalIds" => proposals.map(|proposal| &proposal.id).collect::<Value>(),
            "profile" => candidate,
        };
        self.evolutions.prepare_batch(ctx, administrator_id, project_id, &review.id, &preparation.into()).await
    }

    /// The active time that the replays of the request's comparisons spent, which its allowance includes.
    pub(crate) async fn comparison_spend(&self, ctx: &Ctx, run: &Run) -> Result<f64> {
        let comparisons = run.improvement.as_ref().and_then(|batch| batch.comparison_ids.as_deref());
        let Some(comparisons) = comparisons.filter(|ids| !ids.is_empty()) else { return Ok(0.0) };
        let runs = listed::<Run>(ctx, &*self.context.store, Some(&run.project_id)).await?;
        let replays = runs
            .iter()
            .map(|run| &run.value)
            .filter(|run| run.benchmark.as_ref().is_some_and(|benchmark| comparisons.contains(&benchmark.id)));
        Ok(replays.map(|replay| replay.active_ms).sum())
    }
}
