//! One step of a run's conductor.

use std::time::Duration;

use base::Result;
use ctx::Ctx;
use jsjson::{Value, obj};
use observability::TELEMETRY_WAIT;
use ports::{ConductorPort, STEP_SLICE_MS, StepOutcome};
use runs::Runs;

use crate::events::{StepEvent, ended_conductor};
use crate::ports::{ControlTelemetry, StepRuns};
use crate::recovery::recovered;
use crate::times::HANDOVER_STEPS;

/// How long a step may take.
#[derive(Clone, Copy, Debug)]
pub struct StepLimits {
    /// How long it follows its run's work before it ends and leaves the work running, in milliseconds.
    pub slice_ms: i64,
    /// How long it waits for its telemetry to be sent.
    pub telemetry_wait: Duration,
}

impl Default for StepLimits {
    fn default() -> StepLimits {
        StepLimits { slice_ms: STEP_SLICE_MS, telemetry_wait: TELEMETRY_WAIT }
    }
}

/// The state machine's next state: the same run and conductor, the steps taken and what comes next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepAnswer {
    pub run_id: String,
    pub conductor: String,
    pub steps_taken: i64,
    pub outcome: StepOutcome,
}

impl StepAnswer {
    /// As the state machine reads it: `next` is `continue`, `wait` or `end`, and `until`, null but for a wait, is when the
    /// next step comes.
    pub fn to_json(&self) -> String {
        let until = match self.outcome {
            StepOutcome::Wait { until } => js::iso_string(until as f64).into(),
            StepOutcome::Continue | StepOutcome::End => Value::Null,
        };
        let state = obj! {
            "runId" => &self.run_id,
            "conductor" => &self.conductor,
            "loop" => self.steps_taken,
            "next" => self.outcome.next(),
            "until" => until,
        };
        state.to_json()
    }
}

/// One step of a run's conductor, which that run's Step Functions execution invokes.
///
/// After [`HANDOVER_STEPS`] steps the run is handed to a new conductor, which continues it, and this one ends; work that
/// has to stop stays with this one, whose next step stops it. What the step observed (ended runs, first rounds, spans,
/// merges, agent traces) is sent before it returns, also when it fails: nothing sends for it once the invocation ends. A
/// malformed event is refused before anything runs.
pub async fn conductor_step(
    ctx: &Ctx,
    runs: &dyn StepRuns,
    telemetry: &dyn ControlTelemetry,
    conductors: &dyn ConductorPort,
    event: &[u8],
    limits: StepLimits,
) -> Result<StepAnswer> {
    let StepEvent { run_id, conductor, steps_taken } = StepEvent::read(event)?;
    let steps_taken = steps_taken + 1;
    let advanced = recovered(async {
        let outcome = runs.advance(ctx, &run_id, &conductor, limits.slice_ms).await?;
        let is_handed_over = outcome != StepOutcome::End
            && steps_taken >= HANDOVER_STEPS
            && runs.handover(ctx, &run_id, &conductor, conductors).await?;
        Ok(if is_handed_over { StepOutcome::End } else { outcome })
    });
    let advanced = advanced.await;
    telemetry.send(limits.telemetry_wait).await;
    Ok(StepAnswer { outcome: advanced?, run_id, conductor, steps_taken })
}

/// Records the conductor whose execution the event reports as ended (see [`ended_conductor`]) on the run that still names
/// it, and answers that conductor; None, with nothing recorded, for any other event.
///
/// The record is canonical, so the pass this end starts, and every later tick, judges that run's stop as one no conductor
/// follows, whatever the running executions still list, also when that pass cannot take the controller lease in time.
pub async fn record_conductor_end(
    ctx: &Ctx,
    runs: &Runs,
    event: &[u8],
    state_machine_arn: &str,
) -> Result<Option<String>> {
    let Some(ended) = ended_conductor(event, state_machine_arn) else { return Ok(None) };
    runs.conductors_ended(ctx, std::slice::from_ref(&ended)).await?;
    Ok(Some(ended))
}
