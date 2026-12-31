//! Closing the jobs of a process.

use std::sync::Arc;
use std::time::Duration;

use base::Result;
use ctx::{Ctx, Settled};
use domain::Code;
use tokio::time::{Instant, timeout, timeout_at};

use crate::flight::fly;
use crate::jobs::Jobs;
use crate::recovery::recovered;

impl Jobs {
    /// Stops admission and waits for the jobs this process runs within `grace`. Those that still run then are abandoned and
    /// recorded as unknown within what is left of it, and a late result never completes them. Every call shares the first
    /// one's close.
    ///
    /// It answers the failure that stopped admission, or else `outcome_unknown` when a job had to be abandoned or could not
    /// be recorded in time.
    pub async fn close(self: &Arc<Self>, ctx: &Ctx, grace: Duration) -> Result<()> {
        let closing = {
            let mut state = self.state();
            state.is_stopping = true;
            let close = || fly(self.clone().shut_down(ctx.without_cancel(), grace));
            state.closing.get_or_insert_with(close).clone()
        };
        Ok(closing.await?)
    }

    async fn shut_down(self: Arc<Self>, ctx: Ctx, grace: Duration) -> Result<(), Code> {
        let deadline = Instant::now() + grace;
        let is_drained = timeout(grace, self.drain_all()).await.is_ok();
        if !is_drained {
            let mut state = self.state();
            let abandoned: Vec<_> = state.active.values().map(|active| active.job.clone()).collect();
            for job in abandoned {
                job.abandon();
                let record = job.record();
                state.uncertain.insert(record.value.id.clone(), record);
            }
        }
        // A fenced or unavailable store may leave jobs running, which the next owner of the lease recovers.
        let mut is_recorded = self.state().uncertain.is_empty();
        if !is_recorded {
            // It goes on after the deadline, and nothing waits for it then.
            let recording = Settled::spawn(self.clone().mark_uncertain(ctx));
            is_recorded = timeout_at(deadline, recording.join()).await.is_ok();
        }
        match self.state().failure {
            Some(code) => Err(code),
            None if is_drained && is_recorded => Ok(()),
            None => Err(Code::OutcomeUnknown),
        }
    }

    /// Waits for a tick under way and the jobs it and earlier ones started.
    async fn drain_all(&self) {
        let ticking = self.state().ticking.clone();
        if let Some(ticking) = ticking {
            ticking.await;
        }
        self.drain().await;
    }

    async fn mark_uncertain(self: Arc<Self>, ctx: Ctx) {
        let uncertain: Vec<_> = self.state().uncertain.values().cloned().collect();
        for job in uncertain {
            if let Err(error) = recovered(self.mark_unknown(&ctx, &job)).await {
                self.state().fail(&error);
                return;
            }
        }
    }
}
