//! What a project's requests wait for from its people: the adoption of a baseline or of a business model.

use base::Result;
use cstore::{Baseline, BaselineStatus, Project, Run, RunKind};
use ctx::Ctx;
use platform::StateStore;
use requests::model_ready;

use crate::view::is_active;

/// Whether a ticket request's review waits for the project's business model: the ontology is on, the baseline is
/// adopted, no model is adopted for it at its adopted version (see [`model_ready`]), and no project generation of one is
/// queued or executing. While a generation runs, Milo may still renew the model by itself.
pub async fn awaits_model(
    ctx: &Ctx,
    store: &dyn StateStore,
    project: &Project,
    baseline: Option<&Baseline>,
    runs: &[&Run],
) -> Result<bool> {
    let adopted = baseline.filter(|baseline| baseline.status == BaselineStatus::Adopted);
    let Some(sha) = adopted.and_then(|baseline| baseline.adopted_sha.as_deref()) else { return Ok(false) };
    let is_generation = |run: &&Run| run.kind == RunKind::Ontology && run.request_id.is_none() && is_active(run);
    if !project.ontology_enabled || runs.iter().any(is_generation) {
        return Ok(false);
    }
    Ok(!model_ready(ctx, store, project, baseline, sha).await?)
}

/// Whether the run prepares the project's baseline as it now stands: a baseline run of no request. One from before a
/// stale baseline stopped holding prepared nothing for what invalidated it, such as a changed harness at the same
/// version.
pub fn prepares_baseline(run: &Run, baseline: &Baseline) -> bool {
    run.kind == RunKind::Baseline
        && run.request_id.is_none()
        && (baseline.status != BaselineStatus::Stale || run.created_at >= baseline.updated_at)
}

/// Whether the project's baseline waits for an administrator's adoption: it no longer holds, because the branch moved on
/// or a harness change or a reconnect invalidated it, and the preparation of the current version, started since,
/// finished without renewing it. Before that preparation ends the baseline may still renew by itself.
pub fn baseline_awaits_adoption(baseline: Option<&Baseline>, runs: &[&Run]) -> bool {
    let Some(baseline) = baseline.filter(|baseline| baseline.status == BaselineStatus::Stale) else {
        return false;
    };
    let mut preparations = runs.iter().filter(|run| prepares_baseline(run, baseline)).peekable();
    preparations.peek().is_some() && !preparations.any(|run| is_active(run))
}
