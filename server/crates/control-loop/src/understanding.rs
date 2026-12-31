//! The preparation of current project understanding before waiting requests are analysed.

use base::Result;
use cstore::{Baseline, BaselineStatus, Project, ProjectStatus, Run, TaskKind, User};
use ctx::Ctx;
use loop_records::ReviewWork;
use records::{Entry, listed, required, stored};
use requests::{Reevaluation, model_reevaluation, renewable_relocation, run_finished};
use tickets::prepares_baseline;

use crate::control_loop::Loop;

/// An id a record holds; None when it is absent or empty.
pub(crate) fn named(id: &Option<String>) -> Option<&str> {
    id.as_deref().filter(|id| !id.is_empty())
}

impl Loop {
    /// Renews, on the current baseline and under the administrator's authority with its own audit entry, the project's
    /// latest adoption when a finished re-evaluation only relocated its citations. Any other result waits for its owners'
    /// adoption.
    async fn renew_relocation(
        &self,
        ctx: &Ctx,
        admin: &User,
        project_id: &str,
        reevaluation: &Reevaluation,
    ) -> Result<()> {
        let candidate = renewable_relocation(ctx, &*self.context.store, reevaluation).await?;
        let Some(candidate) = candidate.map(|candidate| candidate.value) else { return Ok(()) };
        let baselines = &self.services.baselines;
        baselines.renew_relocation(ctx, &admin.id, project_id, &candidate.id, candidate.revision).await
    }

    /// Renews a relocated model even when no request waits for it any more, for example after the request its
    /// re-evaluation was queued for returned to confirmation and was analysed again.
    pub(crate) async fn renew_finished_reevaluation(&self, ctx: &Ctx, project_id: &str) -> Result<()> {
        let context = &*self.context;
        let store = &*context.store;
        let project = required::<Project>(ctx, store, project_id).await?.value;
        let Some(baseline_id) = named(&project.baseline_id).filter(|_| project.status == ProjectStatus::Active)
        else {
            return Ok(());
        };
        let baseline = stored::<Baseline>(ctx, store, baseline_id).await?.map(|baseline| baseline.value);
        let Some(baseline) = baseline.filter(|baseline| baseline.status == BaselineStatus::Adopted) else {
            return Ok(());
        };
        let Some(adopted_sha) = named(&baseline.adopted_sha) else { return Ok(()) };
        let reevaluation = model_reevaluation(ctx, store, &project, &baseline, adopted_sha).await?;
        let Some(reevaluation) = reevaluation else { return Ok(()) };
        if renewable_relocation(ctx, store, &reevaluation).await?.is_none() {
            return Ok(());
        }
        let Some(admin) = context.administrator(ctx, project_id).await? else { return Ok(()) };
        self.renew_relocation(ctx, &admin, project_id, &reevaluation).await
    }

    /// Prepares current project understanding under the current administrator's authority and answers whether that is still
    /// under way, so analysis does not start from stale understanding.
    ///
    /// A stale baseline gets one candidate for the current branch version. That candidate renews the baseline automatically
    /// only when it proposes no harness change, conflict or unknown area and no harness, decision or factory definition file
    /// changed since the version an administrator last adopted except through provider-confirmed merged Milo change pull
    /// requests; any other candidate waits for an administrator's adoption. A current baseline without its model gets a
    /// re-evaluation, whose byte-preserving relocation renews the latest model an owner adopted.
    ///
    /// Without an enabled administrator, and once the preparation finished without renewing, nothing is held: analysis then
    /// shows the missing or outdated model as needing confirmation.
    pub(crate) async fn prepares_understanding(&self, ctx: &Ctx, project_id: &str) -> Result<bool> {
        let context = &*self.context;
        let store = &*context.store;
        let project = required::<Project>(ctx, store, project_id).await?.value;
        let Some(baseline_id) = named(&project.baseline_id) else { return Ok(false) };
        let Some(admin) = context.administrator(ctx, project_id).await? else { return Ok(false) };
        let branch_sha = context.current_source(ctx, &admin.id, project_id).await?.branch_sha;
        let mut baseline = required::<Baseline>(ctx, store, baseline_id).await?.value;
        let is_current =
            baseline.status == BaselineStatus::Adopted && baseline.adopted_sha.as_ref() == Some(&branch_sha);
        if !is_current {
            baseline = match self.renewed_baseline(ctx, &admin, project_id, &baseline, &branch_sha).await? {
                Renewal::Renewed(baseline) => baseline.value,
                Renewal::Pending => return Ok(true),
                Renewal::Waiting => return Ok(false),
            };
        }
        let reevaluation = model_reevaluation(ctx, store, &project, &baseline, &branch_sha).await?;
        let Some(reevaluation) = reevaluation else { return Ok(false) };
        match &reevaluation.run {
            None => {
                self.start_preparation(ctx, &admin, project_id, TaskKind::Ontology).await?;
                Ok(true)
            }
            Some(run) if !run_finished(run.value.status) => Ok(true),
            Some(_) => {
                self.renew_relocation(ctx, &admin, project_id, &reevaluation).await?;
                Ok(false)
            }
        }
    }

    /// Renews the stale baseline of a project at the branch's version from its latest preparation, or starts one.
    async fn renewed_baseline(
        &self,
        ctx: &Ctx,
        admin: &User,
        project_id: &str,
        baseline: &Baseline,
        branch_sha: &str,
    ) -> Result<Renewal> {
        let runs: Vec<Entry<Run>> = listed(ctx, &*self.context.store, Some(project_id)).await?;
        let preparations = runs.iter().map(|run| &run.value);
        let preparations =
            preparations.filter(|run| run.source_sha == branch_sha && prepares_baseline(run, baseline));
        // The least in descending order: of equal ones the first.
        let Some(latest) = preparations.min_by(|a, b| b.created_at.total_cmp(&a.created_at)) else {
            self.start_preparation(ctx, admin, project_id, TaskKind::Baseline).await?;
            return Ok(Renewal::Pending);
        };
        if !run_finished(latest.status) {
            return Ok(Renewal::Pending);
        }
        let Some(candidate_id) = named(&latest.result_id) else { return Ok(Renewal::Waiting) };
        let baselines = &self.services.baselines;
        let renewed = baselines.renew_after_merge(ctx, &admin.id, project_id, candidate_id).await?;
        Ok(renewed.map_or(Renewal::Waiting, Renewal::Renewed))
    }

    async fn start_preparation(&self, ctx: &Ctx, admin: &User, project_id: &str, kind: TaskKind) -> Result<()> {
        let runs = &self.services.runs;
        runs.enqueue(ctx, &admin.id, project_id, kind, None, ReviewWork::default()).await.map(drop)
    }
}

/// What became of a stale baseline.
enum Renewal {
    Renewed(Entry<Baseline>),
    /// Its preparation is queued or running.
    Pending,
    /// Its preparation renewed nothing by itself: an administrator adopts what it proposes, if anything.
    Waiting,
}
