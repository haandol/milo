//! Work that runs again and again beside other work.

use std::time::Duration;

use base::Error;
use ctx::{CancelGuard, Ctx, Settled};

use crate::recovery::recovered;

/// Work that runs in a task of its own each time its wait passed, until it is stopped. Its runs never overlap. One that
/// panics is reported and the work is made again after its next wait.
pub(crate) struct Repeating {
    halt: CancelGuard,
    task: Settled<()>,
}

impl Repeating {
    /// Asks `next` for the wait before each run.
    pub(crate) fn start<Work>(
        next: impl Fn() -> Duration + Send + 'static,
        work: impl Fn() -> Work + Send + 'static,
        panicked: impl Fn(&Error) + Send + 'static,
    ) -> Repeating
    where
        Work: Future<Output = ()> + Send,
    {
        let (going, halt) = Ctx::background().with_cancel();
        let task = Settled::spawn(async move {
            while going.sleep(next()).await.is_ok() {
                let run = work();
                let run = async {
                    run.await;
                    Ok(())
                };
                if let Err(error) = recovered(run).await {
                    panicked(&error);
                }
            }
        });
        Repeating { halt, task }
    }

    /// Waits for a run in progress; no other begins.
    pub(crate) async fn stop(self) {
        self.halt.cancel();
        self.task.join().await;
    }
}
