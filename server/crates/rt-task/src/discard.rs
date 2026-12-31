//! A cached workspace's removal in a worker process.

use std::sync::Arc;
use std::time::Duration;

use base::Result;
use cruntime::{DiscardHook, Nullable, RuntimeError};
use ctx::Ctx;
use rt_process::RuntimeFailure;
use tokio::time::{Instant, sleep_until};

use crate::worker::{Event, Worker};
use crate::{DiscardResult, Message, Options};

/// Removes the workspace in a worker that has until `limit` for it. Anything but the one answer of a worker that then
/// ended normally is an unknown outcome, and the end of what may still run: the worker is killed as it is dropped.
pub(crate) async fn discard(
    ctx: Ctx,
    options: Arc<Options>,
    hook: Option<DiscardHook>,
    limit: Duration,
) -> Result<DiscardResult> {
    const UNKNOWN: RuntimeFailure = RuntimeFailure(RuntimeError::OutcomeUnknown);
    let mut worker = Worker::start(&options.worker).map_err(|error| UNKNOWN.caused_by(error))?;
    let deadline = Instant::now() + limit;
    let mut booted = false;
    let mut reported = None;
    loop {
        let event = tokio::select! {
            biased;
            _ = ctx.done() => return Err(UNKNOWN.into()),
            () = sleep_until(deadline) => return Err(UNKNOWN.into()),
            event = worker.next() => event,
        };
        match event {
            Event::Message(Ok(Message::Boot)) if !booted => {
                booted = true;
                worker.send(&options.launch(None, Nullable::or_null(hook.as_ref())));
            }
            Event::Message(Ok(Message::Discarded(result))) if booted && reported.is_none() => {
                reported = Some(result);
            }
            Event::Ended(true) => return reported.ok_or(UNKNOWN.into()),
            _ => return Err(UNKNOWN.into()),
        }
    }
}
