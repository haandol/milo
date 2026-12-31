//! The rules of other features the request rules ask. They are ports because those features build on this one.

use async_trait::async_trait;
use base::Result;
use cstore::{FrozenDecision, WorkRequest};
use ctx::Ctx;
use records::Entry;

/// The tickets feature's rules of ticket reviews.
#[async_trait]
pub trait TicketReviews: Send + Sync {
    /// Whether Milo reviews the request's ticket content: a request a ticket connection took in, not one Milo created,
    /// from a tracker that holds tickets.
    fn needs_ticket_review(&self, request: &WorkRequest) -> bool;

    /// Whether the request is a ticket request whose content has a passed review that no person withdrew.
    async fn passed_ticket_review(&self, ctx: &Ctx, request: &WorkRequest) -> Result<bool>;
}

/// The projects feature's rules of decision approvals. Every call runs in the caller's transaction.
#[async_trait]
pub trait Approvals: Send + Sync {
    /// Freezes the approved decisions with the ids and every prerequisite they rest on, ordered by id. It fails for a
    /// decision that is not approved, or whose scope, approved prerequisites or (with `require_adoptions`) adoptions no
    /// longer hold.
    async fn approved_decisions(
        &self,
        ctx: &Ctx,
        project_id: &str,
        ids: &[String],
        require_adoptions: bool,
    ) -> Result<Vec<FrozenDecision>>;

    /// Refuses prerequisites that would make the decision depend on itself (`invalid_input`) or that name a decision of
    /// another project (`not_found`).
    async fn assert_acyclic_decision(
        &self,
        ctx: &Ctx,
        project_id: &str,
        id: &str,
        prerequisites: &[String],
    ) -> Result<()>;

    /// Returns the decisions that depend on the decision, transitively, to review, sends their requests back to
    /// decision and fences their work, but that of the run which produced the change (None when no run did).
    async fn invalidate_dependents(
        &self,
        ctx: &Ctx,
        project_id: &str,
        id: &str,
        producing_run_id: Option<&str>,
    ) -> Result<()>;

    /// Whether the request's decisions are approved, still hold and cover its analysed scope.
    async fn request_decisions_ready(&self, ctx: &Ctx, request: &Entry<WorkRequest>) -> Result<bool>;
}
