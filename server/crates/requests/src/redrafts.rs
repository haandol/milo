//! Drafting returned decisions again.

use base::Result;
use cstore::{Decision, DecisionRedraft, DecisionStatus, Run, WorkRequest};
use ctx::Ctx;
use jsjson::obj;
use platform::{Context, StateStore};
use records::{Entry, listed, put, required};

/// Whether a decision waits for a new revision with the opinion it was returned with. One returned without an opinion,
/// as before opinions were recorded, waits for a person.
pub fn is_returned(decision: &Decision) -> bool {
    decision.opinion.is_some()
        && matches!(decision.status, DecisionStatus::ChangesRequested | DecisionStatus::Rejected)
}

/// The first returned decision of the request that Milo has yet to redraft by itself: no run started its redraft,
/// whatever became of that run, and the request's limits did not refuse it. `runs` are the request's.
pub async fn pending_redraft(
    ctx: &Ctx,
    store: &dyn StateStore,
    request: &WorkRequest,
    runs: &[&Run],
) -> Result<Option<Entry<Decision>>> {
    let returned = returned_decisions(ctx, store, request).await?;
    Ok(returned.into_iter().find(|decision| {
        !is_redrafted(&decision.value, runs) && !is_of(request.redraft_refused.as_ref(), &decision.value)
    }))
}

/// The returned decision a decision run of the request admitted now redrafts: the first that no run redrafted yet or,
/// when a person starts one again after a failure, the first returned one.
pub async fn redraft_target(
    ctx: &Ctx,
    store: &dyn StateStore,
    request: &WorkRequest,
    runs: &[&Run],
) -> Result<Option<Entry<Decision>>> {
    let mut returned = returned_decisions(ctx, store, request).await?;
    let first = returned.iter().position(|decision| !is_redrafted(&decision.value, runs)).unwrap_or(0);
    Ok((first < returned.len()).then(|| returned.swap_remove(first)))
}

/// Whether the run's redraft is still of the decision as it stands: returned, at the revision its return made. A
/// decision approved, revised or returned again since then is not.
pub fn redrafts(run: &Run, decision: &Decision) -> bool {
    is_returned(decision) && is_of(run.redraft.as_ref(), decision)
}

/// Records on the request that its limits refused the redraft pending now, so the request shows why its candidate stays
/// returned and no later pass tries it again. The returned decision and its opinion stay as they are, and so does a
/// request without a pending redraft. Runs in the caller's transaction.
pub async fn record_refused_redraft(ctx: &Ctx, context: &Context, request_id: &str) -> Result<()> {
    let store = &*context.store;
    let request = required::<WorkRequest>(ctx, store, request_id).await?;
    let runs: Vec<Entry<Run>> = listed(ctx, store, Some(&request.value.project_id)).await?;
    let runs = runs.iter().map(|run| &run.value);
    let own: Vec<&Run> = runs.filter(|run| run.request_id.as_deref() == Some(request_id)).collect();
    let Some(pending) = pending_redraft(ctx, store, &request.value, &own).await? else { return Ok(()) };
    let refused = obj! { "decisionId" => pending.value.id, "revision" => pending.value.revision };
    let record = request.object().clone().with("redraftRefused", refused).with("updatedAt", context.now());
    put::<WorkRequest>(ctx, store, record, request.value.revision).await?;
    Ok(())
}

async fn returned_decisions(
    ctx: &Ctx,
    store: &dyn StateStore,
    request: &WorkRequest,
) -> Result<Vec<Entry<Decision>>> {
    let mut returned = Vec::new();
    for id in &request.decision_ids {
        let decision = required::<Decision>(ctx, store, id).await?;
        if is_returned(&decision.value) {
            returned.push(decision);
        }
    }
    Ok(returned)
}

fn is_redrafted(decision: &Decision, runs: &[&Run]) -> bool {
    runs.iter().any(|run| is_of(run.redraft.as_ref(), decision))
}

/// Whether the redraft is of this revision of the decision.
fn is_of(redraft: Option<&DecisionRedraft>, decision: &Decision) -> bool {
    redraft.is_some_and(|redraft| redraft.decision_id == decision.id && redraft.revision == decision.revision)
}
