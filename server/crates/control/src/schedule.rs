//! When each project's next tick is due.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard, PoisonError};

use base::Result;
use cstore::{Project, ProjectStatus};
use ctx::Ctx;
use platform::Context;
use projects::{project_operations, projects_operations};
use records::listed;

/// A project's next tick.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScheduledTick {
    /// When it is due, in milliseconds since the epoch; negative infinity for at once.
    pub due: f64,
    /// The polling interval it was scheduled by.
    pub interval_ms: f64,
}

/// The next tick of each project this process ticked.
///
/// A tick keeps its time once it is scheduled, whatever polling interval a change of MILO.md applies later: the interval
/// in effect as a tick ends schedules the next one (Symphony SPEC 5.3.2, 16.2).
#[derive(Default)]
pub struct ProjectTicks(Mutex<HashMap<String, ScheduledTick>>);

impl ProjectTicks {
    fn scheduled(&self) -> MutexGuard<'_, HashMap<String, ScheduledTick>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[doc(hidden)]
    pub fn schedule(&self, project_id: &str, tick: ScheduledTick) {
        self.scheduled().insert(project_id.to_owned(), tick);
    }

    /// The project's next tick; for one this process never ticked, at once, by the polling interval in effect now.
    pub async fn next(&self, ctx: &Ctx, context: &Context, project_id: &str) -> Result<ScheduledTick> {
        let scheduled = self.scheduled().get(project_id).copied();
        if let Some(tick) = scheduled {
            return Ok(tick);
        }
        let interval_ms = project_operations(ctx, context, project_id).await?.poll_interval_ms;
        Ok(ScheduledTick { due: f64::NEG_INFINITY, interval_ms })
    }

    /// The active projects whose tick comes due before the instant; one this process never ticked is due at once.
    ///
    /// A scheduled pass asks with the instant of the next one: a tick due before then would come late at that pass, so it
    /// runs now, and a project's ticks are never more than its polling interval apart.
    pub async fn due(&self, ctx: &Ctx, context: &Context, before: i64) -> Result<HashSet<String>> {
        let projects = listed::<Project>(ctx, &*context.store, None).await?;
        let scheduled = self.scheduled();
        let is_due = |project: &Project| scheduled.get(&project.id).is_none_or(|tick| tick.due < before as f64);
        let active = projects.into_iter().map(|project| project.value);
        let due = active.filter(|project| project.status == ProjectStatus::Active && is_due(project));
        Ok(due.map(|project| project.id).collect())
    }

    /// Records that the projects ticked for the instant their pass was scheduled for, and schedules each one's next tick
    /// one polling interval on, by the interval in effect now.
    ///
    /// Counting from the scheduled instant keeps a latency from stretching the interval. It is recorded after the tick's
    /// own steps, so an interval a change of MILO.md applied by then times the next tick, and one applied later the tick
    /// after that. A tick that could not take the lease is not recorded and stays due.
    pub async fn ticked(&self, ctx: &Ctx, context: &Context, projects: &HashSet<String>, at: i64) -> Result<()> {
        if projects.is_empty() {
            return Ok(());
        }
        let project_ids: Vec<_> = projects.iter().cloned().collect();
        let operations = projects_operations(ctx, context, &project_ids).await?;
        let mut scheduled = self.scheduled();
        for (project_id, operations) in operations {
            let interval_ms = operations.poll_interval_ms;
            scheduled.insert(project_id, ScheduledTick { due: at as f64 + interval_ms, interval_ms });
        }
        Ok(())
    }
}
