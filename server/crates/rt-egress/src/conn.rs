//! Connections that close when they carry no data for a while.

use std::io;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bytes::{Buf, Bytes, BytesMut};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::Instant;

#[cfg(test)]
#[path = "conn_tests.rs"]
mod tests;

/// How much is read at once.
const READ_BYTES: usize = 16 * 1024;

/// When a connection last moved data, in either direction.
pub(crate) struct Activity {
    timeout: Duration,
    last: Mutex<Instant>,
}

impl Activity {
    fn touch(&self) {
        *self.last.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now();
    }

    /// Waits until neither a read nor a write moved data for the idle timeout.
    pub async fn idle(&self) {
        loop {
            let last = *self.last.lock().unwrap_or_else(PoisonError::into_inner);
            if last.elapsed() >= self.timeout {
                return;
            }
            tokio::time::sleep_until(last + self.timeout).await;
        }
    }
}

/// Both directions of a connection, over the halves of its borrowed stream: an owned half that is dropped would end its
/// direction.
pub(crate) struct Connection<R, W> {
    pub reader: Reader<R>,
    pub writer: Writer<W>,
    pub activity: Arc<Activity>,
}

impl<R, W> Connection<R, W> {
    pub fn new((reading, writing): (R, W), idle_timeout: Duration) -> Connection<R, W> {
        let activity = Arc::new(Activity { timeout: idle_timeout, last: Mutex::new(Instant::now()) });
        Connection {
            reader: Reader { stream: reading, buffer: BytesMut::new(), activity: activity.clone() },
            writer: Writer { stream: writing, activity: activity.clone() },
            activity,
        }
    }
}

/// The direction a connection is read in. A read fails when the connection is idle.
pub(crate) struct Reader<R> {
    stream: R,
    /// What was read and not taken yet.
    buffer: BytesMut,
    activity: Arc<Activity>,
}

impl<R: AsyncRead + Unpin> Reader<R> {
    /// Reads more into the buffer; false at the end of the stream.
    async fn fill(&mut self) -> io::Result<bool> {
        self.buffer.reserve(READ_BYTES);
        let read = tokio::select! {
            biased;
            read = self.stream.read_buf(&mut self.buffer) => read?,
            () = self.activity.idle() => return Err(io::ErrorKind::TimedOut.into()),
        };
        if read > 0 {
            self.activity.touch();
        }
        Ok(read > 0)
    }

    /// Waits until something can be taken; false when the stream ends instead.
    pub async fn ready(&mut self) -> io::Result<bool> {
        Ok(!self.buffer.is_empty() || self.fill().await?)
    }

    /// Takes the next `limit` bytes or fewer, as they arrive; none at the end of the stream.
    pub async fn piece(&mut self, limit: u64) -> io::Result<Bytes> {
        self.ready().await?;
        let length = usize::try_from(limit).unwrap_or(usize::MAX).min(self.buffer.len());
        Ok(self.buffer.split_to(length).freeze())
    }

    /// Takes the next line with its line feed, which lies within `limit` bytes.
    pub async fn line(&mut self, limit: usize) -> io::Result<Bytes> {
        let mut searched = 0;
        loop {
            let end = self.buffer.iter().skip(searched).position(|byte| *byte == b'\n').map(|at| searched + at + 1);
            searched = self.buffer.len();
            match end {
                Some(end) if end <= limit => return Ok(self.buffer.split_to(end).freeze()),
                None if searched < limit => {}
                _ => return Err(io::ErrorKind::InvalidData.into()),
            }
            if !self.fill().await? {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
        }
    }
}

/// The direction a connection is written in.
pub(crate) struct Writer<W> {
    stream: W,
    activity: Arc<Activity>,
}

impl<W: AsyncWrite + Unpin> Writer<W> {
    pub async fn write(&mut self, mut data: impl Buf) -> io::Result<()> {
        self.activity.touch();
        while data.has_remaining() {
            if self.stream.write_buf(&mut data).await? == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            self.activity.touch();
        }
        Ok(())
    }

    /// Ends this direction only: the other side reads the end of the stream and may still answer.
    pub async fn finish(&mut self) -> io::Result<()> {
        self.stream.shutdown().await
    }
}
