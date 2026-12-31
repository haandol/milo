//! The runner as the features use it.

use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use base::Result;
use cruntime::{RuntimeCheckResult, RuntimeDiscard, RuntimeReviewResult};
use ctx::Ctx;
use jsjson::Object;
use ports::{
    CheckedReadiness, CollectedRounds, Lifecycle, Observation, Recovery, Runner, ToolReadiness, WorkResult,
    WorkspaceOwner, contract_check, contract_discard_hook, contract_review, contract_work,
};

/// A runner that is sent only what the runtime contract defines of each input.
pub struct ContractRunner(pub Arc<dyn Runner>);

#[async_trait]
impl Runner for ContractRunner {
    async fn readiness(&self, ctx: &Ctx) -> Result<ToolReadiness> {
        self.0.readiness(ctx).await
    }

    async fn perform(&self, ctx: &Ctx, input: Object, lifecycle: &Lifecycle) -> Result<WorkResult> {
        self.0.perform(ctx, contract_work(input), lifecycle).await
    }

    async fn assess(&self, ctx: &Ctx, input: Object, lifecycle: &Lifecycle) -> Result<RuntimeReviewResult> {
        self.0.assess(ctx, contract_review(input), lifecycle).await
    }

    async fn check(&self, ctx: &Ctx, input: Object, lifecycle: &Lifecycle) -> Result<RuntimeCheckResult> {
        self.0.check(ctx, contract_check(input), lifecycle).await
    }

    async fn recover(&self, ctx: &Ctx, followed: &HashSet<String>, collected: CollectedRounds) -> Result<Recovery> {
        self.0.recover(ctx, followed, collected).await
    }

    async fn sweep(
        &self,
        ctx: &Ctx,
        followed: &HashSet<String>,
        older_than_ms: i64,
        collected: CollectedRounds,
    ) -> Result<()> {
        self.0.sweep(ctx, followed, older_than_ms, collected).await
    }

    async fn observe(&self, ctx: &Ctx, run_id: &str, collected: CollectedRounds) -> Result<Observation> {
        self.0.observe(ctx, run_id, collected).await
    }

    async fn cancel(&self, ctx: &Ctx, work_id: &str, collected: CollectedRounds) -> Result<bool> {
        self.0.cancel(ctx, work_id, collected).await
    }

    async fn recorded_readiness(&self, ctx: &Ctx) -> Result<Option<CheckedReadiness>> {
        self.0.recorded_readiness(ctx).await
    }

    async fn discard_workspace(
        &self,
        ctx: &Ctx,
        owner: &WorkspaceOwner,
        hook: Option<Object>,
    ) -> Result<RuntimeDiscard> {
        self.0.discard_workspace(ctx, owner, hook.map(contract_discard_hook)).await
    }
}
