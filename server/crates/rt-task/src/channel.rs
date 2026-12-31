//! The worker's channel: a Unix stream socket the worker inherits as descriptor [`CHANNEL_FD`], with one JSON document
//! per line in each direction. That is Node's IPC channel with JSON serialization, so a Node worker speaks it too.
//! Closing it is a disconnect.

use std::os::fd::RawFd;
use std::os::unix::net::UnixStream as StdStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use base::Result;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::mpsc;
use tokio::task::{JoinSet, spawn_blocking};

use crate::{InvalidMessage, Message, Order};

/// The worker's descriptor for the channel.
pub const CHANNEL_FD: RawFd = 3;

/// Names the channel's descriptor in the worker's environment, as Node reads it.
pub const CHANNEL_VARIABLE: &str = "NODE_CHANNEL_FD";

/// Names the channel's serialization in the worker's environment, as Node reads it.
pub const SERIALIZATION_VARIABLE: &str = "NODE_CHANNEL_SERIALIZATION_MODE";

/// Bounds one message of the worker's: a round's result is at most the output document's size, with room for its
/// envelope.
const MAX_LINE_BYTES: usize = cruntime::OUTPUT_MAX_BYTES + (1 << 20);

/// Reads the next line without its newline; None at the channel's end, where a line without one is no message. A line
/// longer than `limit` is skipped and answered as an empty one, which is no valid message.
pub async fn read_line(reader: &mut (impl AsyncBufRead + Unpin), limit: usize) -> Option<Vec<u8>> {
    let mut line = Vec::new();
    let mut overflow = false;
    loop {
        let chunk = reader.fill_buf().await.ok().filter(|chunk| !chunk.is_empty())?;
        let end = chunk.iter().position(|byte| *byte == b'\n');
        let part = &chunk[..end.unwrap_or(chunk.len())];
        overflow |= line.len() + part.len() > limit;
        if overflow {
            line = Vec::new();
        } else {
            line.extend_from_slice(part);
        }
        let read = part.len() + usize::from(end.is_some());
        reader.consume(read);
        if end.is_some() {
            return Some(line);
        }
    }
}

/// The task's end of a worker's channel. Dropping it is the disconnect: nothing queued is sent after it.
pub(crate) struct Channel {
    pub orders: Orders,
    /// The worker's messages in order; it ends with the channel.
    pub messages: mpsc::Receiver<Result<Message, InvalidMessage>>,
    /// Tells of each required order that could not reach the worker.
    pub lost: mpsc::UnboundedReceiver<()>,
    /// The reader and the writer, which end with this.
    _ends: JoinSet<()>,
}

/// Sends orders to the worker. They are queued and written in order without waiting for the worker to read them.
#[derive(Clone)]
pub(crate) struct Orders {
    connected: Arc<AtomicBool>,
    queue: mpsc::UnboundedSender<Line>,
    lost: mpsc::UnboundedSender<()>,
}

/// An order as it is written.
struct Line {
    text: String,
    required: bool,
}

impl Channel {
    pub fn new(stream: StdStream) -> Result<Channel> {
        stream.set_nonblocking(true)?;
        let (read, write) = UnixStream::from_std(stream)?.into_split();
        let connected = Arc::new(AtomicBool::new(true));
        let (queue, queued) = mpsc::unbounded_channel();
        let (deliver, messages) = mpsc::channel(1);
        let (report, lost) = mpsc::unbounded_channel();
        let mut ends = JoinSet::new();
        ends.spawn(receive(read, deliver, connected.clone()));
        ends.spawn(transmit(write, queued, report.clone()));
        Ok(Channel { orders: Orders { connected, queue, lost: report }, messages, lost, _ends: ends })
    }
}

impl Orders {
    /// Whether the worker still holds its end of the channel, as far as it was read.
    pub fn connected(&self) -> bool {
        self.connected.load(Ordering::Acquire)
    }

    /// Queues an order. The loss of a required one is reported, whether it is known here or only once it is written.
    pub fn send(&self, order: &Order) {
        let required = order.required();
        let queued = self.connected()
            && jsjson::encode(order)
                .is_ok_and(|text| self.queue.send(Line { text: text + "\n", required }).is_ok());
        if !queued && required {
            // Whoever would hear of it is gone.
            let _ = self.lost.send(());
        }
    }
}

/// Delivers what the worker sends until the channel ends.
async fn receive(
    read: OwnedReadHalf,
    deliver: mpsc::Sender<Result<Message, InvalidMessage>>,
    connected: Arc<AtomicBool>,
) {
    let mut reader = BufReader::with_capacity(64 * 1024, read);
    while let Some(line) = read_line(&mut reader, MAX_LINE_BYTES).await {
        // A result may take seconds to read and check, which must not hold up what else runs on this thread.
        let message = spawn_blocking(move || Message::parse(&line)).await.unwrap_or(Err(InvalidMessage));
        if let Some(message) = message.transpose()
            && deliver.send(message).await.is_err()
        {
            return;
        }
    }
    connected.store(false, Ordering::Release);
}

/// Writes what is queued in order.
async fn transmit(
    mut write: OwnedWriteHalf,
    mut queued: mpsc::UnboundedReceiver<Line>,
    lost: mpsc::UnboundedSender<()>,
) {
    while let Some(line) = queued.recv().await {
        if write.write_all(line.text.as_bytes()).await.is_err() && line.required {
            let _ = lost.send(());
        }
    }
}
