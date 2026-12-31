//! The timer that asks an execution to stop when its run's active-time allowance ends.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use base::Result;
use cstore::Run;
use ctx::{CancelGuard, Ctx};

use crate::{Execution, Runs, Stop};

/// The longest wait of one timer, in milliseconds.
#[doc(hidden)]
pub const MAX_TIMER_MS: f64 = 2_147_483_647.0;

/// An execution's allowance timer.
pub(crate) struct AllowanceTimer {
    runs: Arc<Runs>,
    execution: Arc<Execution>,
    /// Ends the wait of the timer that is set.
    armed: Mutex<Option<CancelGuard>>,
}

impl AllowanceTimer {
    pub(crate) fn new(runs: Arc<Runs>, execution: Arc<Execution>) -> AllowanceTimer {
        AllowanceTimer { runs, execution, armed: Mutex::default() }
    }

    /// Stops the timer; an arming under way arms nothing.
    pub(crate) fn clear(&self) {
        self.replace(None);
    }

    /// Sets the timer at the instant the run's allowance ends, the one the dispatcher judges too, so its grace counts from
    /// there even when a later step notices it. A long allowance is rechecked every [`MAX_TIMER_MS`] without reducing the
    /// frozen allowance; a recheck that fails stops the work.
    pub(crate) async fn arm(&self, ctx: &Ctx, run: &Run) -> Result<()> {
        let (armed, guard) = self.execution.signal.with_cancel();
        self.replace(Some(guard));
        let end = self.runs.allowance_end(ctx, run).await?;
        let (runs, execution) = (self.runs.clone(), self.execution.clone());
        tokio::spawn(wait_for_end(runs, execution, ctx.clone(), run.clone(), end, armed));
        Ok(())
    }

    fn replace(&self, guard: Option<CancelGuard>) {
        *self.armed.lock().unwrap_or_else(PoisonError::into_inner) = guard;
    }
}

/// Stops the execution at the end of its allowance, unless `armed` ends before.
async fn wait_for_end(runs: Arc<Runs>, execution: Arc<Execution>, ctx: Ctx, run: Run, mut end: f64, armed: Ctx) {
    loop {
        let left = end - runs.now();
        let wait = js::max(1.0, js::min(MAX_TIMER_MS, left));
        if armed.sleep(Duration::from_millis(wait.ceil() as u64)).await.is_err() {
            return;
        }
        if left <= MAX_TIMER_MS {
            return execution.abort(Stop { since: js::min(end, runs.now()) });
        }
        let Ok(rechecked) = runs.allowance_end(&ctx, &run).await else {
            // A timer cleared meanwhile stops nothing.
            if !armed.is_ended() {
                execution.cancel();
            }
            return;
        };
        end = rechecked;
    }
}
