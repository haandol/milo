//! The delivery of improvements as the recorded calls met it.

use async_trait::async_trait;
use base::Result;
use cstore::Operation;
use ctx::Ctx;
use jsjson::obj;
use loop_evolutions::ImprovementDelivery;
use store::Kind;

use crate::runs::RecordedHooks;

#[async_trait]
impl ImprovementDelivery for RecordedHooks {
    async fn publish_improvement(&self, ctx: &Ctx, actor_id: &str, project_id: &str, run_id: &str) -> Result<()> {
        let args = obj! { "actor" => actor_id, "projectId" => project_id, "runId" => run_id };
        self.answer(ctx, "delivery.publishImprovement", args).await?;
        Ok(())
    }

    async fn ends_with_batch(&self, ctx: &Ctx, publication: &Operation) -> Result<bool> {
        let receipt = self.store.require(ctx, Kind::Operations, &publication.id).await?;
        let answer = self.answer(ctx, "delivery.endsWithBatch", obj! { "receipt" => receipt }).await?;
        Ok(answer.as_bool().expect("whether the publication ends with the batch"))
    }
}
