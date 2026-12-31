//! The worker's side of its channel from its boot to its end.

use std::pin::pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ctx::{CancelGuard, Ctx, Settled};
use jsjson::Object;
use rt_process::spawn_apart;
use rt_process::watch::Watch;
use rt_task::{Message, read_line};
use tokio::io::{AsyncBufRead, BufReader};
use tokio::net::UnixStream;
use tokio::sync::oneshot;

use crate::channel::{Outbox, write};
use crate::operation::operate;
use crate::order::{Order, is_loopback_gateway};

/// Bounds one message of the task's: a launch carries at most the input document, with room for its envelope. A longer
/// line is skipped.
const MAX_LINE_BYTES: usize = cruntime::INPUT_MAX_BYTES + (1 << 20);

/// How often at most the work's model output is reported to the task.
const MODEL_REPORT_INTERVAL: Duration = Duration::from_secs(1);

/// Speaks the worker's side of the channel until the worker is done: when the channel ends before a launch, or once the
/// launched operation ended. The channel is closed then. The end of `ctx`, a termination signal, stops the work as a
/// cancel order does; the worker still answers a launch that comes after it.
pub async fn serve(ctx: &Ctx, channel: UnixStream) {
    let (read, transmit) = channel.into_split();
    let (outbox, queued) = Outbox::new();
    let writer = tokio::spawn(write(transmit, queued));
    let worker = Arc::new(Worker::new(ctx, outbox));
    worker.outbox.deliver(&Message::Boot).await;
    converse(&worker, &mut BufReader::with_capacity(64 * 1024, read)).await;
    writer.abort();
    // Its half of the channel is closed once it is gone.
    let _ = writer.await;
}

/// Follows the task's orders until the channel ends and the operation, if one was launched, ended too.
async fn converse(worker: &Arc<Worker>, channel: &mut (impl AsyncBufRead + Unpin)) {
    let launch = loop {
        let Some(line) = read_line(channel, MAX_LINE_BYTES).await else { return };
        if let Some(launch) = worker.follow(&line) {
            break launch;
        }
    };
    // The operation reads and writes whole workspaces, and the worker hears its orders meanwhile.
    let mut operation = pin!(Settled::of(spawn_apart(operate(worker.clone(), launch))).join());
    loop {
        tokio::select! {
            biased;
            () = &mut operation => return,
            line = read_line(channel, MAX_LINE_BYTES) => match line {
                // Only the first launch counts.
                Some(line) => _ = worker.follow(&line),
                None => break,
            },
        }
    }
    // The channel's end is a disconnect: the work stops and nothing more reaches the task.
    worker.stop.cancel();
    operation.await;
}

/// One worker's state.
pub(crate) struct Worker {
    /// What the operation runs under, and what ends it.
    pub work: Ctx,
    pub stop: CancelGuard,
    /// The work's model processes report their quiet time here; a stall order stops the one that waits.
    pub watch: Watch,
    pub outbox: Outbox,
    /// Where the gateway goes once the work waits for it. One that comes before is dropped, and so is a second one.
    gateway: Mutex<Option<oneshot::Sender<String>>>,
}

impl Worker {
    pub fn new(ctx: &Ctx, outbox: Outbox) -> Worker {
        let (work, stop) = ctx.with_cancel();
        let report = outbox.clone();
        let watch = Watch::reported(move |event| report.send(&Message::Model { event }), MODEL_REPORT_INTERVAL);
        Worker { work, stop, watch, outbox, gateway: Mutex::default() }
    }

    fn waiting(&self) -> MutexGuard<'_, Option<oneshot::Sender<String>>> {
        self.gateway.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Answers where the gateway arrives from now on.
    pub fn expect_gateway(&self) -> oneshot::Receiver<String> {
        let (answer, gateway) = oneshot::channel();
        *self.waiting() = Some(answer);
        gateway
    }

    /// Follows one line of the task's and answers the launch it is, if it is one.
    pub fn follow(&self, line: &[u8]) -> Option<Object> {
        match Order::read(line)? {
            Order::Launch(launch) => return Some(launch),
            Order::Run { base_url } if is_loopback_gateway(&base_url) => {
                if let Some(work) = self.waiting().take() {
                    // Work that ended meanwhile needs none.
                    let _ = work.send(base_url);
                }
            }
            Order::Run { .. } | Order::Cancel => self.stop.cancel(),
            Order::Stall { quiet } => _ = self.watch.stall(quiet),
        }
        None
    }
}
