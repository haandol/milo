//! `CONNECT`: bytes both ways between a client and a public destination.

use std::time::Duration;

use http::StatusCode;

use crate::address::Host;
use crate::body::{Body, Framing};
use crate::conn::Connection;
use crate::head::RequestHead;
use crate::network::PublicNetwork;
use crate::proxy::{Client, Ending};

/// Connects a `CONNECT` request to its destination and relays bytes until either side ends. What the client sent behind
/// the request head is relayed first.
pub(crate) async fn tunnel(
    client: &mut Client<'_>,
    head: &RequestHead,
    network: &PublicNetwork,
    idle_timeout: Duration,
) -> Result<(), Ending> {
    let target = head.connect_target().and_then(parse_target);
    let (host, port) = target.ok_or(Ending::Refused(StatusCode::BAD_REQUEST))?;
    let mut stream = network.connect(&host, port).await?;
    let mut remote = Connection::new(stream.split(), idle_timeout);
    client.writer.write(&b"HTTP/1.1 200 Connection Established\r\n\r\n"[..]).await?;
    let upload = async {
        Body::new(&mut client.reader, Framing::UntilClose).relay(&mut remote.writer, false).await?;
        // The client finished sending; the destination may still answer.
        let _ = remote.writer.finish().await;
        Ok::<(), Ending>(())
    };
    let download = Body::new(&mut remote.reader, Framing::UntilClose).relay(&mut client.writer, false);
    tokio::select! {
        _ = download => {}
        Err(_) = upload => {}
    }
    Ok(())
}

/// Reads `<host>:<port>`, where the host is a bracketed IPv6 address or has no separators.
fn parse_target(target: &str) -> Option<(Host, u16)> {
    let (host, port) = target.rsplit_once(':')?;
    let readable = match host.strip_prefix('[').and_then(|host| host.strip_suffix(']')) {
        Some(address) => !address.is_empty() && address.chars().all(|c| c.is_ascii_hexdigit() || ":.".contains(c)),
        None => !host.is_empty() && !host.contains(|c: char| c.is_whitespace() || ":/[]@".contains(c)),
    };
    let port = Some(port).filter(|port| port.len() <= 5).and_then(parse_port)?;
    readable.then(|| (Host::of_authority(host), port))
}

/// Reads the digits of a port between 1 and 65535.
pub(crate) fn parse_port(digits: &str) -> Option<u16> {
    let port = digits.bytes().all(|byte| byte.is_ascii_digit()).then(|| digits.parse().ok())??;
    (port > 0).then_some(port)
}
