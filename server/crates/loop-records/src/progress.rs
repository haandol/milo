//! What improvement is in progress in a project, and which findings it holds.

use std::collections::HashSet;

use base::Result;
use cstore::{Cause, Evolution, Pull, Review, ReviewKind, ReviewStatus, Run, RunKind};
use ctx::Ctx;
use factory_loop_domain::{
    ACTIVE_STATUSES, BatchState, awaiting_administrator, improvement_of, improvement_points, state_of_batch,
};
use indexmap::IndexMap;
use platform::StateStore;
use records::listed;

/// An improvement in progress. A project has at most one, and no new pattern review or batch starts meanwhile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InProgress {
    /// A batch is open.
    Batch,
    /// A pattern review runs, or it finished with execution-method proposals whose batch has not opened yet.
    Pattern,
}

/// What holds a request review's finding, which then does not count toward a new pattern.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Holder {
    /// The pattern review in progress, or waiting for its batch, that groups it.
    Pattern,
    /// A batch, open or once activated, also one rolled back or superseded since, with a point for its cause.
    Batch,
    /// The administrator, who is to confirm the proposal for its cause that a completed pattern review left out of its
    /// batch (see [`awaiting_administrator`]).
    Administrator,
}

/// The improvement in progress in a project and the findings the project's improvements hold.
///
/// Findings of a cause that no point of an open or activated batch answers count again, and so do those of a pattern
/// review whose batch ended without activation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    pub open: Option<InProgress>,
    /// The held findings by `reviewId:findingId`, in the order they were first taken, each with its first holder.
    pub taken: IndexMap<String, Holder>,
}

impl Progress {
    /// What holds the finding of the review; None when it counts toward a new pattern.
    pub fn holder(&self, review_id: &str, finding_id: &str) -> Option<Holder> {
        self.taken.get(&finding_key(review_id, finding_id)).copied()
    }
}

fn finding_key(review_id: &str, finding_id: &str) -> String {
    format!("{review_id}:{finding_id}")
}

/// Reads the project's improvement in progress and the findings its improvements hold.
pub async fn improvement_progress(ctx: &Ctx, store: &dyn StateStore, project_id: &str) -> Result<Progress> {
    let project = Some(project_id);
    let runs = listed::<Run>(ctx, store, project).await?;
    let improvements: Vec<_> =
        runs.iter().filter_map(|run| Some((&run.value, improvement_of(&run.value)?))).collect();
    let (pulls, bundles) = if improvements.is_empty() {
        Default::default()
    } else {
        (listed::<Pull>(ctx, store, project).await?, listed::<Evolution>(ctx, store, project).await?)
    };
    let batches: Vec<_> = improvements
        .into_iter()
        .map(|(run, improvement)| {
            let pulls = pulls.iter().map(|pull| &pull.value);
            let bundles = bundles.iter().map(|bundle| &bundle.value);
            (improvement, state_of_batch(run, pulls, bundles))
        })
        .collect();
    let is_batch_open = batches.iter().any(|(_, state)| *state == BatchState::Open);
    let mut progress = Progress { open: is_batch_open.then_some(InProgress::Batch), taken: IndexMap::new() };

    for review in listed::<Review>(ctx, store, project).await? {
        let review = &review.value;
        let pattern = review.evidence.pattern.as_ref().filter(|_| review.kind == ReviewKind::Pattern);
        let Some(pattern) = pattern else { continue };
        let own: Vec<_> = batches.iter().filter(|(improvement, _)| improvement.review_id == review.id).collect();
        let is_running = runs.iter().map(|run| &run.value).any(|run| {
            run.kind == RunKind::Review
                && run.review_id.as_ref() == Some(&review.id)
                && ACTIVE_STATUSES.contains(&run.status)
        });
        let is_completed = review.status == ReviewStatus::Completed;
        let is_waiting = is_completed && own.is_empty() && !improvement_points(review).is_empty();
        let is_in_progress = is_running || is_waiting;
        if is_in_progress {
            progress.open.get_or_insert(InProgress::Pattern);
        }
        // A batch holds only the causes its points answer, not every cause its pattern review grouped.
        let answered: HashSet<Cause> = own
            .iter()
            .filter(|(_, state)| *state != BatchState::Ended)
            .flat_map(|(improvement, _)| &improvement.points)
            .map(|point| point.cause)
            .collect();
        // A cause whose proposal waits for the administrator is not reviewed again on the same findings.
        let awaiting = if is_completed { awaiting_administrator(review) } else { Vec::new() };
        for finding in &pattern.findings {
            let holder = if is_in_progress {
                Holder::Pattern
            } else if answered.contains(&finding.cause) {
                Holder::Batch
            } else if awaiting.contains(&finding.cause) {
                Holder::Administrator
            } else {
                continue;
            };
            progress.taken.entry(finding_key(&finding.review_id, &finding.finding_id)).or_insert(holder);
        }
    }
    Ok(progress)
}
