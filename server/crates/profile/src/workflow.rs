//! Whether the evidence a profile's workflow references still holds for the project.

use std::collections::HashSet;

use base::Result;
use cruntime::{RuntimeSnapshot, Workflow, WorkflowReferences, WorkflowReferencesBaseline};
use cstore::{
    Baseline, BaselineStatus, CoverageStatus, Decision, Project, Role, WorkRequest, WorkRequestState, WorkScope,
};
use ctx::Ctx;
use domain::{Code, Stage, ensure};
use platform::{ACTIVE_SOURCE_PROVIDERS, Context};
use records::{required, stored};
use requests::Approvals;
use workscope::scope::has_accepted_contract_evidence;

use crate::model_references::ensure_model_references;
use crate::repository::Repository;

/// The references of a workflow; None for a workflow, or a profile, without them.
fn references(workflow: Option<&Workflow>) -> Option<&WorkflowReferences> {
    workflow?.references.as_ref()
}

fn is_adopted(baseline: &Baseline) -> bool {
    baseline.status == BaselineStatus::Adopted && baseline.adopted_by.is_some()
}

/// Whether the baseline still is the revision and source the reference names.
fn is_referenced(baseline: &Baseline, reference: &WorkflowReferencesBaseline) -> bool {
    baseline.revision == reference.revision as f64 && baseline.adopted_sha.as_ref() == Some(&reference.source_sha)
}

/// Whether a workflow's evidence references no longer hold for the project as it stands: its baseline is not the
/// project's adopted baseline at the recorded revision, or the default branch is no longer at that baseline's source.
/// Unlike a race, this lasts until a revision with current references is made.
pub async fn stale_workflow_references(
    ctx: &Ctx,
    context: &Context,
    project: &Project,
    workflow: Option<&Workflow>,
    branch_sha: &str,
) -> Result<bool> {
    let Some(references) = references(workflow) else { return Ok(false) };
    let reference = &references.baseline;
    if project.baseline_id.as_ref() != Some(&reference.id) || branch_sha != reference.source_sha {
        return Ok(true);
    }
    let baseline = stored::<Baseline>(ctx, &*context.store, &reference.id).await?;
    Ok(!baseline.is_some_and(|baseline| is_adopted(&baseline.value) && is_referenced(&baseline.value, reference)))
}

/// Reads the immutable source evidence a workflow's references cite without changing canonical state: the snapshot of
/// the referenced baseline's source, read while the project stays at the revision observed, the provider reads it and its
/// branch stays at that source. None for a workflow without references. It reads the provider, so it never runs inside a
/// transaction.
pub async fn workflow_source(
    ctx: &Ctx,
    context: &Context,
    actor_id: &str,
    project: &Project,
    workflow: Option<&Workflow>,
) -> Result<Option<RuntimeSnapshot>> {
    let Some(references) = references(workflow) else { return Ok(None) };
    ensure(ACTIVE_SOURCE_PROVIDERS.contains(&project.connection.provider), Code::NotReady)?;
    adopted_baseline(ctx, context, project, &references.baseline).await?;
    let repository = Repository::open(ctx, context, project).await?;
    let source_sha = &references.baseline.source_sha;
    let cited = CitedSource { context, actor_id, project, repository: &repository, source_sha };
    cited.ensure_current(ctx).await?;
    cited.ensure_unchanged(ctx).await?;
    let snapshot = repository.snapshot(ctx, source_sha).await?;
    ensure(snapshot.complete && snapshot.sha == *source_sha, Code::NotReady)?;
    cited.ensure_current(ctx).await?;
    Ok(Some(snapshot))
}

/// The source version a workflow's references cite, while the project and its branch stay as they were observed.
struct CitedSource<'a> {
    context: &'a Context,
    actor_id: &'a str,
    project: &'a Project,
    repository: &'a Repository<'a>,
    source_sha: &'a str,
}

impl CitedSource<'_> {
    async fn ensure_unchanged(&self, ctx: &Ctx) -> Result<()> {
        let current = self.context.project(ctx, self.actor_id, &self.project.id, Role::Admin).await?;
        ensure(current.revision == self.project.revision, Code::Conflict)
    }

    /// Fails unless the provider reads the version, which is the branch's.
    async fn ensure_current(&self, ctx: &Ctx) -> Result<()> {
        self.ensure_unchanged(ctx).await?;
        let found = self.repository.probe(ctx).await?;
        ensure(found.capabilities.read == Some(true), Code::NotReady)?;
        let is_cited =
            found.repository_id == self.project.connection.repository_id && found.branch_sha == self.source_sha;
        ensure(is_cited, Code::Conflict)
    }
}

