//! Who may start a review, and the exact records a review's proposals bind.

use base::Result;
use cstore::{
    EvolutionTarget, EvolutionTargetKind, Project, Review, ReviewKind, Role, Run, RunKind, WorkRequest,
    WorkRequestState,
};
use ctx::Ctx;
use delivery::stopped_or_unconfirmed;
use domain::{Code, ensure};
use jsjson::Raw;
use platform::{Context, ensure_active, hash};
use records::{listed, object, required};
use reviewtier::is_pull_task;
use rules::budget::{run_budget, tokens_left, used};
use store::Kind;

use crate::values::is_text;

const fn target_kind(kind: EvolutionTargetKind) -> Kind {
    match kind {
        EvolutionTargetKind::Baseline => Kind::Baselines,
        EvolutionTargetKind::Ontology => Kind::Ontologies,
        EvolutionTargetKind::Profile => Kind::Profiles,
        EvolutionTargetKind::Decision => Kind::Decisions,
    }
}

/// The record a proposal target names, as stored: one of the project (`not_found` otherwise) at exactly the target's
/// revision whose digest, lifecycle metadata included, is the target's (`conflict` otherwise). A proposal binds what its
/// targets say as well as their revisions until it is activated.
pub async fn exact_target(ctx: &Ctx, context: &Context, project_id: &str, target: &EvolutionTarget) -> Result<Raw> {
    let raw = context.store.require(ctx, target_kind(target.kind), &target.id).await?;
    let record = object(&raw)?;
    ensure(is_text(record.member("projectId"), project_id), Code::NotFound)?;
    ensure(record.number("revision") == Some(target.revision) && hash(record) == target.digest, Code::Conflict)?;
    Ok(raw)
}

/// The project of a review whose work the actor has authority over: a request's review belongs to whoever owns the
/// request's work, a project's to its administrators.
pub async fn review_owner(
    ctx: &Ctx,
    context: &Context,
    actor_id: &str,
    project_id: &str,
    request_id: Option<&str>,
) -> Result<Project> {
    match request_id.filter(|id| !id.is_empty()) {
        Some(id) => {
            let request = required::<WorkRequest>(ctx, &*context.store, id).await?.value;
            context.own_request(ctx, actor_id, &request).await
        }
        None => context.project(ctx, actor_id, project_id, Role::Admin).await,
    }
}

/// Refuses a review before any source read or model dispatch, historical reviews included. The actor must own the review's
/// work (see [`review_owner`]) on an active project, and a request's review stops once the request is cancelled. Every
/// session must be a workflow run of the project (`not_found`) that was neither stopped nor left without a confirmed end
/// (`cancelled`). A pattern review uses only the finite allowance an administrator gave it, `invalid_input` without one.
/// Any other uses the allowance its last session shares, which must have active time, rounds and tokens left
/// (`budget_exhausted`).
pub async fn ensure_review_admission(ctx: &Ctx, context: &Context, actor_id: &str, review: &Review) -> Result<()> {
    let store = &*context.store;
    let request_id = review.request_id.as_deref().filter(|id| !id.is_empty());
    let project = review_owner(ctx, context, actor_id, &review.project_id, request_id).await?;
    ensure_active(&project)?;
    if let Some(id) = request_id {
        let request = required::<WorkRequest>(ctx, store, id).await?.value;
        ensure(request.state != WorkRequestState::Cancelled, Code::Cancelled)?;
    }
    let mut origin = None;
    for session in &review.evidence.sessions {
        let run = required::<Run>(ctx, store, &session.run_id).await?.value;
        let is_work = run.kind != RunKind::Review && !is_pull_task(run.kind);
        ensure(run.project_id == review.project_id && is_work, Code::NotFound)?;
        ensure(!stopped_or_unconfirmed(&run), Code::Cancelled)?;
        origin = Some(run);
    }
    if review.kind == ReviewKind::Pattern {
        return ensure_pattern_allowance(ctx, context, &project.id, review).await;
    }
    let origin = origin.ok_or(Code::InternalError)?;
    let runs = listed::<Run>(ctx, store, Some(&project.id)).await?;
    let runs = || runs.iter().map(|run| &run.value);
    let used = used(runs(), &origin, context.now() as f64)?;
    let limits = run_budget(&origin).limits;
    let has_time = used.active_ms < limits.active_ms && used.rounds < limits.rounds;
    ensure(has_time && tokens_left(runs(), &origin), Code::BudgetExhausted)
}

async fn ensure_pattern_allowance(ctx: &Ctx, context: &Context, project_id: &str, review: &Review) -> Result<()> {
    let budget = review.budget.as_ref().ok_or(Code::InvalidInput)?;
    let runs = listed::<Run>(ctx, &*context.store, Some(project_id)).await?;
    let shares = |run: &&Run| run.budget.as_ref().is_some_and(|shared| shared.id == budget.id);
    let spent: f64 = runs.iter().map(|run| &run.value).filter(shares).map(|run| run.active_ms).sum();
    ensure(spent < budget.limits.active_ms, Code::BudgetExhausted)
}
