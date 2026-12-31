//! What the factory loop asks of the runs feature.

use async_trait::async_trait;
use base::Result;
use cstore::{Run, TaskKind};
use ctx::Ctx;
use records::Entry;

pub use work_domain::runs::ReviewWork;

/// The part of the runs feature that the evolutions and the improvement batches call. Each call opens its own
/// transactions, never inside one of theirs, and answers the run as stored.
#[async_trait]
pub trait Runs: Send + Sync {
    /// Queues work of the kind for the request, None for work of no request, under the actor's current authority, or
    /// answers the work already queued for it.
    async fn enqueue(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        kind: TaskKind,
        request_id: Option<&str>,
        review: ReviewWork,
    ) -> Result<Entry<Run>>;

    /// Stops the run at the revision the actor saw.
    async fn cancel(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        run_id: &str,
        revision: f64,
    ) -> Result<Entry<Run>>;
}
