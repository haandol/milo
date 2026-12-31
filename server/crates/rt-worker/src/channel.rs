//! How the worker's messages reach the task: one JSON document per line, in the order they were sent.

use rt_task::Message;
use tokio::io::AsyncWriteExt;
use tokio::net::unix::OwnedWriteHalf;
use tokio::sync::{mpsc, oneshot};

/// Sends messages to the task. They are queued without waiting for the task to read them; what can no longer reach it is
/// dropped.
#[derive(Clone)]
pub(crate) struct Outbox(mpsc::UnboundedSender<Line>);

/// A message as it is written.
pub(crate) struct Line {
    text: String,
    /// It goes with the line, once that was written or can no longer be.
    _written: Option<oneshot::Sender<()>>,
}

/// What [`write()`] takes its lines from.
pub(crate) type Queue = mpsc::UnboundedReceiver<Line>;

impl Outbox {
    pub fn new() -> (Outbox, Queue) {
        let (queue, queued) = mpsc::unbounded_channel();
        (Outbox(queue), queued)
    }

    pub fn send(&self, message: &Message) {
        self.queue(message, None);
    }

    /// Sends the message and waits until it was written or can no longer be.
    pub async fn deliver(&self, message: &Message) {
        let (written, gone) = oneshot::channel();
        self.queue(message, Some(written));
        // Nothing is ever sent on it: it only ends.
        let _ = gone.await;
    }

    fn queue(&self, message: &Message, written: Option<oneshot::Sender<()>>) {
        let text = jsjson::encode(message).expect("a message is written as JSON");
        // Without the channel nobody hears of it.
        let _ = self.0.send(Line { text: text + "\n", _written: written });
    }
}

/// Writes what is queued in order until the channel takes nothing more.
pub(crate) async fn write(mut channel: OwnedWriteHalf, mut queued: Queue) {
    while let Some(line) = queued.recv().await {
        if channel.write_all(line.text.as_bytes()).await.is_err() {
            return;
        }
    }
}
