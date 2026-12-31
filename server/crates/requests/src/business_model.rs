//! The adopted business model an analysis rests on: what it waits for, and when an earlier adoption carries over.

use base::Result;
use cstore::{Baseline, Ontology, OntologyChangeKind, OntologyStatus, Project, Run, RunKind, RunStatus};
use ctx::Ctx;
use platform::StateStore;
use records::{Entry, listed, stored};

/// Whether a project task of the status can no longer change its outcome: completed, failed, cancelled or unknown.
pub fn run_finished(status: RunStatus) -> bool {
    matches!(status, RunStatus::Completed | RunStatus::Failed | RunStatus::Cancelled | RunStatus::Unknown)
}

/// The project's most recently adopted business model, on any baseline: the latest updated, then the latest created, of
/// the models an owner adopted. A new candidate is compared with it, generation receives it as historical evidence, and
/// an automatic location renewal may only inherit it.
pub async fn latest_adoption(
    ctx: &Ctx,
    store: &dyn StateStore,
    project_id: &str,
) -> Result<Option<Entry<Ontology>>> {
    let models: Vec<Entry<Ontology>> = listed(ctx, store, Some(project_id)).await?;
    let adopted = models.into_iter().filter(|model| is_adopted_by_owner(&model.value));
    // The least in descending order: of equal ones the first.
    Ok(adopted.min_by(|a, b| {
        let updated = b.value.updated_at.total_cmp(&a.value.updated_at);
        updated.then_with(|| b.value.created_at.total_cmp(&a.value.created_at))
    }))
}

/// Whether the model is adopted and names the owner who adopted it.
pub(crate) fn is_adopted_by_owner(model: &Ontology) -> bool {
    model.status == OntologyStatus::Adopted && model.adopted_by.as_deref().is_some_and(|owner| !owner.is_empty())
}

/// The model re-evaluation a baseline needs.
#[derive(Clone, Debug)]
pub struct Reevaluation {
    /// The project's earlier adoption it starts from.
    pub previous: Entry<Ontology>,
    /// The newest project generation for the baseline and source; None before one is queued.
    pub run: Option<Entry<Run>>,
}

/// The re-evaluation a baseline needs before analysis can use project understanding: the ontology is on, the baseline
/// has no adopted model for the current source and the project adopted a model earlier. A first model always waits for
/// its owners instead.
pub async fn model_reevaluation(
    ctx: &Ctx,
    store: &dyn StateStore,
    project: &Project,
    baseline: &Baseline,
    source_sha: &str,
) -> Result<Option<Reevaluation>> {
    if !project.ontology_enabled {
        return Ok(None);
    }
    if let Some(id) = &baseline.ontology_id {
        let model = stored::<Ontology>(ctx, store, id).await?.map(|model| model.value);
        if model.is_some_and(|model| model.status == OntologyStatus::Adopted && model.source_sha == source_sha) {
            return Ok(None);
        }
    }
    let Some(previous) = latest_adoption(ctx, store, &project.id).await? else { return Ok(None) };
    let runs: Vec<Entry<Run>> = listed(ctx, store, Some(&project.id)).await?;
    let generations = runs.into_iter().filter(|run| {
        let run = &run.value;
        run.kind == RunKind::Ontology
            && run.request_id.is_none()
            && run.source_sha == source_sha
            && run.baseline_id.as_ref() == Some(&baseline.id)
    });
    // The least in descending order: of equal ones the first.
    let run = generations.min_by(|a, b| b.value.created_at.total_cmp(&a.value.created_at));
    Ok(Some(Reevaluation { previous, run }))
}

/// The result of a finished re-evaluation that renews the earlier adoption automatically: a reviewable candidate
/// recorded as a relocation of exactly that adoption, without uncertainties. Any other outcome waits for its owners'
/// adoption.
pub async fn renewable_relocation(
    ctx: &Ctx,
    store: &dyn StateStore,
    reevaluation: &Reevaluation,
) -> Result<Option<Entry<Ontology>>> {
    let finished = reevaluation.run.as_ref().filter(|run| run_finished(run.value.status));
    let Some(candidate_id) = finished.and_then(|run| run.value.result_id.as_ref()) else { return Ok(None) };
    let candidate = stored::<Ontology>(ctx, store, candidate_id).await?;
    Ok(candidate.filter(|candidate| {
        let candidate = &candidate.value;
        candidate.status == OntologyStatus::Candidate
            && candidate.change_kind == Some(OntologyChangeKind::Relocation)
            && candidate.previous_id.get() == Some(&reevaluation.previous.value.id)
            && candidate.uncertainties.is_empty()
    }))
}

/// What analysis on a baseline waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnalysisHold {
    /// The model re-evaluation the baseline needs for the source is queued or still executing.
    Pending,
    /// A re-evaluation is needed but none was queued yet.
    Needed,
}

/// What analysis on the baseline must wait for; None when no re-evaluation is needed or the latest one finished, which
/// leaves any remaining gap for the analysis to show as needing confirmation.
pub async fn analysis_hold(
    ctx: &Ctx,
    store: &dyn StateStore,
    project: &Project,
    baseline: &Baseline,
    source_sha: &str,
) -> Result<Option<AnalysisHold>> {
    let reevaluation = model_reevaluation(ctx, store, project, baseline, source_sha).await?;
    Ok(reevaluation.and_then(|reevaluation| match reevaluation.run {
        None => Some(AnalysisHold::Needed),
        Some(run) if run_finished(run.value.status) => None,
        Some(_) => Some(AnalysisHold::Pending),
    }))
}

/// Whether the project's setup gives the analysis of a ticket request the business model it needs on the baseline at the
/// source version: the ontology is off, or the baseline's model is the one an owner adopted for that baseline and
/// source, with its business model.
///
/// A ticket request's review waits until it is. A first model is never adopted automatically, so its owners adopt one or
/// an administrator turns the ontology off.
pub async fn model_ready(
    ctx: &Ctx,
    store: &dyn StateStore,
    project: &Project,
    baseline: Option<&Baseline>,
    source_sha: &str,
) -> Result<bool> {
    if !project.ontology_enabled {
        return Ok(true);
    }
    let Some(baseline) = baseline else { return Ok(false) };
    let Some(model_id) = &baseline.ontology_id else { return Ok(false) };
    let model = stored::<Ontology>(ctx, store, model_id).await?.map(|model| model.value);
    Ok(model.is_some_and(|model| {
        is_adopted_by_owner(&model)
            && model.baseline_id == baseline.id
            && model.source_sha == source_sha
            && model.business_model.is_some()
    }))
}