/// The baseline a workflow references, while it is the project's adopted baseline at the referenced revision and source.
async fn adopted_baseline(
    ctx: &Ctx,
    context: &Context,
    project: &Project,
    reference: &WorkflowReferencesBaseline,
) -> Result<Baseline> {
    ensure(project.baseline_id.as_ref() == Some(&reference.id), Code::Conflict)?;
    let baseline = required::<Baseline>(ctx, &*context.store, &reference.id).await?.value;
    ensure(baseline.project_id == project.id, Code::NotFound)?;
    ensure(is_adopted(&baseline), Code::NotReady)?;
    ensure(is_referenced(&baseline, reference), Code::Conflict)?;
    Ok(baseline)
}

/// The business boundaries of a request's fixed work scope that no workflow step of the stage is declared responsible
/// for. When the stage's steps declare boundaries, every boundary the scope covers needs such a step; otherwise a step
/// reviewed for one boundary would carry out the work of another. Steps that declare no boundary are not
/// boundary-specific, so a stage whose steps declare none leaves no boundary unassigned.
pub fn unassigned_boundaries(workflow: &Workflow, stage: Stage, scope: Option<&WorkScope>) -> Vec<String> {
    let steps = workflow.steps.iter().filter(|step| step.stage == stage);
    let declared: HashSet<&String> = steps.flat_map(|step| &step.context_ids).collect();
    let Some(scope) = scope.filter(|_| !declared.is_empty()) else { return Vec::new() };
    let boundaries = scope.contexts.iter().map(|context| &context.id);
    boundaries.filter(|id| !declared.contains(id)).cloned().collect()
}

/// Checks a workflow's exact selected evidence again inside the transaction that selects it.
///
/// The referenced baseline is the project's adopted one at its revision and source, and `snapshot` is that source; every
/// referenced decision record is covered by the baseline and accepted; a referenced model is the baseline's adopted one
/// (see [`ensure_model_references`]); and every referenced decision is approved at its revision and digest and still
/// rests on the current basis. A candidate cannot adopt a model or approve a decision: a reference that does not hold
/// fails, `not_ready` when the evidence is missing and `conflict` when it moved.
pub async fn ensure_workflow_compatible(
    ctx: &Ctx,
    context: &Context,
    approvals: &dyn Approvals,
    project: &Project,
    workflow: Option<&Workflow>,
    snapshot: Option<&RuntimeSnapshot>,
) -> Result<()> {
    let (Some(workflow), Some(references)) = (workflow, references(workflow)) else { return Ok(()) };
    let baseline = adopted_baseline(ctx, context, project, &references.baseline).await?;
    let snapshot = snapshot
        .filter(|snapshot| snapshot.complete && Some(&snapshot.sha) == baseline.adopted_sha.as_ref())
        .ok_or(Code::NotReady)?;
    ensure_accepted_records(references, &baseline, snapshot)?;
    ensure_model_references(ctx, context, project, &baseline, workflow, references, snapshot).await?;
    ensure_approved_decisions(ctx, context, approvals, project, references).await
}

/// Every referenced decision record is covered by the baseline as reviewed and states an accepted contract.
fn ensure_accepted_records(
    references: &WorkflowReferences,
    baseline: &Baseline,
    snapshot: &RuntimeSnapshot,
) -> Result<()> {
    for evidence in &references.adrs {
        let is_covered = baseline.coverage.iter().any(|entry| {
            entry.path == evidence.path
                && entry.digest.as_ref() == Some(&evidence.digest)
                && entry.status != CoverageStatus::Unknown
        });
        let is_accepted = is_covered && has_accepted_contract_evidence(std::slice::from_ref(evidence), snapshot);
        ensure(is_accepted, Code::NotReady)?;
    }
    Ok(())
}

async fn ensure_approved_decisions(
    ctx: &Ctx,
    context: &Context,
    approvals: &dyn Approvals,
    project: &Project,
    references: &WorkflowReferences,
) -> Result<()> {
    let ids: Vec<String> = references.decisions.iter().map(|decision| decision.id.clone()).collect();
    let approved = approvals.approved_decisions(ctx, &project.id, &ids, true).await?;
    for reference in &references.decisions {
        let is_approved = approved.iter().any(|decision| {
            decision.id == reference.id
                && decision.revision == reference.revision as f64
                && decision.digest == reference.digest
        });
        ensure(is_approved, Code::Conflict)?;
    }
    for frozen in &approved {
        let decision = required::<Decision>(ctx, &*context.store, &frozen.id).await?.value;
        let request = required::<WorkRequest>(ctx, &*context.store, &decision.request_id).await?;
        ensure(request.value.project_id == project.id, Code::NotFound)?;
        let is_current = decision.approved_by.is_some() && request.value.state != WorkRequestState::Cancelled;
        ensure(is_current, Code::NotReady)?;
        let basis = context.basis(ctx, project, Some(request.object())).await?;
        ensure(decision.basis == basis, Code::Conflict)?;
    }
    Ok(())
}
