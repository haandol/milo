//! The time an execution may take.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use base::Result;
use ctx::{CancelGuard, Ctx};
use domain::{Code, ensure};
use tokio::task::AbortHandle;

use crate::MAX_ACTIVE_MS;

/// An allowance the runtime can run: finite and positive (`budget_exhausted` otherwise) and at most [`MAX_ACTIVE_MS`]
/// (`not_ready` otherwise).
pub fn budget(remaining_ms: f64) -> Result<f64> {
    ensure(remaining_ms.is_finite() && remaining_ms > 0.0, Code::BudgetExhausted)?;
    ensure(remaining_ms <= MAX_ACTIVE_MS as f64, Code::NotReady)?;
    Ok(remaining_ms)
}

/// A call's context that also ends once its allowance ran out. The allowance is known only after some of the work under
/// it was done, so the clock starts later than the context.
pub struct Deadline {
    pub ctx: Ctx,
    guard: Arc<CancelGuard>,
    has_expired: Arc<AtomicBool>,
    alarm: Option<AbortHandle>,
}

impl Deadline {
    pub fn new(outer: &Ctx) -> Deadline {
        let (ctx, guard) = outer.with_cancel();
        Deadline { ctx, guard: Arc::new(guard), has_expired: Arc::default(), alarm: None }
    }

    /// Starts the clock of a [`budget`].
    pub fn start(&mut self, allowance_ms: f64) {
        let (guard, has_expired) = (self.guard.clone(), self.has_expired.clone());
        let allowance = Duration::from_secs_f64(allowance_ms / 1000.0);
        let alarm = tokio::spawn(async move {
            tokio::time::sleep(allowance).await;
            has_expired.store(true, Ordering::Release);
            guard.cancel();
        });
        self.alarm = Some(alarm.abort_handle());
    }

    /// Stops the clock and ends the context. Answers whether the allowance ran out before.
    pub fn stop(self) -> bool {
        self.has_expired.load(Ordering::Acquire)
    }
}

impl Drop for Deadline {
    fn drop(&mut self) {
        if let Some(alarm) = &self.alarm {
            alarm.abort();
        }
        self.guard.cancel();
    }
}
