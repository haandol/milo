//! The body of an answer, as it arrives.

use std::fmt;
use std::io::Write;
use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::{Bytes, BytesMut};
use flate2::write::MultiGzDecoder;
use futures::{TryStreamExt, stream};
use http_body::{Frame, SizeHint};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full, StreamBody};

/// The bytes of an answer. They are read from the connection as they are asked for; dropping a body that was not read to
/// its end closes the connection.
pub struct Body(BoxBody<Bytes, base::Shared>);

/// Why a body was not read.
#[derive(Clone, Debug)]
pub enum ReadError {
    /// It is longer than the caller takes.
    TooLarge,
    /// The connection ended before the body did, or the body is not encoded as its answer states.
    Broken(base::Shared),
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReadError::TooLarge => f.write_str("an answer that is too large"),
            ReadError::Broken(cause) => write!(f, "an answer that broke off: {cause}"),
        }
    }
}

impl std::error::Error for ReadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ReadError::TooLarge => None,
            ReadError::Broken(cause) => Some(cause),
        }
    }
}

impl Body {
    pub fn new<B>(body: B) -> Body
    where
        B: http_body::Body<Data = Bytes, Error: Into<base::Error>> + Send + Sync + 'static,
    {
        Body(body.map_err(|error| error.into().into_std()).boxed())
    }

    pub fn empty() -> Body {
        Body::from(Bytes::new())
    }

    /// The next bytes that arrive; None at the end.
    pub async fn chunk(&mut self) -> base::Result<Option<Bytes>> {
        while let Some(frame) = self.0.frame().await.transpose()? {
            // Trailers say nothing the server asks for.
            if let Ok(chunk) = frame.into_data()
                && !chunk.is_empty()
            {
                return Ok(Some(chunk));
            }
        }
        Ok(None)
    }

    /// The whole body, of at most `limit` bytes. Reading stops at the first byte beyond them.
    pub async fn read_all(mut self, limit: usize) -> Result<Bytes, ReadError> {
        let mut read = BytesMut::new();
        while let Some(chunk) = self.chunk().await.map_err(|error| ReadError::Broken(error.into_std()))? {
            if chunk.len() > limit - read.len() {
                return Err(ReadError::TooLarge);
            }
            read.extend_from_slice(&chunk);
        }
        Ok(read.freeze())
    }

    /// The decompressed body of this one, which is in gzip format.
    pub(crate) fn gunzip(self) -> Body {
        /// The compressed bytes decoded at once. Each can stand for a thousand bytes, and a reader that has enough stops
        /// before the next.
        const STEP: usize = 4096;

        let state = (self, Bytes::new(), None::<MultiGzDecoder<Vec<u8>>>);
        let decoded = stream::try_unfold(state, |(mut body, mut compressed, mut decoder)| async move {
            loop {
                if compressed.is_empty() {
                    let Some(chunk) = body.chunk().await? else {
                        let Some(mut last) = decoder.take() else { return Ok(None) };
                        last.try_finish()?;
                        let rest = std::mem::take(last.get_mut());
                        return Ok(Some((Bytes::from(rest), (body, compressed, None))));
                    };
                    compressed = chunk;
                }
                let step = compressed.split_to(compressed.len().min(STEP));
                let open = decoder.get_or_insert_with(|| MultiGzDecoder::new(Vec::new()));
                open.write_all(&step)?;
                open.flush()?;
                let part = std::mem::take(open.get_mut());
                if !part.is_empty() {
                    return Ok::<_, base::Error>(Some((Bytes::from(part), (body, compressed, decoder))));
                }
            }
        });
        Body::new(StreamBody::new(decoded.map_ok(Frame::data)))
    }
}

impl<T: Into<Bytes>> From<T> for Body {
    fn from(bytes: T) -> Body {
        Body::new(Full::new(bytes.into()).map_err(|never| match never {}))
    }
}

impl http_body::Body for Body {
    type Data = Bytes;
    type Error = base::Shared;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, base::Shared>>> {
        Pin::new(&mut self.0).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.0.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.0.size_hint()
    }
}

impl fmt::Debug for Body {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Body")
    }
}
