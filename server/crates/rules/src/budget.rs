//! A run's execution allowance: which allowance a run draws on, what the runs sharing it used, whether it leaves
//! anything to resume with, the active time an ending execution records, and how a cancellation request is recorded on
//! a run.
//!
//! Times are milliseconds since the epoch.

use base::Result;
use cstore::{Limits, Run, RunBudget, RunKind, RunPhase, Usage};
use domain::{Code, DEFAULT_TOKEN_LIMIT, IN_FLIGHT_STATUSES, ensure};
use jsjson::{Object, Value};

/// The allowance a run draws on: its own, or for a run that records none, the one its request shares across phases
/// and retries, or else the one of its project, kind and source version. An empty request id counts as none.
pub fn run_budget(run: &Run) -> RunBudget {
    if let Some(budget) = &run.budget {
        return budget.clone();
    }
    let id = match run.request_id.as_deref() {
        Some(request) if !request.is_empty() => format!("request:{request}"),
        _ => format!("source:{}:{}:{}", run.project_id, run.kind, run.source_sha),
    };
    RunBudget { id, limits: run.profile.limits.clone() }
}

/// The runs of `run`'s project that share its allowance.
fn sharing<'a>(runs: impl IntoIterator<Item = &'a Run>, run: &Run) -> impl Iterator<Item = &'a Run> {
    let allowance = run_budget(run).id;
    runs.into_iter().filter(move |other| other.project_id == run.project_id && run_budget(other).id == allowance)
}

/// What the runs of an allowance used of it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Used {
    pub active_ms: f64,
    pub rounds: f64,
}

/// What the runs of `run`'s project that share its allowance used of it at `now`: their active time, including the
/// live time of each one active now (never negative), and their rounds. Missing usage never becomes a fresh allowance:
/// a member whose active time is not a finite non-negative number, whose rounds are not a non-negative whole number or
/// whose start is not finite fails as [`Code::BudgetExhausted`].
pub fn used<'a>(runs: impl IntoIterator<Item = &'a Run>, run: &Run, now: f64) -> Result<Used> {
    let mut used = Used::default();
    for member in sharing(runs, run) {
        ensure(countable(member), Code::BudgetExhausted)?;
        used.active_ms += ended_active_ms(member, now);
        used.rounds += member.rounds;
    }
    Ok(used)
}

/// Whether the run's recorded active time, start and rounds are ones that can be counted.
fn countable(run: &Run) -> bool {
    run.active_ms.is_finite()
        && run.active_ms >= 0.0
        && run.rounds.is_finite()
        && run.rounds >= 0.0
        && run.rounds.fract() == 0.0
        && run.active_since.is_none_or(f64::is_finite)
}

/// Whether `run`'s shared allowance leaves nothing to resume it with: its active time or its tokens (see
/// [`tokens_reached`]) used up or, for change work whose next phase is not an evaluation, its rounds. An evaluation of
/// a change run needs active time but no round: the build it judges already counted one. It fails as [`used`] does.
pub fn allowance_used_up<'a>(runs: impl IntoIterator<Item = &'a Run>, run: &Run, now: f64) -> Result<bool> {
    let members: Vec<&Run> = sharing(runs, run).collect();
    let used = used(members.iter().copied(), run, now)?;
    let limits = run_budget(run).limits;
    let needs_round = run.kind == RunKind::Change && run.phase != Some(RunPhase::Evaluating);
    Ok(used.active_ms >= limits.active_ms
        || (needs_round && used.rounds >= limits.rounds)
        || tokens_reached(members, run))
}

/// The total tokens the limits allow: their own token limit, or [`DEFAULT_TOKEN_LIMIT`] for limits that set none.
pub fn token_limit(limits: &Limits) -> f64 {
    limits.tokens.unwrap_or(DEFAULT_TOKEN_LIMIT as f64)
}

/// A usage's total tokens: the runner's own total when it reported one, input plus output otherwise.
pub fn total_tokens(usage: &Usage) -> f64 {
    usage.total_tokens.unwrap_or(usage.input_tokens + usage.output_tokens)
}

