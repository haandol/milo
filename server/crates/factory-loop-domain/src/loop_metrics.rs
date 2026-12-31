use std::collections::HashMap;
use std::ops::Range;

use cstore::{
    ProfileFactoryMetrics, Pull, RemotePullState, Run, RunKind, RunStatus, TensionMeasure, WorkRequest,
    WorkRequestState,
};
use factory::DEFAULT_METRICS;
use rules::budget;
use work_domain::runs::is_factory_loop_run;

const DAY_MS: f64 = 86_400_000.0;

/// The canonical records a loop's tension pair is measured from.
#[derive(Clone, Debug, Default)]
pub struct LoopRecords<'a> {
    pub runs: Vec<&'a Run>,
    pub requests: Vec<&'a WorkRequest>,
    pub pulls: Vec<&'a Pull>,
}

/// What shapes a measure.
#[derive(Clone, Copy, Default)]
pub struct TensionOptions<'a> {
    /// The pair to measure; none means [`DEFAULT_METRICS`].
    pub metrics: Option<&'a ProfileFactoryMetrics>,
    /// Whether the cost includes the factory loop's own work that started in the window.
    pub factory: bool,
    /// Whether the required CI of a merged pull request of a run passed on its first head; none when that cannot be
    /// established.
    pub first_pass: Option<&'a dyn Fn(&Pull, &Run) -> Option<bool>>,
}

/// The window a loop's metrics name, ending at `now`; without metrics that of [`DEFAULT_METRICS`].
pub fn metric_window(metrics: Option<&ProfileFactoryMetrics>, now: f64) -> Range<f64> {
    now - metrics.unwrap_or(&DEFAULT_METRICS).window_days * DAY_MS..now
}

/// The measure of a window. A request ends once, when its work is decided (see [`request_end`]); a split parent (or a
/// done request without runs of its own) is never a request here. Completion is the share of the requests that ended in
/// the window that merged; cost is the tokens, active time and (for merged requests' change runs) rounds every ended
/// request's product runs spent, per merged request. Benchmark replays and the factory loop's runs are no product work.
/// Every value is none where nothing ended or merged, never 0 or a success.
pub fn tension_measure(
    records: &LoopRecords<'_>,
    window: &Range<f64>,
    options: TensionOptions<'_>,
) -> TensionMeasure {
    let metrics = options.metrics.unwrap_or(&DEFAULT_METRICS);
    let ended = ended_work(records, window);
    let merged: Vec<(&EndedWork<'_>, &Pull)> = ended.iter().filter_map(|work| Some((work, work.merge?))).collect();
    let mut paid: Vec<&Run> = ended.iter().flat_map(|work| &work.runs).copied().collect();
    if options.factory {
        // By when it started, which later records never move.
        let started = records.runs.iter().copied().filter(|run| window.contains(&run.created_at));
        paid.extend(started.filter(|run| is_factory_loop_run(run) || run.benchmark.is_some()));
    }
    let rounds: usize = merged.iter().map(|(work, _)| work.change_rounds()).sum();
    let first_passes: Vec<bool> = merged
        .iter()
        .filter_map(|(work, merge)| {
            options.first_pass?(merge, work.runs.iter().find(|run| run.id == merge.run_id)?)
        })
        .collect();
    let completed = merged.len();
    TensionMeasure {
        goal: metrics.goal,
        tension: metrics.tension,
        ended: ended.len() as f64,
        completed: completed as f64,
        completion_rate: share(completed as f64, ended.len()),
        tokens_per_completed: share(paid.iter().map(|run| tokens(run)).sum(), completed),
        active_ms_per_completed: share(paid.iter().map(|run| run.active_ms).sum(), completed),
        rounds_per_completed: share(rounds as f64, completed),
        ci_first_pass: share(first_passes.iter().filter(|passed| **passed).count() as f64, first_passes.len()),
    }
}

/// The share of the requests whose work ended in the window, as [`tension_measure`] counts them, whose last allowance
/// recorded its token limit or more (see [`budget::tokens_reached`]): the token limit's tension metric, which rises when
/// the limit cuts requests short as it lowers their cost. None when nothing ended; tokens that are not on record reach no
/// limit.
pub fn token_limit_ended(records: &LoopRecords<'_>, window: &Range<f64>) -> Option<f64> {
    let ended = ended_work(records, window);
    let limited = ended.iter().filter(|work| {
        let latest = latest(work.runs.iter().copied(), |run| run.updated_at);
        latest.is_some_and(|run| budget::tokens_reached(work.runs.iter().copied(), run))
    });
    share(limited.count() as f64, ended.len())
}

/// A request's end.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RequestEnd<'a> {
    pub at: f64,
    /// The latest merged pull request; none when it ended without a merge.
    pub merge: Option<&'a Pull>,
}

