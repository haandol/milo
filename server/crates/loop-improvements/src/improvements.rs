//! The improvement batches and what every step of theirs shares.

use std::sync::Arc;

use async_trait::async_trait;
use base::Result;
use cstore::{Benchmark, Evolution, EvolutionStatus, Pull, Run, RunImprovement, RunStatus};
use ctx::Ctx;
use factory_loop_domain::improvement_of;
use jsjson::{Object, Value, obj};
use loop_evolutions::{Benchmarks, ComparisonObserver, Evolutions, ImprovementDelivery};
use loop_records::{Runs, pull_standings};
use platform::Context;
use records::{Entry, put, required, stored};
use store::atomic;

/// The improvement requests of the factory loop, one batch of improvement points each.
///
/// The execution-method proposals of a finished pattern review, one point per recurring cause, become one change run. It
/// works all points in one workspace as the product loop's work does, by plan, build and evaluation, where the evaluation
/// is the benchmark comparison of the definition it built. Once that decided, the run is presented as one commit of one
/// pull request. An improvement changes only the factory definition's template, checks and hooks, the harness instructions
/// and the mechanical checks that a registered check runs. A request that nothing can present or decide any more ends with
/// its reason.
///
/// Whoever connects the services makes it the observer of the comparisons (see [`Benchmarks::observe`]).
pub struct Improvements {
    pub(crate) context: Arc<Context>,
    pub(crate) evolutions: Arc<Evolutions>,
    pub(crate) benchmarks: Arc<Benchmarks>,
    pub(crate) delivery: Arc<dyn ImprovementDelivery>,
    pub(crate) runs: Arc<dyn Runs>,
}

impl Improvements {
    pub fn new(
        context: Arc<Context>,
        evolutions: Arc<Evolutions>,
        benchmarks: Arc<Benchmarks>,
        delivery: Arc<dyn ImprovementDelivery>,
        runs: Arc<dyn Runs>,
    ) -> Improvements {
        Improvements { context, evolutions, benchmarks, delivery, runs }
    }

    /// Changes the batch's improvement on the latest revision of its run.
    pub(crate) async fn change_improvement(
        &self,
        ctx: &Ctx,
        run_id: &str,
        change: impl Fn(&mut Object) + Send + Sync,
    ) -> Result<()> {
        let store = &*self.context.store;
        let change = &change;
        let changed = atomic(store, ctx, |ctx| async move {
            let latest = required::<Run>(&ctx, store, run_id).await?;
            let mut improvement = latest.object().object("improvement").cloned().unwrap_or_default();
            change(&mut improvement);
            let record = latest.object().clone().with("improvement", improvement);
            put::<Run>(&ctx, store, record, latest.value.revision).await?;
            Ok(())
        });
        changed.await
    }

    /// Ends a bundle that still waits for activation with Milo's reason, so that its batch is no longer open.
    pub(crate) async fn end_bundle(
        &self,
        ctx: &Ctx,
        project_id: &str,
        evolution_id: &str,
        reason: &str,
    ) -> Result<()> {
        let context = &*self.context;
        let store = &*context.store;
        let ended = atomic(store, ctx, |ctx| async move {
            let ctx = &ctx;
            let bundle = stored::<Evolution>(ctx, store, evolution_id).await?;
            let Some(bundle) = bundle.filter(|bundle| bundle.value.status == EvolutionStatus::Proposed) else {
                return Ok(());
            };
            let now = context.now();
            let record = bundle
                .object()
                .clone()
                .with("status", EvolutionStatus::Rejected.as_str())
                .with("rejection", obj! { "actorId" => Value::Null, "reason" => reason, "at" => now })
                .with("updatedAt", now);
            put::<Evolution>(ctx, store, record, bundle.value.revision).await?;
            store.audit(ctx, project_id, "system", "evolution.closed", &bundle.value.id, now)
        });
        ended.await
    }

    /// The bundle of the request's decided evaluation that still waits for a decision, the only kind that is compared again.
    /// None while the request works, once it ended, or without such a bundle.
    pub(crate) async fn waiting_bundle(&self, ctx: &Ctx, run: &Run) -> Result<Option<Entry<Evolution>>> {
        let improvement = improvement_of(run).filter(|batch| is_decided(run) && batch.ended.is_none());
        let Some(id) = improvement.and_then(bundle_id) else { return Ok(None) };
        let bundle = required::<Evolution>(ctx, &*self.context.store, id).await?;
        Ok(Some(bundle).filter(|bundle| bundle.value.status == EvolutionStatus::Proposed))
    }

    /// Where the pull request recorded for the run itself stands (see [`pull_standings`]); None without one.
    pub(crate) async fn pull_of(&self, ctx: &Ctx, run: &Run) -> Result<Option<Pull>> {
        let pulls = pull_standings(ctx, &*self.context.store, &run.project_id).await?;
        Ok(pulls.into_iter().find(|pull| pull.run_id == run.id))
    }
}

#[async_trait]
impl ComparisonObserver for Improvements {
    async fn comparison_ended(&self, ctx: &Ctx, benchmark: &Benchmark) -> Result<()> {
        self.compared(ctx, benchmark).await
    }
}

/// Whether the request's work ended with an outcome, passed or not.
pub(crate) fn is_decided(run: &Run) -> bool {
    matches!(run.status, RunStatus::Completed | RunStatus::Failed)
}

/// The bundle the batch names; None before its first comparison.
pub(crate) fn bundle_id(improvement: &RunImprovement) -> Option<&str> {
    improvement.evolution_id.as_deref().filter(|id| !id.is_empty())
}

/// The comparison the batch names; None before its first one.
pub(crate) fn comparison_id(improvement: &RunImprovement) -> Option<&str> {
    improvement.benchmark_id.as_deref().filter(|id| !id.is_empty())
}
