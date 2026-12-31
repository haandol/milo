//! What the plan, build and evaluation of a change run share.

use base::Result;
use cstore::{Run, RunKind, WorkRequest};
use ctx::Ctx;
use domain::{Language, stall_reason};
use jsjson::{Object, Value};
use platform::Context;
use records::{Entry, listed, required};
use rules::budget::run_budget;
use work_domain::runs::consumed;

use crate::values::text;

/// How many re-plans the run's request made across its runs: every plan phase after each run's first, `attempts` counting
/// this run's own plan phases.
pub(crate) async fn replans_used(ctx: &Ctx, context: &Context, run: &Run, attempts: f64) -> Result<f64> {
    let allowance = run_budget(run).id;
    let runs = listed::<Run>(ctx, &*context.store, Some(&run.project_id)).await?;
    let others = runs
        .iter()
        .map(|other| &other.value)
        .filter(|other| other.id != run.id && other.kind == RunKind::Change && run_budget(other).id == allowance);
    let replans = |attempts: f64| js::max(0.0, attempts - 1.0);
    let of_others: f64 = others.map(|other| replans(other.plan_attempts.unwrap_or_default())).sum();
    Ok(of_others + replans(attempts))
}

/// The request a change run works for. A benchmark replay belongs to none: its frozen analysis is the only scope it is
/// judged against.
pub(crate) async fn request_of(ctx: &Ctx, context: &Context, run: &Run) -> Result<Option<Entry<WorkRequest>>> {
    match run.request_id.as_deref() {
        Some(id) if !id.is_empty() => required::<WorkRequest>(ctx, &*context.store, id).await.map(Some),
        _ => Ok(None),
    }
}

/// The analysis a change run is judged against: its frozen snapshot, or its request's; undefined without either.
pub(crate) fn fixed_analysis<'a>(run: &'a Entry<Run>, request: Option<&'a Entry<WorkRequest>>) -> &'a Value {
    let frozen = run.object().member("analysisSnapshot");
    if frozen.is_nullish() {
        request.map_or(&Value::Undefined, |request| request.object().member("analysis"))
    } else {
        frozen
    }
}

/// The record with the plan or evaluation execution whose result the run accepts now (see [`consumed`]).
pub(crate) fn with_consumed(mut record: Object, run: &Run, result: &Object) -> Object {
    let earlier = run.phase_work_ids.as_deref().unwrap_or_default();
    if let Some(ids) = consumed(earlier, &text(result.member("workId"))) {
        record.set("phaseWorkIds", ids);
    }
    record
}

/// Why an execution of the run stopped that wrote nothing for the time its executions were given.
pub(crate) fn stalled_reason(run: &Run, process: &str) -> String {
    stall_reason(process, run_stall_limit(run), Language::Korean)
}

/// The stall time a run's executions were given.
pub fn run_stall_limit(run: &Run) -> f64 {
    factory::stall_limit_ms(run.execution.as_ref().map(|execution| execution.stall_ms))
}
