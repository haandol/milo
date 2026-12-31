//! The publication of a baseline candidate as its initialization pull request.

use base::Result;
use cstore::{Baseline, BaselineStatus, Pull, Role, Run, User};
use ctx::Ctx;
use domain::{Code, ensure};
use records::{Entry, listed, put, required};

use crate::delivery::Delivery;
use crate::publication::{Publication, is_open};

const INITIALIZATION_TITLE: &str = "프로젝트 ADR·하네스 기준선 준비";

/// What follows the baseline's summary in its initialization pull request's description.
const INITIALIZATION_NOTE: &str = "\n\n관리자가 검토한 초기화 후보입니다. 수동 검토와 병합 뒤 기준선을 채택합니다.";

/// A candidate revision an administrator publishes, with the run that made it.
struct Candidate {
    baseline: Entry<Baseline>,
    run: Entry<Run>,
}

impl Delivery {
    /// Publishes the administrator-reviewed baseline revision as a draft initialization pull request for manual review.
    /// Publication never adopts: the baseline waits for the provider-confirmed merge and an explicit adoption.
    ///
    /// A candidate whose own publication may have reached the provider is only read back. Before a new initialization pull
    /// request, every other candidate of the project with such a publication is settled from the provider first, reading
    /// only: while one stays unclear nothing is sent (`outcome_unknown`), and a source version whose initialization pull
    /// request is open gets no second one (`conflict`).
    pub async fn publish_baseline(
        &self,
        ctx: &Ctx,
        actor: &User,
        project_id: &str,
        id: &str,
        revision: f64,
    ) -> Result<Entry<Pull>> {
        let candidate = self.candidate(ctx, actor, project_id, id, revision).await?;
        if self.submissions(ctx, project_id, &candidate.run.value.id).await?.is_empty() {
            self.before_initialization(ctx, actor, &candidate.baseline.value).await?;
        }
        self.publish_candidate(ctx, actor, &candidate, false).await
    }

    /// Settles the initialization publication of a candidate baseline from its receipt by reading the provider only, then
    /// links the pull request it finds. Nothing is ever sent: a candidate without a matching receipt, or one the provider
    /// cannot show yet, answers `outcome_unknown` and stays as it was.
    pub async fn settle_baseline(
        &self,
        ctx: &Ctx,
        actor: &User,
        project_id: &str,
        id: &str,
    ) -> Result<Entry<Pull>> {
        let current = required::<Baseline>(ctx, &*self.context.store, id).await?.value;
        ensure(current.project_id == project_id, Code::NotFound)?;
        let candidate = self.candidate(ctx, actor, project_id, id, current.revision).await?;
        self.publish_candidate(ctx, actor, &candidate, true).await
    }

    async fn candidate(
        &self,
        ctx: &Ctx,
        actor: &User,
        project_id: &str,
        id: &str,
        revision: f64,
    ) -> Result<Candidate> {
        let store = &*self.context.store;
        self.context.project(ctx, &actor.id, project_id, Role::Admin).await?;
        let baseline = required::<Baseline>(ctx, store, id).await?;
        let value = &baseline.value;
        ensure(value.project_id == project_id, Code::NotFound)?;
        ensure(value.revision == revision, Code::Conflict)?;
        ensure(value.status == BaselineStatus::Candidate && !value.changes.is_empty(), Code::NotReady)?;
        let run = required::<Run>(ctx, store, &value.run_id).await?;
        Ok(Candidate { baseline, run })
    }

    async fn publish_candidate(
        &self,
        ctx: &Ctx,
        actor: &User,
        Candidate { baseline, run }: &Candidate,
        settle_only: bool,
    ) -> Result<Entry<Pull>> {
        let context = &*self.context;
        let store = &*context.store;
        let Baseline { id, project_id, revision, summary, .. } = &baseline.value;
        // The artifact kind is review metadata; the provider receives only the file changes.
        let mut changes = baseline.object().array("changes").unwrap_or_default().to_vec();
        for change in changes.iter_mut().filter_map(|change| change.as_object_mut()) {
            change.delete("artifact");
        }
        let publication = Publication {
            run,
            changes: &changes,
            title: INITIALIZATION_TITLE,
            body: &format!("{summary}{INITIALIZATION_NOTE}"),
            draft: true,
            logical_key: id,
            commit_label: None,
            settle_only,
        };
        let pull = self.publish(ctx, actor, &publication).await?;
        let pull_id = &*pull.value.id;
        let record =
            context.write(ctx, &actor.id, project_id, "baseline.publication_recorded", id, |ctx| async move {
                context.project(&ctx, &actor.id, project_id, Role::Admin).await?;
                let current = required::<Baseline>(&ctx, store, id).await?;
                ensure(current.value.revision == *revision, Code::Conflict)?;
                let next = current
                    .object()
                    .clone()
                    .with("pullId", pull_id)
                    .with("status", BaselineStatus::AwaitingMerge.as_str())
                    .with("updatedAt", context.now());
                put::<Baseline>(&ctx, store, next, *revision).await
            });
        record.await?;
        Ok(pull)
    }

    /// Holds a new initialization pull request of the candidate. Each other candidate of the project whose initialization
    /// publication may have reached the provider is settled first by reading only, and an unclear one stops the new write
    /// (`outcome_unknown`). Another initialization pull request of the same source version that the provider still shows
    /// open refuses the new one (`conflict`), so a lost response never becomes a second one of that version.
    async fn before_initialization(&self, ctx: &Ctx, actor: &User, candidate: &Baseline) -> Result<()> {
        let store = &*self.context.store;
        let project_id = &*candidate.project_id;
        for Entry { value: other, .. } in listed::<Baseline>(ctx, store, Some(project_id)).await? {
            let is_other = other.id != candidate.id && other.status == BaselineStatus::Candidate;
            if is_other && !self.submissions(ctx, project_id, &other.run_id).await?.is_empty() {
                self.settle_baseline(ctx, actor, project_id, &other.id).await?;
            }
        }
        for Entry { value: other, .. } in listed::<Baseline>(ctx, store, Some(project_id)).await? {
            let is_same_version = other.id != candidate.id
                && other.status == BaselineStatus::AwaitingMerge
                && other.source_sha == candidate.source_sha;
            let Some(pull_id) = other.pull_id.as_deref().filter(|id| is_same_version && !id.is_empty()) else {
                continue;
            };
            let pull = self.refresh(ctx, actor, project_id, pull_id).await?;
            ensure(!is_open(&pull.value), Code::Conflict)?;
        }
        Ok(())
    }
}
