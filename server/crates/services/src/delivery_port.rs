//! Delivery as the factory loop's improvements and the factory definitions call it.

use std::sync::Arc;

use async_trait::async_trait;
use base::Result;
use cstore::Operation;
use ctx::Ctx;
use delivery::Delivery;
use loop_evolutions::ImprovementDelivery;
use platform::Context;
use profile::PullRefresher;

/// Delivery under the actor with the id, whose current enablement is read. Its callers read the pull request it recorded
/// from the store.
pub(crate) struct DeliveryPort {
    pub(crate) context: Arc<Context>,
    pub(crate) delivery: Arc<Delivery>,
}

#[async_trait]
impl ImprovementDelivery for DeliveryPort {
    async fn publish_improvement(&self, ctx: &Ctx, actor_id: &str, project_id: &str, run_id: &str) -> Result<()> {
        let actor = self.context.user(ctx, actor_id).await?;
        self.delivery.publish_improvement(ctx, &actor, project_id, run_id).await.map(drop)
    }

    async fn ends_with_batch(&self, ctx: &Ctx, publication: &Operation) -> Result<bool> {
        self.delivery.ends_with_batch(ctx, publication).await
    }
}

#[async_trait]
impl PullRefresher for DeliveryPort {
    async fn refresh(&self, ctx: &Ctx, actor_id: &str, project_id: &str, pull_id: &str) -> Result<()> {
        let actor = self.context.user(ctx, actor_id).await?;
        self.delivery.refresh(ctx, &actor, project_id, pull_id).await.map(drop)
    }
}
