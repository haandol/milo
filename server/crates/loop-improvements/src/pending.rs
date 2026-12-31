//! What continues a project's improvement batches on each control pass.

use base::Result;
use cstore::{Evolution, RemotePullState, Review, ReviewKind, ReviewStatus, Role, Run, RunKind};
use ctx::Ctx;
use factory_loop_domain::{BatchState, batch_pull, improvement_of, improvement_points, state_of_batch};
use js::sort_utf16;
use jsjson::obj;
use loop_records::{InProgress, improvement_progress, kept_cases, pull_standings, unsettled_publications};
use platform::{ensure_active, hash};
use records::{Entry, listed};

use crate::Improvements;
use crate::batch_run::{BatchRequest, batch_run_id, point_records};
use crate::improvements::is_decided;

impl Improvements {
    /// Continues the project's batches on a control pass, then opens the next one.
    ///
    /// An unfinished publication continues; a batch whose publication its moved basis no longer admits ends with that reason;
    /// one whose pull request closed unmerged ends. An ended batch is left as it is.
    ///
    /// Unless a batch is in progress, the first finished pattern review with execution-method proposals that has no batch yet
    /// gets one: under the review's allowance and an administrator's authority, with the kept evaluation cases of its
    /// comparison fixed. Answers its run; None when none was opened.
    pub async fn start_pending(&self, ctx: &Ctx, project_id: &str) -> Result<Option<Entry<Run>>> {
        let context = &*self.context;
        let store = &*context.store;
        let Some(administrator) = context.administrator(ctx, project_id).await? else { return Ok(None) };
        let runs = listed::<Run>(ctx, store, Some(project_id)).await?;
        self.continue_publications(ctx, &administrator.id, project_id, &runs).await?;
        self.close_unmerged(ctx, project_id).await?;
        if improvement_progress(ctx, store, project_id).await?.open == Some(InProgress::Batch) {
            return Ok(None);
        }
        let has_batch = |review: &Review| {
            runs.iter().filter_map(|run| improvement_of(&run.value)).any(|batch| batch.review_id == review.id)
        };
        let reviews = listed::<Review>(ctx, store, Some(project_id)).await?;
        let waiting = reviews.iter().find(|review| {
            let Review { kind, status, assessment, .. } = &review.value;
            *kind == ReviewKind::Pattern
                && *status == ReviewStatus::Completed
                && assessment.is_some()
                && !has_batch(&review.value)
                && !improvement_points(&review.value).is_empty()
        });
        match waiting {
            Some(review) => self.open_batch(ctx, &administrator.id, project_id, review, &runs).await.map(Some),
            None => Ok(None),
        }
    }

    /// Publishes again each decided batch still in progress whose publication failed or was settled as not applied.
    ///
    /// One whose outcome is uncertain is only read back, by the control pass once no invocation can still be sending it, and
    /// never sent again.
    async fn continue_publications(
        &self,
        ctx: &Ctx,
        administrator_id: &str,
        project_id: &str,
        runs: &[Entry<Run>],
    ) -> Result<()> {
        let store = &*self.context.store;
        let pulls = pull_standings(ctx, store, project_id).await?;
        let bundles = listed::<Evolution>(ctx, store, Some(project_id)).await?;
        let bundles = || bundles.iter().map(|bundle| &bundle.value);
        for run in runs.iter().map(|run| &run.value) {
            let Some(improvement) = improvement_of(run) else { continue };
            let is_open = batch_pull(run, &pulls).is_none_or(|pull| pull.remote.state == RemotePullState::Open);
            // A decided batch that is still open has the commit to publish.
            let is_unpublished = is_decided(run)
                && is_open
                && improvement.published != Some(true)
                && state_of_batch(run, &pulls, bundles()) == BatchState::Open;
            if !is_unpublished || !unsettled_publications(ctx, store, run).await?.is_empty() {
                continue;
            }
            if self.delivery.publish_improvement(ctx, administrator_id, project_id, &run.id).await.is_err() {
                // The next control pass judges the refused publication again.
                let _ = self.end_unpublishable(ctx, run).await;
            }
        }
        Ok(())
    }

    /// Opens the batch of a finished pattern review.
    async fn open_batch(
        &self,
        ctx: &Ctx,
        administrator_id: &str,
        project_id: &str,
        review: &Entry<Review>,
        runs: &[Entry<Run>],
    ) -> Result<Entry<Run>> {
        let context = &*self.context;
        let project = context.project(ctx, administrator_id, project_id, Role::Admin).await?;
        ensure_active(&project)?;
        let kept = kept_cases(ctx, &*context.store, project_id).await?;
        let review_id = review.value.id.as_str();
        let improvement = obj! {
            "reviewId" => review_id,
            "points" => point_records(review),
            // The kept cases its comparison uses are fixed now, before any of its results exist.
            "caseIds" => kept.case_ids.as_slice(),
            "casesLeftOut" => kept.left_out,
            "originRunIds" => origin_run_ids(&review.value, runs),
        };
        let id = batch_run_id(obj! { "improvementBatch" => review_id });
        let request = BatchRequest {
            id: &id,
            improvement,
            case_ids: &kept.case_ids,
            review_id,
            budget_id: hash(obj! { "improvement" => review_id }),
            revision: None,
        };
        self.queue_batch(ctx, administrator_id, &project, request).await
    }
}

/// The grouped requests' change runs, whose fixed probes every comparison of the request replays.
fn origin_run_ids(review: &Review, runs: &[Entry<Run>]) -> Vec<String> {
    let points = improvement_points(review);
    let is_origin = |run: &&Run| {
        run.kind == RunKind::Change
            && run.benchmark.is_none()
            && run
                .request_id
                .as_ref()
                .is_some_and(|id| !id.is_empty() && points.iter().any(|point| point.request_ids.contains(id)))
    };
    let origin = runs.iter().map(|run| &run.value).filter(is_origin);
    let mut ids: Vec<String> = origin.map(|run| run.id.clone()).collect();
    sort_utf16(&mut ids);
    ids
}
