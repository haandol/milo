use std::cmp::Ordering;

use cstore::{Record, Run, RunKind, TicketSnapshot};
use workscope::ticket::compare_work_priority;

/// Waiting work as the claim orders it: the run and its request's ticket, if it has one.
#[derive(Clone, Copy, Debug)]
pub struct QueuedWork<'a> {
    pub run: &'a Run,
    pub ticket: Option<&'a TicketSnapshot>,
}

/// The order in which waiting work starts: work that improves the factory itself (a pattern review, an improvement
/// request or a benchmark replay) only after waiting request work; then by its ticket's priority, the older ticket and
/// the identifier; work without a ticket has no priority, and equal work starts oldest first.
pub fn claim_order(a: QueuedWork<'_>, b: QueuedWork<'_>) -> Ordering {
    improves_factory(a.run)
        .cmp(&improves_factory(b.run))
        .then_with(|| compare_work_priority(a.ticket, b.ticket))
        .then_with(|| a.run.created_at.partial_cmp(&b.run.created_at).unwrap_or(Ordering::Equal))
}

fn improves_factory(run: &Run) -> bool {
    run.benchmark.is_some() || is_factory_loop_run(run)
}

/// Whether a run belongs to the factory loop: a pattern review (a review of no request) or an improvement request (a
/// change run with an improvement).
pub fn is_factory_loop_run(run: &Run) -> bool {
    match run.kind {
        RunKind::Change => run.improvement.is_some(),
        RunKind::Review => run.request_id.as_deref().unwrap_or_default().is_empty(),
        _ => false,
    }
}

/// Whether a project's operational settings leave no place for `run` among the live work: the project's own
/// concurrency, or the limit of its ticket's current state, counted by the state of each of the project's other live
/// work.
///
/// `state_limits` are keyed by normalized ticket state. `state_of` answers a run's normalized ticket state, None
/// without a ticket; it is asked only about the project's work and only when the project's concurrency leaves a place.
pub fn concurrency_capped<'a>(
    run: &'a Run,
    live: impl IntoIterator<Item = &'a Run>,
    max_concurrent: f64,
    state_limits: &Record<f64>,
    mut state_of: impl FnMut(&'a Run) -> Option<&'a str>,
) -> bool {
    let others: Vec<&Run> =
        live.into_iter().filter(|other| other.project_id == run.project_id && other.id != run.id).collect();
    if others.len() as f64 >= max_concurrent {
        return true;
    }
    let Some(state) = state_of(run) else { return false };
    let Some(limit) = state_limits.get(state) else { return false };
    others.into_iter().filter(|other| state_of(other) == Some(state)).count() as f64 >= *limit
}
