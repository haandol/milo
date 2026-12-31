//! Whether the improvements a project activated stopped the causes they answered.

use std::collections::HashMap;
use std::iter;

use base::Result;
use cstore::{
    Cause, Evolution, EvolutionStatus, EvolutionTargetKind, ImprovementPoint, ImprovementPointEnforcement, Pull,
    Review, Run, RunImprovement, WorkRequest,
};
use ctx::Ctx;
use factory_loop_domain::{BatchState, activated_at, enforcement_of, improvement_of, state_of_batch};
use indexmap::IndexMap;
use platform::StateStore;
use records::{Entry, listed};
use rules::cause::PATTERN_MIN_REQUESTS;

use crate::evolutions::target_of;
use crate::patterns::reviewed_request;

/// The causes that a guidance sentence no longer answers in a project, in the order their batches were activated.
///
/// It is a cause that an activated batch, still active, rolled back or superseded, enforced by guidance only, and that then
/// recurred in at least [`PATTERN_MIN_REQUESTS`] different logical requests of work under the batch's definition, unless a
/// batch activated later enforces it by a check.
pub async fn check_required_causes(ctx: &Ctx, store: &dyn StateStore, project_id: &str) -> Result<Vec<Cause>> {
    let project = Some(project_id);
    let runs = listed::<Run>(ctx, store, project).await?;
    if !runs.iter().any(|run| improvement_of(&run.value).is_some()) {
        return Ok(Vec::new());
    }
    let evolutions = listed::<Evolution>(ctx, store, project).await?;
    let pulls = listed::<Pull>(ctx, store, project).await?;
    let reviews = listed::<Review>(ctx, store, project).await?;
    let requests = listed::<WorkRequest>(ctx, store, project).await?;
    let mut activated = activated_batches(&runs, &evolutions, &pulls);
    activated.sort_by(|a, b| a.at.total_cmp(&b.at));
    let mut causes = Vec::new();
    for (place, batch) in activated.iter().enumerate() {
        let recurred = batch.recurred(&reviews, &requests);
        let is_checked_later = |cause: Cause| {
            let later = activated.iter().skip(place + 1).flat_map(|later| &later.improvement.points);
            later.into_iter().any(|point| point.cause == cause && !is_guidance(point))
        };
        for point in batch.improvement.points.iter().filter(|point| is_guidance(point)) {
            let requests = recurred.get(&point.cause).map_or(0, |requests| requests.len());
            if requests >= PATTERN_MIN_REQUESTS && !causes.contains(&point.cause) && !is_checked_later(point.cause)
            {
                causes.push(point.cause);
            }
        }
    }
    Ok(causes)
}

fn is_guidance(point: &ImprovementPoint) -> bool {
    enforcement_of(point) == ImprovementPointEnforcement::Guidance
}

/// An improvement batch whose bundle was adopted.
#[derive(Clone, Copy, Debug)]
pub struct ActivatedBatch<'a> {
    pub run: &'a Run,
    pub improvement: &'a RunImprovement,
    pub evolution: &'a Evolution,
    /// Adopted still, rolled back or superseded.
    pub state: BatchState,
    /// When its bundle was activated.
    pub at: f64,
}

/// The improvement batches among the runs that an adopted bundle activated, in the order of the runs.
pub fn activated_batches<'a>(
    runs: &'a [Entry<Run>],
    evolutions: &'a [Entry<Evolution>],
    pulls: &'a [Entry<Pull>],
) -> Vec<ActivatedBatch<'a>> {
    let activated = |run: &'a Run| {
        let improvement = improvement_of(run)?;
        let evolution_id = improvement.evolution_id.as_ref()?;
        let evolution =
            evolutions.iter().map(|evolution| &evolution.value).find(|bundle| bundle.id == *evolution_id)?;
        let state = state_of_batch(run, pulls.iter().map(|pull| &pull.value), iter::once(evolution));
        let is_activated = evolution.status == EvolutionStatus::Adopted
            && matches!(state, BatchState::Adopted | BatchState::RolledBack | BatchState::Superseded);
        is_activated.then(|| ActivatedBatch { run, improvement, evolution, state, at: activated_at(evolution) })
    };
    runs.iter().filter_map(|run| activated(&run.value)).collect()
}

impl ActivatedBatch<'_> {
    /// The profile the batch's bundle activated; None when it activated none.
    pub fn profile_id(&self) -> Option<&str> {
        target_of(self.evolution, EvolutionTargetKind::Profile).map(|target| target.id.as_str())
    }

    /// The different logical requests whose reviews found each cause of the batch's points again in work under its
    /// definition: by cause, each logical key with the last request of it. Earlier work that is reviewed later is no
    /// recurrence.
    pub fn recurred(
        &self,
        reviews: &[Entry<Review>],
        requests: &[Entry<WorkRequest>],
    ) -> HashMap<Cause, IndexMap<String, String>> {
        let mut recurred: HashMap<Cause, IndexMap<String, String>> =
            self.improvement.points.iter().map(|point| (point.cause, IndexMap::new())).collect();
        let Some(profile_id) = self.profile_id() else { return recurred };
        let requests: HashMap<&str, &WorkRequest> =
            requests.iter().map(|request| (request.value.id.as_str(), &request.value)).collect();
        for review in reviews.iter().map(|review| &review.value) {
            let Some((assessment, request_id)) = reviewed_request(review) else { continue };
            if !review.evidence.sessions.iter().any(|session| session.profile.id == profile_id) {
                continue;
            }
            let Some(request) = requests.get(request_id) else { continue };
            for finding in &assessment.findings {
                if let Some(found) = recurred.get_mut(&finding.cause.unwrap_or(Cause::Incidental)) {
                    found.insert(request.logical_key.clone(), request.id.clone());
                }
            }
        }
        recurred
    }
}
