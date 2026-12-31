//! Sending analysed work back to confirmation when the adopted business model states its meaning differently.

use std::iter;

use base::Result;
use cstore::{
    Baseline, Decision, DecisionStatus, Ontology, OntologyStatus, Project, WorkRequest, WorkRequestState,
};
use ctx::Ctx;
use jsjson::{JsString, Object, Value};
use platform::Context;
use records::{Entry, listed, put, required, stored};
use workscope::scope::adopted_meaning_differences;

use crate::decision_basis::cites_statement;
use crate::ports::{Approvals, TicketReviews};
use crate::premises::{asking, naming};

/// The question a request receives whose analysis or decisions rest on business meaning the adopted model states
/// differently.
const RECONFIRM: &str = "채택한 업무 모델이 이 요청의 분석·결정과 다른 업무 의미를 말합니다. 현재 모델로 다시 분석하고 다시 만든 결정을 검토해야 합니다.";

/// Moves requests whose analysis or decisions rest on business meaning that the project's currently adopted model states
/// differently out of code work and into confirmation. Answers the moved request ids, in the store's order, and records
/// each move as the actor's `request.meaning_changed`. Runs in the caller's transaction; `only` limits it to the listed
/// requests.
///
/// A request qualifies when it is ready or needs_decision, was analysed on the model's baseline under another adopted
/// model, and either its selected contexts, rules, steps, handoffs or terms differ from the adopted model or a
/// decision's fixed basis no longer matches. It becomes needs_clarification with questions naming the changed elements
/// and decisions; its approved decisions return to review, their dependents are invalidated and their work is fenced.
/// Analysing it again against the current model and reviewing the regenerated decision confirms it again. Requests whose
/// relevant meaning is unchanged keep their state and approvals.
///
/// A ticket request whose content passed its review is not moved: the control loop analyses it again before its code
/// work, with its review fixed, and drafts the decisions that analysis changes again (see
/// [`passed_ticket_work`](crate::passed_ticket_work)).
pub async fn require_meaning_reconfirmation(
    ctx: &Ctx,
    context: &Context,
    tickets: &dyn TicketReviews,
    approvals: &dyn Approvals,
    project_id: &str,
    actor_id: &str,
    only: Option<&[String]>,
) -> Result<Vec<String>> {
    let store = &*context.store;
    let project = required::<Project>(ctx, store, project_id).await?.value;
    let Some(model) = adopted_model(ctx, context, &project).await? else { return Ok(Vec::new()) };
    let mut moved = Vec::new();
    for listed in listed::<WorkRequest>(ctx, store, Some(project_id)).await? {
        let id = listed.value.id;
        if only.is_some_and(|only| !only.contains(&id)) {
            continue;
        }
        // Invalidating an earlier request's decisions can move a dependent request: always read the current one.
        let request = required::<WorkRequest>(ctx, store, &id).await?;
        let Some(analysis) = request.object().object("analysis") else { continue };
        if !rests_on_other_model(&request.value, &model)
            || tickets.passed_ticket_review(ctx, &request.value).await?
        {
            continue;
        }
        let differences = scope_differences(&request.value, &model);
        let stale = stale_decisions(ctx, context, &project, &request).await?;
        if differences.is_empty() && stale.is_empty() {
            continue;
        }
        return_to_review(ctx, context, approvals, project_id, &stale).await?;
        let current = required::<WorkRequest>(ctx, store, &id).await?;
        let record = asking(&current, analysis, questions(differences, &stale), context.now());
        put::<WorkRequest>(ctx, store, record, current.value.revision).await?;
        store.audit(ctx, project_id, actor_id, "request.meaning_changed", &id, context.now())?;
        moved.push(id);
    }
    Ok(moved)
}

/// The model the project's baseline has adopted; None while the ontology is off.
async fn adopted_model(ctx: &Ctx, context: &Context, project: &Project) -> Result<Option<Ontology>> {
    let Some(baseline_id) = project.baseline_id.as_ref().filter(|_| project.ontology_enabled) else {
        return Ok(None);
    };
    let baseline = stored::<Baseline>(ctx, &*context.store, baseline_id).await?;
    let Some(model_id) = baseline.and_then(|baseline| baseline.value.ontology_id) else { return Ok(None) };
    let model = stored::<Ontology>(ctx, &*context.store, &model_id).await?.map(|model| model.value);
    Ok(model.filter(|model| model.status == OntologyStatus::Adopted))
}

/// Whether the request's work waits on an analysis made on the model's baseline under another model.
fn rests_on_other_model(request: &WorkRequest, model: &Ontology) -> bool {
    matches!(request.state, WorkRequestState::Ready | WorkRequestState::NeedsDecision)
        && request.analysis.as_ref().is_some_and(|analysis| {
            analysis.baseline_id == model.baseline_id
                && analysis.ontology_id.as_ref().is_some_and(|analysed| *analysed != model.id)
        })
}

fn scope_differences(request: &WorkRequest, model: &Ontology) -> Vec<String> {
    let scope = request.analysis.as_ref().and_then(|analysis| analysis.work_scope.as_ref());
    scope.map(|scope| adopted_meaning_differences(scope, model, cites_statement)).unwrap_or_default()
}

/// The request's decisions whose fixed basis no longer matches the project's current understanding.
async fn stale_decisions(
    ctx: &Ctx,
    context: &Context,
    project: &Project,
    request: &Entry<WorkRequest>,
) -> Result<Vec<Decision>> {
    let basis = context.basis(ctx, project, Some(request.object())).await?;
    let mut stale = Vec::new();
    for id in &request.value.decision_ids {
        let decision = required::<Decision>(ctx, &*context.store, id).await?.value;
        if decision.basis != basis {
            stale.push(decision);
        }
    }
    Ok(stale)
}

fn questions(differences: Vec<String>, stale: &[Decision]) -> impl Iterator<Item = JsString> {
    let stale =
        stale.iter().map(|decision| naming("바뀐 업무 의미로 다시 검토해야 하는 결정입니다: ", &decision.title));
    iter::once(RECONFIRM.into()).chain(differences.into_iter().map(JsString::from)).chain(stale)
}

/// Returns the approved ones of the decisions to review and invalidates what depends on any of them.
async fn return_to_review(
    ctx: &Ctx,
    context: &Context,
    approvals: &dyn Approvals,
    project_id: &str,
    decisions: &[Decision],
) -> Result<()> {
    for decision in decisions {
        // An earlier invalidation may already have returned a dependent decision to review.
        let current = required::<Decision>(ctx, &*context.store, &decision.id).await?;
        if current.value.status == DecisionStatus::Approved {
            let record = reopened(current.object(), context.now());
            put::<Decision>(ctx, &*context.store, record, current.value.revision).await?;
        }
        approvals.invalidate_dependents(ctx, project_id, &decision.id, None).await?;
    }
    Ok(())
}

/// The record of a decision returned to review: proposed, with no approver and no frozen prerequisites.
pub(crate) fn reopened(decision: &Object, now: i64) -> Object {
    decision
        .clone()
        .with("status", DecisionStatus::Proposed.as_str())
        .with("approvedBy", Value::Null)
        .with("approvedPrerequisites", Value::Array(Vec::new()))
        .with("updatedAt", now)
}
