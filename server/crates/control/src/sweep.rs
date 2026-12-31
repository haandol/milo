//! Ending the executions nothing follows.

use std::collections::HashSet;

use base::Result;
use cstore::{ControlJob, ControlJobState, Run, RunStatus};
use ctx::Ctx;
use platform::LogKeys;
use ports::Unsupported;
use records::listed;
use runs::Collecting;
use services::Services;

use crate::recovery::recovered;
use crate::times::ORPHAN_AGE_MS;

/// Ends the executions no run or validation follows any more. The rounds whose outputs it collects go to their agent
/// traces as interrupted rounds.
///
/// A runner that cannot sweep ends nothing. A sweep that fails is logged, and the next scheduled pass sweeps again; only a
/// failure to read which work is followed fails.
#[doc(hidden)]
pub async fn sweep(ctx: &Ctx, services: &Services) -> Result<()> {
    let context = &services.context;
    let Some(runner) = &context.runner else { return Ok(()) };
    let runs = listed::<Run>(ctx, &*context.store, None).await?.into_iter().map(|run| run.value);
    let live = runs.filter(|run| matches!(run.status, RunStatus::Running | RunStatus::Unknown));
    let jobs = listed::<ControlJob>(ctx, &*context.store, None).await?.into_iter().map(|job| job.value);
    let running = jobs.filter(|job| job.state == ControlJobState::Running);
    let reviews = running.filter_map(|job| job.progress.get()?.work_id.clone());
    let followed: HashSet<String> = live.filter_map(|run| run.work_id.get().cloned()).chain(reviews).collect();
    let collected = Collecting::default();
    let swept = recovered(runner.sweep(ctx, &followed, ORPHAN_AGE_MS, collected.reporter())).await;
    if let Err(error) = swept
        && !error.has::<Unsupported>()
    {
        context.log_unrecorded("sweep", &error, LogKeys::default());
    }
    services.runs.trace_collected(ctx, &collected).await;
    Ok(())
}