/// A run's recorded total tokens (see [`total_tokens`]), 0 for a run that has not used a model yet. None when what is
/// on record is not what the run spent: it produced a model result (it names a model or a tool version) whose usage was
/// lost, or its usage is no count.
fn recorded_tokens(run: &Run) -> Option<f64> {
    match &run.usage {
        Some(usage) => Some(total_tokens(usage)).filter(|tokens| tokens.is_finite() && *tokens >= 0.0),
        None => (run.model.is_none() && run.tool_version.is_none()).then_some(0.0),
    }
}

/// The model tokens the runs of `run`'s project that share its allowance recorded; None when any of them spent tokens
/// that are not on record.
pub fn tokens<'a>(runs: impl IntoIterator<Item = &'a Run>, run: &Run) -> Option<f64> {
    sharing(runs, run).try_fold(0.0, |total, member| Some(total + recorded_tokens(member)?))
}

/// Whether `run`'s allowance may start more model work: its recorded tokens are known and below its token limit.
/// Tokens that are not on record never count as none.
pub fn tokens_left<'a>(runs: impl IntoIterator<Item = &'a Run>, run: &Run) -> bool {
    tokens(runs, run).is_some_and(|tokens| tokens < token_limit(&run_budget(run).limits))
}

/// Whether `run`'s allowance recorded its token limit or more; tokens that are not on record reach nothing, so this is
/// not the opposite of [`tokens_left`].
pub fn tokens_reached<'a>(runs: impl IntoIterator<Item = &'a Run>, run: &Run) -> bool {
    tokens(runs, run).is_some_and(|tokens| tokens >= token_limit(&run_budget(run).limits))
}

/// The installation's token use over the `window_ms` before `now`: the recorded tokens of every run in flight
/// ([`IN_FLIGHT_STATUSES`]) or whose record changed within the window. A run is counted whole, so one that spans the
/// window's start counts what it spent before it too; tokens that are not on record cannot be counted.
pub fn window_tokens<'a>(runs: impl IntoIterator<Item = &'a Run>, now: f64, window_ms: f64) -> f64 {
    let outside = |run: &Run| !IN_FLIGHT_STATUSES.contains(&run.status) && run.updated_at < now - window_ms;
    runs.into_iter()
        .filter(|run| !outside(run))
        .filter_map(recorded_tokens)
        .fold(0.0, |total, tokens| total + tokens)
}

/// The active time of `run`'s execution that ends at `now`: its recorded time and, while it is active, the live time
/// since it became so (never negative).
pub fn ended_active_ms(run: &Run, now: f64) -> f64 {
    run.active_ms + run.active_since.map_or(0.0, |since| js::max(0.0, now - since))
}

/// The run's record with the active time of an execution that ends at `now`: `activeMs` (see [`ended_active_ms`]),
/// then `activeSince` null, each member keeping its place when the record has it. It is written together with the
/// outcome that ends the execution: once that outcome is visible the work may be resumed, and the next start must not
/// replace time that was not added yet.
pub fn ended_active_time(record: Object, run: &Run, now: f64) -> Object {
    record.with("activeMs", ended_active_ms(run, now)).with("activeSince", Value::Null)
}

/// The run's record with a cancellation request recorded at `now`: `cancelRequested` true, `cancelRequestedAt`, then
/// `stoppedByHold`, each member keeping its place when the record has it. The first request's time is kept, because
/// the termination deadline of running work counts from it, not from when a worker notices the request; a run that
/// records the request without its time takes `now`. `hold` marks the request's hold as the cause: the run keeps that
/// cause only while every stop recorded on it came from the hold, so a person's or a closed source's stop always ends
/// it as cancelled.
pub fn cancellation_requested(record: Object, run: &Run, now: f64, hold: bool) -> Object {
    let first = run.cancel_requested_at.get().copied().filter(|_| run.cancel_requested);
    let by_hold = hold && (!run.cancel_requested || run.stopped_by_hold == Some(true));
    record
        .with("cancelRequested", true)
        .with("cancelRequestedAt", first.unwrap_or(now))
        .with("stoppedByHold", by_hold)
}

/// The record of work that ended on its own although its request's hold had asked it to stop meanwhile: that stop came too
/// late to stop anything, so what the work made is delivered as that of any ended work. A person's stop stays.
pub fn ended_despite_hold(record: Object, run: &Run) -> Object {
    if run.stopped_by_hold != Some(true) {
        return record;
    }
    record.with("cancelRequested", false).with("cancelRequestedAt", Value::Null).with("stoppedByHold", false)
}
