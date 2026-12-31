//! How the tracker reads beside the ticks see their pass.

use std::sync::Arc;

use async_trait::async_trait;
use base::Result;
use ctx::Ctx;
use platform::Context;
use tickets::{LANDING_MS, PassReads};

use crate::pass::leases::PassLeases;
use crate::pass::times::PassTimes;
use crate::schedule::ProjectTicks;

/// The reads of a scheduled pass read each connection whose interval passes before the next scheduled pass and end
/// [`LANDING_MS`] before the pass hands over; those of a pass a notification starts read only the tickets of the work it is
/// about to start, and end that long before it ends.
pub(crate) struct ReadsOfPass {
    pub(crate) context: Arc<Context>,
    pub(crate) times: Arc<PassTimes>,
    pub(crate) leases: Arc<PassLeases>,
    pub(crate) project_ticks: Arc<ProjectTicks>,
}

#[async_trait]
impl PassReads for ReadsOfPass {
    fn is_periodic(&self) -> bool {
        self.times.is_scheduled
    }

    fn until(&self) -> i64 {
        let ends_at = if self.times.is_scheduled { self.times.handoff } else { self.times.end() };
        ends_at - LANDING_MS
    }

    fn next_pass_at(&self) -> Option<i64> {
        self.times.is_scheduled.then_some(self.times.next)
    }

    async fn interval_ms(&self, ctx: &Ctx, project_id: &str) -> Result<f64> {
        Ok(self.project_ticks.next(ctx, &self.context, project_id).await?.interval_ms)
    }

    async fn leased(&self, ctx: &Ctx) -> Result<bool> {
        Ok(self.leases.keep_reads(ctx).await)
    }
}
