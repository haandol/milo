//! Plain http: requests for an absolute URI, relayed to a public destination, and their answers.

use std::pin::pin;
use std::time::{Duration, SystemTime};

use http::StatusCode;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::address::Host;
use crate::body::{Body, Framing};
use crate::conn::{Connection, Reader, Writer};
use crate::head::{Answer, Request, reason};
use crate::network::PublicNetwork;
use crate::proxy::{Client, Ending, KEEP_ALIVE_TIMEOUT};
use crate::tunnel::parse_port;

#[cfg(test)]
#[path = "forward_tests.rs"]
mod tests;

/// Relays a request to its destination and the answer back. Whether the client connection can carry another request.
pub(crate) async fn forward(
    client: &mut Client<'_>,
    request: &Request,
    network: &PublicNetwork,
    idle_timeout: Duration,
) -> Result<bool, Ending> {
    if request.headers.first("Upgrade").is_some() && request.headers.lists("Connection", "upgrade") {
        return Err(Ending::Refused(StatusCode::NOT_IMPLEMENTED));
    }
    if request.lacks_host() {
        return Err(Ending::Refused(StatusCode::BAD_REQUEST));
    }
    if let Some(expected) = request.headers.first("Expect") {
        if !expected.eq_ignore_ascii_case(b"100-continue") {
            return Err(Ending::Refused(StatusCode::EXPECTATION_FAILED));
        }
        client.writer.write(&b"HTTP/1.1 100 Continue\r\n\r\n"[..]).await?;
    }
    let destination = Destination::parse(&request.target).ok_or(Ending::Refused(StatusCode::BAD_REQUEST))?;
    let mut stream = network.connect(&destination.host, destination.port).await?;
    let mut remote = Connection::new(stream.split(), idle_timeout);

    // The answer may come before the body is sent, and is relayed then.
    let mut sending = pin!(send(&mut client.reader, &mut remote.writer, request, &destination));
    let mut answering = pin!(relay_answer(&mut remote.reader, &mut client.writer, request));
    let mut sent = None;
    let keeps_alive = loop {
        tokio::select! {
            biased;
            result = &mut sending, if sent.is_none() => sent = Some(result.is_ok()),
            result = &mut answering => break result?,
        }
    };
    // Another request may follow only behind a body that was read completely. One that still arrives ends with the
    // connection instead.
    Ok(keeps_alive && sent == Some(true))
}

/// Where an absolute http URI leads.
#[derive(Debug, PartialEq, Eq)]
struct Destination {
    host: Host,
    port: u16,
    /// The path and the query.
    path: String,
}

impl Destination {
    /// Reads the target of a request. HTTPS, credentials, invalid hosts and invalid ports are refused because the proxy
    /// cannot vet them or would have to originate the connection itself.
    fn parse(target: &str) -> Option<Destination> {
        let url = uri::parse(target).ok()?;
        if url.scheme() != "http" || !url.opaque().is_empty() || url.user().is_some_and(|user| !user.is_empty()) {
            return None;
        }
        let port = if url.port().is_empty() { 80 } else { parse_port(url.port())? };
        let hostname = url.hostname();
        let host =
            if hostname.contains(':') { Host::of_url(&format!("[{hostname}]")) } else { Host::of_url(&hostname) };
        let mut path = remove_dot_segments(&url.escaped_path());
        if !url.raw_query().is_empty() {
            path = path + "?" + url.raw_query();
        }
        Some(Destination { host: host?, port, path })
    }

    /// The value of the `Host` header.
    fn authority(&self) -> String {
        match self.port {
            80 => self.host.to_string(),
            port => format!("{}:{port}", self.host),
        }
    }
}

/// Resolves the `.` and `..` segments of a path, percent-encoded ones too. An empty path is `/`.
fn remove_dot_segments(path: &str) -> String {
    let mut kept = Vec::new();
    let mut segments = path.strip_prefix('/').unwrap_or(path).split('/').peekable();
    while let Some(segment) = segments.next() {
        match segment.to_ascii_lowercase().replace("%2e", ".").as_str() {
            "." => {}
            ".." => drop(kept.pop()),
            _ => {
                kept.push(segment);
                continue;
            }
        }
        // A path that ends in such a segment ends in a slash.
        if segments.peek().is_none() {
            kept.push("");
        }
    }
    format!("/{}", kept.join("/"))
}

/// Sends the request with its body to its destination, which is asked to close the connection behind its answer.
async fn send<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    client: &mut Reader<R>,
    remote: &mut Writer<W>,
    request: &Request,
    destination: &Destination,
) -> Result<(), Ending> {
    let line = format!("{} {} HTTP/1.1\r\nHost: {}\r\n", request.method, destination.path, destination.authority());
    let mut head = line.into_bytes();
    request.headers.forwarded().write(&mut head);
    match request.body {
        Some(Framing::Length(length)) => head.extend_from_slice(format!("Content-Length: {length}\r\n").as_bytes()),
        Some(_) => head.extend_from_slice(b"Transfer-Encoding: chunked\r\n"),
        None => {}
    }
    head.extend_from_slice(b"Connection: close\r\n\r\n");
    remote.write(head.as_slice()).await?;
    if let Some(framing) = request.body {
        Body::new(client, framing).relay(remote, framing == Framing::Chunked).await?;
    }
    Ok(())
}

/// Relays the answer to the request. A body of known length is relayed as it is; any other one is sent as chunks when the
/// connection stays open and ends with it otherwise. Whether the connection stays open.
async fn relay_answer<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    remote: &mut Reader<R>,
    client: &mut Writer<W>,
    request: &Request,
) -> Result<bool, Ending> {
    let answer = Answer::read(remote, &request.method).await;
    let answer = answer.map_err(|_| Ending::Refused(StatusCode::BAD_GATEWAY))?;
    let keeps_alive = request.keeps_alive();
    let mut headers = answer.headers.forwarded();
    let mut chunked = false;
    match answer.body {
        None | Some(Framing::Length(_)) => {
            if let Some(length) = answer.headers.first("Content-Length") {
                headers.set("Content-Length", length);
            }
        }
        Some(Framing::Chunked | Framing::UntilClose) if keeps_alive => {
            chunked = true;
            headers.set("Transfer-Encoding", "chunked");
        }
        Some(_) => {}
    }
    if headers.first("Date").is_none() {
        #[expect(clippy::disallowed_methods, reason = "an HTTP header")]
        headers.set("Date", httpdate::fmt_http_date(SystemTime::now()));
    }
    if keeps_alive {
        headers.set("Connection", "keep-alive");
        headers.set("Keep-Alive", format!("timeout={}", KEEP_ALIVE_TIMEOUT.as_secs()));
    } else {
        headers.set("Connection", "close");
    }
    let mut head = format!("HTTP/1.1 {} {}\r\n", answer.status.as_str(), reason(answer.status)).into_bytes();
    headers.write(&mut head);
    head.extend_from_slice(b"\r\n");
    client.write(head.as_slice()).await?;
    if let Some(framing) = answer.body {
        Body::new(remote, framing).relay(client, chunked).await?;
    }
    Ok(keeps_alive)
}
