//! How the activated improvement batches of a project have done since their activation.

use std::ops::Range;

use base::Result;
use cstore::{
    Evolution, ProfileFactoryMetrics, Project, Pull, RemotePullState, Review, Run, RunKind, TensionMeasure,
    WorkRequest,
};
use ctx::Ctx;
use factory_loop_domain::{BatchState, LoopRecords, TensionOptions, loop_settings, tension_measure};
use js::sort_utf16;
use jsjson::{Object, Value, obj};
use loop_evolutions::{ActivatedBatch, activated_batches};
use loop_records::{active_definition, ci_passed_first};
use platform::Context;
use records::{Entry, listed, required};
use rules::cause::PATTERN_MIN_REQUESTS;

/// The project's records that the recurrences are read from.
struct Observed<'a> {
    now: f64,
    /// The project's active profile.
    profile_id: &'a str,
    /// The tension pair of the factory loop; None for the default one.
    metrics: Option<&'a ProfileFactoryMetrics>,
    records: LoopRecords<'a>,
    reviews: &'a [Entry<Review>],
    requests: &'a [Entry<WorkRequest>],
}

/// How each activated improvement batch of the project has done since its activation, as a period records it.
///
/// For each of a batch's points it names the different requests whose reviews of work under the activated definition found
/// that point's cause again, and it measures the windows of the same length before and after the activation. The one after
/// ends where the batch's definition stopped being the active profile.
///
/// Only a point whose own cause was found again in at least [`PATTERN_MIN_REQUESTS`] different requests proposes the profile
/// that the batch replaced, and only while the batch's definition is still the active profile: a batch that was rolled back
/// or superseded proposes nothing, so the proposal never discards a profile selected later. Recurrences of different points
/// never add up.
pub(crate) async fn recurrences(ctx: &Ctx, context: &Context, project_id: &str) -> Result<Value> {
    let store = &*context.store;
    let listed_of = Some(project_id);
    let now = context.now() as f64;
    let project = required::<Project>(ctx, store, project_id).await?.value;
    let runs = listed::<Run>(ctx, store, listed_of).await?;
    let evolutions = listed::<Evolution>(ctx, store, listed_of).await?;
    let reviews = listed::<Review>(ctx, store, listed_of).await?;
    let requests = listed::<WorkRequest>(ctx, store, listed_of).await?;
    let pulls = listed::<Pull>(ctx, store, listed_of).await?;
    let definition = active_definition(ctx, store, &project).await?;
    let settings = loop_settings(definition.as_ref().map(|definition| &definition.value));
    let observed = Observed {
        now,
        profile_id: &project.profile_id,
        metrics: settings.metrics.as_ref(),
        records: LoopRecords {
            runs: runs.iter().map(|run| &run.value).collect(),
            requests: requests.iter().map(|request| &request.value).collect(),
            pulls: pulls.iter().map(|pull| &pull.value).collect(),
        },
        reviews: &reviews,
        requests: &requests,
    };
    let batches = activated_batches(&runs, &evolutions, &pulls);
    Ok(batches.iter().map(|batch| observed.recurrence(batch)).collect())
}

impl Observed<'_> {
    fn recurrence(&self, batch: &ActivatedBatch<'_>) -> Object {
        let ActivatedBatch { improvement, evolution, state, at: activated_at, .. } = *batch;
        let recurred = batch.recurred(self.reviews, self.requests);
        let mut proposes_rollback = false;
        let mut points = Vec::new();
        for point in &improvement.points {
            let mut request_ids: Vec<String> =
                recurred.get(&point.cause).into_iter().flat_map(|requests| requests.values().cloned()).collect();
            sort_utf16(&mut request_ids);
            proposes_rollback |= request_ids.len() >= PATTERN_MIN_REQUESTS;
            points.push(obj! {
                "pointId" => &point.id,
                "cause" => point.cause.as_str(),
                "requestIds" => request_ids,
            });
        }
        let is_live = state == BatchState::Adopted && batch.profile_id() == Some(self.profile_id);
        let rollback = (is_live && proposes_rollback).then_some(&evolution.before.profile_id);
        // The definition was in effect from its activation until another profile was activated in its place. The windows meet
        // at the activation itself, which later records on the bundle do not move.
        let deactivated_at = improvement.deactivated.as_ref().map(|deactivated| deactivated.at);
        let length = js::max(0.0, deactivated_at.unwrap_or(self.now) - activated_at);
        obj! {
            "evolutionId" => &evolution.id,
            "state" => state.as_str(),
            "deactivatedAt" => Value::or_null(deactivated_at),
            "points" => points,
            "rollbackProfileId" => Value::or_null(rollback),
            "before" => self.measure(activated_at - length..activated_at),
            "after" => self.measure(activated_at..deactivated_at.unwrap_or(self.now + 1.0)),
        }
    }

    /// The merged requests of the window and its tension pair.
    fn measure(&self, window: Range<f64>) -> Object {
        let LoopRecords { runs, pulls, .. } = &self.records;
        let is_merged =
            |pull: &&Pull| pull.remote.state == RemotePullState::Merged && window.contains(&pull.updated_at);
        let of_request =
            |run: &&Run| run.kind == RunKind::Change && run.request_id.as_ref().is_some_and(|id| !id.is_empty());
        let merged: Vec<(&Pull, &Run)> = pulls
            .iter()
            .copied()
            .filter(is_merged)
            .filter_map(|pull| {
                let run = runs.iter().copied().find(|run| run.id == pull.run_id).filter(of_request)?;
                Some((pull, run))
            })
            .collect();
        let rounds: usize = merged.iter().map(|(_, run)| run.attempts.len()).sum();
        let first_pass = |pull: &Pull, run: &Run| ci_passed_first(pull, &run.profile.required_ci);
        let passes: Vec<bool> = merged.iter().filter_map(|(pull, run)| first_pass(pull, run)).collect();
        let passed = passes.iter().filter(|passed| **passed).count();
        let options = TensionOptions { metrics: self.metrics, factory: true, first_pass: Some(&first_pass) };
        obj! {
            "mergedRequests" => merged.len(),
            "roundsPerMerged" => share(rounds, merged.len()),
            "ciFirstPass" => share(passed, passes.len()),
            "ciUnknown" => merged.len() - passes.len(),
            "tension" => tension_object(&tension_measure(&self.records, &window, options)),
        }
    }
}

/// The count per one of the total; null without any.
fn share(count: usize, total: usize) -> Value {
    Value::or_null((total > 0).then_some(count as f64 / total as f64))
}

/// A tension measure as a period records it.
fn tension_object(measure: &TensionMeasure) -> Object {
    obj! {
        "goal" => measure.goal.as_str(),
        "tension" => measure.tension.as_str(),
        "ended" => measure.ended,
        "completed" => measure.completed,
        "completionRate" => Value::or_null(measure.completion_rate),
        "ciFirstPass" => Value::or_null(measure.ci_first_pass),
        "tokensPerCompleted" => Value::or_null(measure.tokens_per_completed),
        "activeMsPerCompleted" => Value::or_null(measure.active_ms_per_completed),
        "roundsPerCompleted" => Value::or_null(measure.rounds_per_completed),
    }
}
