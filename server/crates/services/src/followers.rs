//! What follows what becomes of runs, deliveries and validations in the other features.

use std::sync::Arc;

use async_trait::async_trait;
use automation::{Automation, PolicyRef, ValidationObserver};
use base::Result;
use cstore::{Pull, Run, User};
use ctx::Ctx;
use delivery::{Delivery, DeliveryObserver};
use loop_evolutions::Benchmarks;
use loop_improvements::Improvements;
use loop_records::EvaluationCases;
use observability::{FactoryTelemetry, RunStop};
use platform::Context;
use ports::ModelCallRound;
use records::Entry;
use runs::{ExecutionEnd, RunFollower};
use tickets::TicketReconciliation;

/// Passes what the runs, the deliveries and the validations tell on to the features that act on it.
pub struct Followers {
    pub(crate) context: Arc<Context>,
    pub(crate) delivery: Arc<Delivery>,
    pub(crate) automation: Arc<Automation>,
    pub(crate) improvements: Arc<Improvements>,
    pub(crate) benchmarks: Arc<Benchmarks>,
    pub(crate) evaluation_cases: Arc<EvaluationCases>,
    pub(crate) telemetry: Arc<FactoryTelemetry>,
    pub(crate) ticket_reconciliation: Arc<TicketReconciliation>,
}

#[async_trait]
impl RunFollower for Followers {
    async fn change_ended(&self, ctx: &Ctx, run: &Run) -> Result<()> {
        // An improvement request is presented as its own pull request once its build or evaluation ended it.
        if run.improvement.is_some() {
            return self.improvements.presented(ctx, &run.id).await;
        }
        let actor = self.context.user(ctx, &run.actor_id).await?;
        self.delivery.publish_run(ctx, &actor, &run.project_id, &run.id).await.map(drop)
    }

    async fn benchmark_ended(&self, ctx: &Ctx, run: &Run) -> Result<()> {
        self.benchmarks.record(ctx, run).await?;
        self.benchmarks.advance(ctx, Some(&run.project_id)).await
    }

    async fn pull_task_ended(&self, ctx: &Ctx, run: &Run) -> Result<()> {
        self.automation.after_pull_task(ctx, run).await
    }

    async fn evaluate_improvement(&self, ctx: &Ctx, run_id: &str) -> Result<()> {
        self.improvements.evaluate(ctx, run_id).await
    }

    async fn before_retry(&self, ctx: &Ctx, run: &Run) -> Result<bool> {
        Ok(self.ticket_reconciliation.before_start(ctx, &[run]).await?.is_empty())
    }

    fn execution_ended(&self, run: &Run, end: ExecutionEnd) {
        let ExecutionEnd { started, earlier_rounds, ended, first_end } = end;
        let earlier_rounds = earlier_rounds as usize;
        self.telemetry.run_stopped(run, RunStop { started, earlier_rounds, ended, first_end });
    }

    async fn round_recorded(&self, ctx: &Ctx, run: &Run, round: ModelCallRound) -> Result<()> {
        self.telemetry.round_recorded(ctx, run, &round).await;
        Ok(())
    }

    async fn review_collected(&self, ctx: &Ctx, round: ModelCallRound) -> Result<()> {
        self.automation.trace_collected_review(ctx, &round).await;
        Ok(())
    }
}

#[async_trait]
impl DeliveryObserver for Followers {
    async fn release_tier_label(&self, ctx: &Ctx, actor: &User, pull: &Entry<Pull>) -> Result<()> {
        self.automation.release_tier_label(ctx, actor, &pull.value).await
    }

    async fn merged(&self, ctx: &Ctx, pull: &Entry<Pull>, is_first: bool) -> Result<()> {
        // The merge is counted once, when it is first recorded; keeping its cases is idempotent and may repeat.
        if is_first {
            self.telemetry.merged(&pull.value);
        }
        // Who merged, and whether the tier's approvals were met, is recorded once and never blocks what follows.
        let _ = self.automation.record_merge(ctx, &pull.value.id).await;
        self.evaluation_cases.preserve(ctx, &pull.value).await.map(drop)
    }

    /// A run that waited for its publication ends with the write recording it; no execution stopped there.
    fn run_ended(&self, run: &Entry<Run>) {
        self.telemetry.run_stopped(&run.value, RunStop::settled(&run.value));
    }

    fn flaky_ci_added(&self, pull: &Entry<Pull>, added: usize) {
        self.telemetry.flaky_ci(&pull.value, added);
    }
}

#[async_trait]
impl ValidationObserver for Followers {
    async fn validation_round(
        &self,
        ctx: &Ctx,
        policy: &PolicyRef,
        example_ids: &[String],
        round: &ModelCallRound,
    ) -> Result<()> {
        let PolicyRef { id, project_id, revision } = policy;
        self.telemetry.validation_round(ctx, project_id, id, *revision, example_ids, round).await;
        Ok(())
    }
}
