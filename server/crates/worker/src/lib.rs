//! The controller of a local installation: one leased process that executes admitted work and the periodic pass of the
//! control loop, for `bun run dev` and the local Compose stack.
//!
//! On AWS nothing resident runs: the dispatcher pass and each run's conductor steps are Lambda functions. So it does not
//! start in Lambda.
//!
//! The process ends when its controller stops, so that a lost lease or a failed step is seen.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base::Result;
use control::Worker;
use ctx::Settled;

/// How often the process looks whether its controller stopped.
const STATUS_EVERY: Duration = Duration::from_secs(1);
/// How long a worker that is told to stop may take to close; the process then ends without it.
const CLOSE_LIMIT: Duration = Duration::from_secs(30);

/// A controller that was started.
#[async_trait]
pub trait Controller: Send + Sync + 'static {
    /// Whether it stopped for good, having lost its lease or failed a step.
    fn is_stopped(&self) -> bool;

    /// Stops it and waits until its work is settled.
    async fn close(&self);
}

#[async_trait]
impl Controller for Worker {
    fn is_stopped(&self) -> bool {
        Worker::is_stopped(self)
    }

    async fn close(&self) {
        Worker::close(self).await;
    }
}

/// Why a worker did not end well.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// It could not start. The cause may hold a detail of the environment or of a provider, so it is not told.
    NotStarted,
    Stopped,
    /// It was told to stop and did not close in time.
    NotClosed,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Failure::NotStarted => "Worker startup failed.",
            Failure::Stopped => "The worker's controller stopped.",
            Failure::NotClosed => "The worker did not close in time.",
        })
    }
}

/// Runs the controller until `stop` is over, and then closes it, or until it stops by itself.
pub async fn run(
    start: impl Future<Output = Result<impl Controller>>,
    stop: impl Future<Output = ()>,
) -> Result<(), Failure> {
    let controller = Arc::new(start.await.map_err(|_| Failure::NotStarted)?);
    let stops = async {
        let mut looks = tokio::time::interval(STATUS_EVERY);
        while !controller.is_stopped() {
            looks.tick().await;
        }
    };
    let is_told = tokio::select! {
        () = stop => true,
        () = stops => false,
    };
    let closing = controller.clone();
    let closed = Settled::spawn(async move { closing.close().await }).join();
    if !is_told {
        closed.await;
        return Err(Failure::Stopped);
    }
    tokio::time::timeout(CLOSE_LIMIT, closed).await.map_err(|_| Failure::NotClosed)
}
