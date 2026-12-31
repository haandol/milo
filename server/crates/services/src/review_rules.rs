//! The review feature's rules as the factory loop's evolutions call them.

use std::sync::Arc;

use async_trait::async_trait;
use base::Result;
use cstore::{EvolutionTarget, Project, Review};
use ctx::Ctx;
use jsjson::{Object, Raw};
use loop_evolutions::ReviewRules;
use platform::Context;

pub(crate) struct Reviewing(pub(crate) Arc<Context>);

#[async_trait]
impl ReviewRules for Reviewing {
    fn evidence_digest(&self, evidence: &Object) -> String {
        review::review_evidence_digest(evidence)
    }

    async fn exact_target(&self, ctx: &Ctx, project_id: &str, target: &EvolutionTarget) -> Result<Raw> {
        review::exact_target(ctx, &self.0, project_id, target).await
    }

    async fn review_owner(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        request_id: Option<&str>,
    ) -> Result<Project> {
        review::review_owner(ctx, &self.0, actor_id, project_id, request_id).await
    }

    async fn ensure_review_admission(&self, ctx: &Ctx, actor_id: &str, review: &Review) -> Result<()> {
        review::ensure_review_admission(ctx, &self.0, actor_id, review).await
    }
}
