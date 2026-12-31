use cstore::{Operation, OperationState, Run, RunStatus};
use domain::{IN_FLIGHT_STATUSES, SETTLEABLE_WRITES};
use rules::telemetry::AlarmMetric;

/// The installation's alarm gauges from its runs and operations:
///
/// - work in flight: the runs queued, running or awaiting an external result;
/// - ends awaiting confirmation: runs whose end could not be confirmed (unknown, in stage `termination_unknown`) and
///   commit writes still unknown, the two outcomes an administrator settles once reads cannot;
/// - infrastructure failure streak: the most consecutive infrastructure failures of a queued run waiting to retry, 0
///   when none waits.
pub fn alarm_gauges<'a>(
    runs: impl IntoIterator<Item = &'a Run>,
    operations: impl IntoIterator<Item = &'a Operation>,
) -> [(AlarmMetric, f64); 3] {
    let (mut in_flight, mut unconfirmed, mut streak) = (0.0, 0.0, 0.0);
    for run in runs {
        if IN_FLIGHT_STATUSES.contains(&run.status) {
            in_flight += 1.0;
        }
        if run.status == RunStatus::Unknown && run.stage == "termination_unknown" {
            unconfirmed += 1.0;
        }
        if let (RunStatus::Queued, Some(retry)) = (run.status, run.retry.get()) {
            streak = js::max(streak, retry.failures);
        }
    }
    for operation in operations {
        if operation.state == OperationState::Unknown && SETTLEABLE_WRITES.contains(&operation.kind) {
            unconfirmed += 1.0;
        }
    }
    [
        (AlarmMetric::WorkInFlight, in_flight),
        (AlarmMetric::EndsAwaitingConfirmation, unconfirmed),
        (AlarmMetric::InfrastructureFailureStreak, streak),
    ]
}
