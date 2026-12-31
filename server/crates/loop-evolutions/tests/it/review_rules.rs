//! What the review, request, ticket and project features give the evolutions, composed as a server composes it.

use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use base::Result;
use cstore::{EvolutionTarget, Project, Review};
use ctx::Ctx;
use futures::FutureExt;
use jsjson::{Object, Raw};
use loop_evolutions::{Benchmarks, EvolutionPorts, NewId, ReviewRules};
use loop_records::Runs;
use platform::{Context, Dependencies};
use profile::ReconfirmMeaning;
use projects::DecisionApprovals;
use requests::{relevant_decision_basis, require_meaning_reconfirmation};

/// The review feature's rules over the context.
struct Reviewing(Arc<Context>);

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

/// The ports of the evolutions with this runs service. They draw `ids` first, because digests contain them, and random
/// ones after them.
pub fn evolution_ports(context: &Arc<Context>, runs: Arc<dyn Runs>, ids: Vec<String>) -> EvolutionPorts {
    let approvals = Arc::new(DecisionApprovals::new(context.clone()));
    EvolutionPorts {
        runs,
        benchmarks: Arc::new(Benchmarks::new(context.clone())),
        review: Arc::new(Reviewing(context.clone())),
        approvals: approvals.clone(),
        reconfirm_meaning: reconfirmation(context.clone(), approvals),
        new_id: drawing(ids),
    }
}

pub fn with_decision_basis(dependencies: Dependencies) -> Dependencies {
    Dependencies { decision_basis: Some(Arc::new(relevant_decision_basis)), ..dependencies }
}

fn reconfirmation(context: Arc<Context>, approvals: Arc<DecisionApprovals>) -> ReconfirmMeaning {
    let tickets = Arc::new(tickets::Reviews(context.clone()));
    Arc::new(move |ctx, project_id, actor_id| {
        let (context, tickets, approvals) = (context.clone(), tickets.clone(), approvals.clone());
        async move {
            require_meaning_reconfirmation(ctx, &context, &*tickets, &*approvals, project_id, actor_id, None)
                .await?;
            Ok(())
        }
        .boxed()
    })
}

fn drawing(ids: Vec<String>) -> NewId {
    let ids = Mutex::new(ids.into_iter());
    Arc::new(move || {
        let next = ids.lock().unwrap_or_else(PoisonError::into_inner).next();
        next.map_or_else(platform::random_uuid, Ok)
    })
}
