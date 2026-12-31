//! The removal of the session's cached workspace, which may take longer than the control that asked for it is answered.

use std::sync::Arc;

use base::Result;
use cruntime::{DiscardHook, RuntimeError};
use ctx::Ctx;
use rt_task::{DiscardResult, Task};
use tokio::sync::watch::{self, Receiver};

use crate::runtime::fail;

/// A removal that runs to its own end, whoever waits for it, and keeps how it ended for a later control.
#[derive(Clone)]
pub(crate) struct Removal(Receiver<Option<Result<DiscardResult>>>);

impl Removal {
    /// Starts the removal, which ends with `ctx`.
    pub fn start(task: Arc<dyn Task>, ctx: Ctx, hook: Option<DiscardHook>) -> Removal {
        let (ended, removal) = watch::channel(None);
        tokio::spawn(async move {
            let result = task.discard(&ctx, hook).await;
            ended.send_replace(Some(result));
        });
        Removal(removal)
    }

    pub fn is_running(&self) -> bool {
        self.0.borrow().is_none() && self.0.has_changed().is_ok()
    }

    pub fn is_same(&self, other: &Removal) -> bool {
        self.0.same_channel(&other.0)
    }

    /// Waits for the removal's end. How one that panicked ended is unknown.
    pub async fn ended(&self) -> Result<DiscardResult> {
        let unknown = || Err(fail(RuntimeError::OutcomeUnknown));
        match self.0.clone().wait_for(Option::is_some).await {
            Ok(result) => result.clone().unwrap_or_else(unknown),
            Err(_) => unknown(),
        }
    }
}
