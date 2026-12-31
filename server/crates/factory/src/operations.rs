use cstore::{FactoryOperations, Record};
use domain::{FACTORY_READ_TIMEOUT_MS, FACTORY_STALL_MS};
use serde::Serialize;

use crate::settings::{POLL_MS, TURN_TIMEOUT_MS};

/// The operational settings a run, the scheduler and the poller use, with the defaults and the installation's cap applied.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EffectiveOperations {
    pub poll_interval_ms: f64,
    pub max_concurrent: f64,
    /// Keyed by normalized ticket state.
    pub max_concurrent_by_state: Record<f64>,
    /// How long the processes that change and judge the work may give no output: the stricter of the limits for a stall and
    /// for a silent turn, or 0 when the definition turned the judgement of quiet time off.
    pub stall_ms: f64,
    pub read_timeout_ms: f64,
}

/// Applies the defaults and the installation's concurrency to a project's operational settings; none are the defaults. A
/// polling interval applied under earlier bounds is moved into the current ones, as in a definition read now.
pub fn effective_operations(
    operations: Option<&FactoryOperations>,
    installation_concurrency: f64,
) -> EffectiveOperations {
    let defaults = FactoryOperations::default();
    let operations = operations.unwrap_or(&defaults);
    let max_concurrent =
        operations.max_concurrent.map_or(installation_concurrency, |max| js::min(max, installation_concurrency));
    let by_state = operations.max_concurrent_by_state.iter();
    let stall_ms = match operations.stall_ms {
        Some(0.0) => 0.0,
        stall => js::min(
            stall.unwrap_or(FACTORY_STALL_MS.default as f64),
            operations.turn_timeout_ms.unwrap_or(TURN_TIMEOUT_MS.default as f64),
        ),
    };
    let poll = operations.poll_interval_ms.unwrap_or(POLL_MS.default as f64);
    EffectiveOperations {
        poll_interval_ms: js::max(POLL_MS.min as f64, js::min(poll, POLL_MS.max as f64)),
        max_concurrent,
        max_concurrent_by_state: by_state.map(|(state, limit)| (state, js::min(*limit, max_concurrent))).collect(),
        stall_ms,
        read_timeout_ms: operations.read_timeout_ms.unwrap_or(FACTORY_READ_TIMEOUT_MS.default as f64),
    }
}

/// The quiet time a run is judged by where a limit is needed also with the judgement of quiet time off (0 or none): how
/// long the status of an execution may go unanswered before its work is stopped, and the span a stall's reason names.
pub fn stall_limit_ms(stall_ms: Option<f64>) -> f64 {
    stall_ms.filter(|limit| *limit > 0.0).unwrap_or(FACTORY_STALL_MS.default as f64)
}
