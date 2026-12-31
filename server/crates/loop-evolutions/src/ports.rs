//! What the evolutions and the improvement batches ask of features that build on this one.

use std::sync::Arc;

use async_trait::async_trait;
use base::Result;
use cstore::{EvolutionTarget, Operation, Project, Review};
use ctx::Ctx;
use jsjson::{Object, Raw};
use loop_records::Runs;
use profile::ReconfirmMeaning;
use requests::Approvals;

use crate::Benchmarks;

/// The review feature's rules that the evolutions follow.
#[async_trait]
pub trait ReviewRules: Send + Sync {
    /// The digest a review's evidence is compared by, given the evidence as stored.
    fn evidence_digest(&self, evidence: &Object) -> String;

    /// The record a bundle target names, as stored: one of the project (`not_found`) at exactly the target's revision and
    /// digest (`conflict`).
    async fn exact_target(&self, ctx: &Ctx, project_id: &str, target: &EvolutionTarget) -> Result<Raw>;

    /// The project of a review the actor owns the work of: the review of a request belongs to who owns that request's work,
    /// any other to the project's administrators.
    async fn review_owner(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        request_id: Option<&str>,
    ) -> Result<Project>;

    /// Refuses a review before any source read or model dispatch.
    async fn ensure_review_admission(&self, ctx: &Ctx, actor_id: &str, review: &Review) -> Result<()>;
}

/// The part of the delivery feature that the improvement batches call.
#[async_trait]
pub trait ImprovementDelivery: Send + Sync {
    /// Presents the decided improvement batch as its one pull request.
    async fn publish_improvement(&self, ctx: &Ctx, actor_id: &str, project_id: &str, run_id: &str) -> Result<()>;

    /// Whether a publication of the batch whose outcome is unclear may end with the batch, as a read right before the end
    /// shows it.
    async fn ends_with_batch(&self, ctx: &Ctx, publication: &Operation) -> Result<bool>;
}

/// Makes the UUIDs of the records and claims that the evolutions and the improvement batches create:
/// [`platform::random_uuid`] in a server.
pub type NewId = Arc<dyn Fn() -> Result<String> + Send + Sync>;

/// What the evolutions work with besides the context.
pub struct EvolutionPorts {
    pub runs: Arc<dyn Runs>,
    pub benchmarks: Arc<Benchmarks>,
    pub review: Arc<dyn ReviewRules>,
    pub approvals: Arc<dyn Approvals>,
    pub reconfirm_meaning: ReconfirmMeaning,
    pub new_id: NewId,
}
