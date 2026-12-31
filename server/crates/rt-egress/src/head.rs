//! The heads of HTTP/1 messages: the first line and the headers of a request or an answer.
//!
//! What a head leaves open to more than one reading is refused, so that the next server cannot read another message than
//! the one the proxy judged. No parser says why it refuses, because nobody is told.

use std::io;

use bytes::Bytes;
use http::StatusCode;
use tokio::io::AsyncRead;

use crate::body::Framing;
use crate::conn::Reader;
use crate::headers::{Headers, is_token};

/// How many bytes a request line and its headers may have.
const MAX_REQUEST_HEAD_BYTES: usize = 16 * 1024;

/// How many bytes the status line and the headers of an answer may have. Servers set no common limit; this one bounds what
/// the proxy holds of an answer.
const MAX_ANSWER_HEAD_BYTES: usize = 1024 * 1024;

pub(crate) const HTTP_1_1: Version = Version(1, 1);

/// A version of HTTP.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Version(u8, u8);

impl Version {
    pub fn parse(text: &[u8]) -> Option<Version> {
        match text.strip_prefix(b"HTTP/")? {
            [major @ b'0'..=b'9', b'.', minor @ b'0'..=b'9'] => Some(Version(major - b'0', minor - b'0')),
            _ => None,
        }
    }
}

/// The head of a request as it arrived: its lines, without their ends.
pub(crate) struct RequestHead {
    line: Bytes,
    fields: Vec<Bytes>,
}

impl RequestHead {
    /// Reads a head up to its blank line.
    pub async fn read<R: AsyncRead + Unpin>(reader: &mut Reader<R>) -> io::Result<RequestHead> {
        let line = reader.line(MAX_REQUEST_HEAD_BYTES).await?;
        let fields = read_fields(reader, MAX_REQUEST_HEAD_BYTES - line.len()).await?;
        Ok(RequestHead { line: without_line_end(&line), fields })
    }

    pub fn is_connect(&self) -> bool {
        self.line.starts_with(b"CONNECT ")
    }

    /// The destination a `CONNECT` request names.
    pub fn connect_target(&self) -> Option<&str> {
        let parts: Vec<_> = self.line()?.split(' ').collect();
        let [_, target, "HTTP/1.1" | "HTTP/1.0"] = parts[..] else { return None };
        Headers::parse(&self.fields).map(|_| target)
    }

    /// The request line. It is ASCII: an internationalized host arrives percent-encoded.
    fn line(&self) -> Option<&str> {
        std::str::from_utf8(&self.line).ok().filter(|line| line.is_ascii())
    }
}

/// A request other than `CONNECT`.
pub(crate) struct Request {
    pub method: String,
    /// The target as it was written.
    pub target: String,
    pub headers: Headers,
    /// None when the request has no body and states no length.
    pub body: Option<Framing>,
    version: Version,
}

impl Request {
    pub fn parse(head: &RequestHead) -> Option<Request> {
        let (method, rest) = head.line()?.split_once(' ')?;
        let (target, version) = rest.split_once(' ')?;
        let version = Version::parse(version.as_bytes())?;
        if method.is_empty() || !method.bytes().all(is_token) || uri::parse_request_uri(target).is_err() {
            return None;
        }
        let headers = Headers::parse(&head.fields)?;
        if headers.all("Host").len() > 1 {
            return None;
        }
        let body = Framing::stated(&headers, version).ok()?;
        Some(Request { method: method.to_owned(), target: target.to_owned(), headers, body, version })
    }

    /// Whether the client may send another request after this one.
    pub fn keeps_alive(&self) -> bool {
        self.version >= HTTP_1_1 && !self.headers.lists("Connection", "close")
    }

    /// Whether the request names no host although its version demands it.
    pub fn lacks_host(&self) -> bool {
        self.version >= HTTP_1_1 && self.headers.all("Host").is_empty()
    }
}

/// The head of the final answer to a request.
pub(crate) struct Answer {
    pub status: StatusCode,
    pub headers: Headers,
    /// None when the answer has no body.
    pub body: Option<Framing>,
}

impl Answer {
    /// Reads the answer to a request with `method`; the interim ones in front of it are skipped. A switch to another
    /// protocol is no answer.
    pub async fn read<R: AsyncRead + Unpin>(reader: &mut Reader<R>, method: &str) -> io::Result<Answer> {
        loop {
            let line = reader.line(MAX_ANSWER_HEAD_BYTES).await?;
            let (version, status) =
                parse_status_line(&without_line_end(&line)).ok_or(io::ErrorKind::InvalidData)?;
            let fields = read_fields(reader, MAX_ANSWER_HEAD_BYTES - line.len()).await?;
            let headers = Headers::parse(&fields).ok_or(io::ErrorKind::InvalidData)?;
            let framing = Framing::stated(&headers, version).map_err(|_| io::ErrorKind::InvalidData)?;
            if status == StatusCode::SWITCHING_PROTOCOLS {
                return Err(io::ErrorKind::InvalidData.into());
            }
            if status.is_informational() {
                continue;
            }
            let has_body =
                method != "HEAD" && status != StatusCode::NO_CONTENT && status != StatusCode::NOT_MODIFIED;
            let body = has_body.then(|| framing.unwrap_or(Framing::UntilClose));
            return Ok(Answer { status, headers, body });
        }
    }
}

fn parse_status_line(line: &[u8]) -> Option<(Version, StatusCode)> {
    let mut parts = line.split(|byte| *byte == b' ');
    let version = Version::parse(parts.next()?)?;
    let status = parts.find(|part| !part.is_empty())?;
    Some((version, StatusCode::from_bytes(status).ok()?))
}

/// The phrase that stands for a status in a status line.
pub(crate) fn reason(status: StatusCode) -> &'static str {
    status.canonical_reason().unwrap_or("unknown")
}

/// Reads the lines of a header block, without their ends, up to its blank line. They lie within `limit` bytes.
async fn read_fields<R: AsyncRead + Unpin>(reader: &mut Reader<R>, mut limit: usize) -> io::Result<Vec<Bytes>> {
    let mut fields = Vec::new();
    loop {
        let line = reader.line(limit).await?;
        limit -= line.len();
        let field = without_line_end(&line);
        if field.is_empty() {
            return Ok(fields);
        }
        fields.push(field);
    }
}

fn without_line_end(line: &Bytes) -> Bytes {
    let text = line.strip_suffix(b"\n").unwrap_or(line);
    line.slice_ref(text.strip_suffix(b"\r").unwrap_or(text))
}
