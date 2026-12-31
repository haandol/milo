//! The addresses of a host name, as the system's resolver knows them.
//!
//! IPv4 and IPv6 are asked for apart. The release's C library fails a question for both when a name server answers only
//! one of them wrongly, and name servers that do so for IPv6 exist.

#[cfg(test)]
#[path = "lookup_tests.rs"]
mod lookup_tests;

use std::io;
use std::net::IpAddr;
use std::time::Duration;

use dns_lookup::{AddrFamily, AddrInfoHints, SockType, getaddrinfo};
use tokio::task::spawn_blocking;
use tokio::time::timeout;

/// How long the IPv6 answer is waited for once there is an IPv4 address (the Resolution Delay of RFC 8305).
const RESOLUTION_DELAY: Duration = Duration::from_millis(50);

/// Every address of a host name, IPv4 first; an error when there is none. The name is taken as it is: a caller that must
/// not look up a name from a search domain ends it with a dot.
pub async fn addresses(host: &str) -> io::Result<Vec<IpAddr>> {
    let ask = |family| {
        let host = host.to_owned();
        let answer = spawn_blocking(move || of_family(&host, family));
        async { answer.await? }
    };
    // Both questions are under way before the first answer is awaited.
    let (four, six) = (ask(AddrFamily::Inet), ask(AddrFamily::Inet6));
    either(four, six).await
}

fn of_family(host: &str, family: AddrFamily) -> io::Result<Vec<IpAddr>> {
    let hints =
        AddrInfoHints { address: family.into(), socktype: SockType::Stream.into(), ..AddrInfoHints::default() };
    getaddrinfo(Some(host), None, Some(hints))?.map(|answer| Ok(answer?.sockaddr.ip())).collect()
}

/// The answers together. One that fails or is late is missed only when the other has no address.
async fn either(
    four: impl Future<Output = io::Result<Vec<IpAddr>>>,
    six: impl Future<Output = io::Result<Vec<IpAddr>>>,
) -> io::Result<Vec<IpAddr>> {
    match four.await {
        Ok(mut addresses) if !addresses.is_empty() => {
            if let Ok(Ok(more)) = timeout(RESOLUTION_DELAY, six).await {
                addresses.extend(more);
            }
            Ok(addresses)
        }
        without => match six.await {
            Ok(addresses) if !addresses.is_empty() => Ok(addresses),
            also => Err(without.err().or(also.err()).unwrap_or_else(|| io::ErrorKind::NotFound.into())),
        },
    }
}
