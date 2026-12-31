//! The bodies of HTTP/1 messages, relayed as they arrive.

use std::io;

use bytes::{Buf, Bytes};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::conn::{Reader, Writer};
use crate::head::{HTTP_1_1, Version};
use crate::headers::{Headers, trimmed, trimmed_end};

#[cfg(test)]
#[path = "body_tests.rs"]
mod tests;

/// How many bytes the length of a chunk and its extensions may have.
const MAX_CHUNK_LINE_BYTES: usize = 4096;

/// How many bytes the fields behind the last chunk may have.
const MAX_TRAILER_BYTES: usize = 16 * 1024;

/// How many bytes of a chunked body may be no data beyond what chunks of ordinary size need.
const MAX_CHUNK_OVERHEAD_BYTES: u64 = 16 * 1024;

/// How a message delimits its body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Framing {
    Length(u64),
    Chunked,
    UntilClose,
}

impl Framing {
    /// What the headers of a message with `version` state; None when they do not say. Chunks win over a length, which
    /// must be valid nevertheless.
    pub fn stated(headers: &Headers, version: Version) -> Result<Option<Framing>, Ambiguous> {
        let length = match headers.all("Content-Length") {
            [] => None,
            [length, others @ ..] if others.iter().all(|other| trimmed(other) == trimmed(length)) => {
                Some(parse_length(trimmed(length)).ok_or(Ambiguous)?)
            }
            _ => return Err(Ambiguous),
        };
        let chunked = match headers.all("Transfer-Encoding") {
            [] => false,
            // An older version does not know the header.
            _ if version < HTTP_1_1 => false,
            [encoding] if encoding.eq_ignore_ascii_case(b"chunked") => true,
            _ => return Err(Ambiguous),
        };
        if !chunked {
            return Ok(length.map(Framing::Length));
        }
        let reframes = |name: String| matches!(name.as_str(), "transfer-encoding" | "trailer" | "content-length");
        if headers.elements("Trailer").any(reframes) { Err(Ambiguous) } else { Ok(Some(Framing::Chunked)) }
    }
}

/// The headers of a message leave open where its body ends.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Ambiguous;

/// Reads a length that a signed number of 64 bits holds, as every server can.
fn parse_length(text: &[u8]) -> Option<u64> {
    let digits = std::str::from_utf8(text).ok().filter(|text| text.bytes().all(|byte| byte.is_ascii_digit()))?;
    digits.parse::<i64>().ok()?.try_into().ok()
}

/// A body that is read as it arrives.
pub(crate) struct Body<'a, R> {
    reader: &'a mut Reader<R>,
    rest: Rest,
}

/// What is left of a body.
enum Rest {
    Length(u64),
    Chunks(Chunks),
    UntilClose,
}

/// Where the reader is in a chunked body.
#[derive(Default)]
struct Chunks {
    /// How much of the current chunk is left.
    left: u64,
    /// Whether the line end after the data of a chunk comes next.
    behind_data: bool,
    /// How many bytes that are no data were read beyond those granted for the data. A sender of single bytes needs five
    /// for each; a sender of long chunk extensions keeps the proxy busy without sending anything.
    excess: u64,
}

impl<R: AsyncRead + Unpin> Body<'_, R> {
    pub fn new(reader: &mut Reader<R>, framing: Framing) -> Body<'_, R> {
        let rest = match framing {
            Framing::Length(length) => Rest::Length(length),
            Framing::Chunked => Rest::Chunks(Chunks::default()),
            Framing::UntilClose => Rest::UntilClose,
        };
        Body { reader, rest }
    }

    /// The next piece of the body; None when it was read completely. A body that ends early is an error.
    async fn next(&mut self) -> io::Result<Option<Bytes>> {
        let left = match &mut self.rest {
            Rest::UntilClose => {
                let piece = self.reader.piece(u64::MAX).await?;
                return Ok(Some(piece).filter(|piece| !piece.is_empty()));
            }
            Rest::Length(left) => left,
            Rest::Chunks(chunks) => {
                if chunks.left == 0 {
                    chunks.begin(self.reader).await?;
                }
                &mut chunks.left
            }
        };
        if *left == 0 {
            return Ok(None);
        }
        let piece = self.reader.piece(*left).await?;
        if piece.is_empty() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        *left -= piece.len() as u64;
        Ok(Some(piece))
    }

    /// Relays the body to `writer`, as chunks when `chunked` and as it is otherwise.
    pub async fn relay<W: AsyncWrite + Unpin>(mut self, writer: &mut Writer<W>, chunked: bool) -> io::Result<()> {
        while let Some(piece) = self.next().await? {
            if chunked {
                let length = Bytes::from(format!("{:x}\r\n", piece.len()));
                writer.write(length.chain(piece).chain(&b"\r\n"[..])).await?;
            } else {
                writer.write(piece).await?;
            }
        }
        if chunked {
            writer.write(&b"0\r\n\r\n"[..]).await?;
        }
        Ok(())
    }
}

impl Chunks {
    /// Reads up to the data of the next chunk. After the last chunk, the trailer is read too and nothing is left.
    async fn begin<R: AsyncRead + Unpin>(&mut self, reader: &mut Reader<R>) -> io::Result<()> {
        if self.behind_data && !read_chunk_line(reader, 2).await?.is_empty() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let line = read_chunk_line(reader, MAX_CHUNK_LINE_BYTES).await?;
        self.left = parse_chunk_length(&line).ok_or(io::ErrorKind::InvalidData)?;
        self.behind_data = true;
        if self.left == 0 {
            return skip_trailer(reader).await;
        }
        let granted = self.left.saturating_mul(2).saturating_add(16);
        self.excess = (self.excess + line.len() as u64 + 2).saturating_sub(granted);
        if self.excess > MAX_CHUNK_OVERHEAD_BYTES {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(())
    }
}

/// Reads a line between the data of chunks, without its end. Unlike in a head, only CRLF ends a line here.
async fn read_chunk_line<R: AsyncRead + Unpin>(reader: &mut Reader<R>, limit: usize) -> io::Result<Bytes> {
    let line = reader.line(limit).await?;
    match line.strip_suffix(b"\r\n") {
        Some(text) if !text.contains(&b'\r') => Ok(line.slice_ref(text)),
        _ => Err(io::ErrorKind::InvalidData.into()),
    }
}

/// Reads `<hexadecimal>[;<extensions>]`.
fn parse_chunk_length(line: &[u8]) -> Option<u64> {
    let length = trimmed_end(line).split(|byte| *byte == b';').next()?;
    if !(1..=16).contains(&length.len()) || !length.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    u64::from_str_radix(std::str::from_utf8(length).ok()?, 16).ok()
}

/// Reads the fields behind the last chunk. They are checked and dropped: the proxy states no trailer.
async fn skip_trailer<R: AsyncRead + Unpin>(reader: &mut Reader<R>) -> io::Result<()> {
    let mut fields = Vec::new();
    let mut limit = MAX_TRAILER_BYTES;
    loop {
        let field = read_chunk_line(reader, limit).await?;
        if field.is_empty() {
            return Headers::parse(&fields).map(drop).ok_or(io::ErrorKind::InvalidData.into());
        }
        limit -= field.len() + 2;
        fields.push(field);
    }
}