/// When a request's work ended, from its own runs and the pull requests they delivered: its pull request merged, it was
/// cancelled or needs no change, every pull request closed without a merge, or its latest change failed or was cancelled
/// without any pull request. None while none of these holds, also while a pull request is still open.
pub fn request_end<'a>(request: &WorkRequest, runs: &[&Run], pulls: &[&'a Pull]) -> Option<RequestEnd<'a>> {
    let in_state = |state| pulls.iter().copied().filter(move |pull| pull.remote.state == state);
    if let Some(merge) = latest(in_state(RemotePullState::Merged), |pull| pull.updated_at) {
        return Some(RequestEnd { at: merge.updated_at, merge: Some(merge) });
    }
    let at = if matches!(request.state, WorkRequestState::Cancelled | WorkRequestState::NoChange) {
        request.updated_at
    } else if pulls.is_empty() {
        let changes = runs.iter().copied().filter(|run| run.kind == RunKind::Change);
        let change = latest(changes, |run| run.updated_at)?;
        matches!(change.status, RunStatus::Failed | RunStatus::Cancelled).then_some(change.updated_at)?
    } else if in_state(RemotePullState::Open).next().is_none() {
        latest(pulls.iter().copied(), |pull| pull.updated_at)?.updated_at
    } else {
        return None;
    };
    Some(RequestEnd { at, merge: None })
}

/// Whether a run is product work: a request's, neither a benchmark arm nor the factory loop's.
pub(crate) fn is_product_run(run: &Run) -> bool {
    run.request_id.as_deref().is_some_and(|id| !id.is_empty())
        && run.benchmark.is_none()
        && !is_factory_loop_run(run)
}

/// A request whose work ended, with its own product runs and the latest merged pull request.
struct EndedWork<'a> {
    runs: Vec<&'a Run>,
    merge: Option<&'a Pull>,
}

impl EndedWork<'_> {
    fn change_rounds(&self) -> usize {
        self.runs.iter().filter(|run| run.kind == RunKind::Change).map(|run| run.attempts.len()).sum()
    }
}

/// The requests, in record order, whose work ended in the window.
fn ended_work<'a>(records: &LoopRecords<'a>, window: &Range<f64>) -> Vec<EndedWork<'a>> {
    let mut runs_of: HashMap<&str, Vec<&'a Run>> = HashMap::new();
    let mut request_of: HashMap<&str, &str> = HashMap::new();
    for run in records.runs.iter().copied().filter(|run| is_product_run(run)) {
        let request = run.request_id.as_deref().unwrap_or_default();
        runs_of.entry(request).or_default().push(run);
        request_of.insert(&run.id, request);
    }
    let mut pulls_of: HashMap<&str, Vec<&'a Pull>> = HashMap::new();
    for pull in &records.pulls {
        if let Some(request) = request_of.get(pull.run_id.as_str()) {
            pulls_of.entry(request).or_default().push(pull);
        }
    }
    let ended = |request: &&WorkRequest| {
        let runs = runs_of.remove(request.id.as_str()).unwrap_or_default();
        if request.state == WorkRequestState::Split || (request.state == WorkRequestState::Done && runs.is_empty())
        {
            return None;
        }
        let pulls = pulls_of.get(request.id.as_str()).map(Vec::as_slice).unwrap_or_default();
        let end = request_end(request, &runs, pulls).filter(|end| window.contains(&end.at))?;
        Some(EndedWork { runs, merge: end.merge })
    };
    records.requests.iter().filter_map(ended).collect()
}

/// A run's model tokens, counted as every other token figure of a management screen counts them.
fn tokens(run: &Run) -> f64 {
    run.usage.as_ref().map_or(0.0, budget::total_tokens)
}

/// The record that changed last, the first of those that changed at the same time.
fn latest<'a, T>(records: impl Iterator<Item = &'a T>, updated_at: impl Fn(&T) -> f64) -> Option<&'a T> {
    records.reduce(|latest, record| if updated_at(record) > updated_at(latest) { record } else { latest })
}

fn share(part: f64, whole: usize) -> Option<f64> {
    (whole > 0).then_some(part / whole as f64)
}
