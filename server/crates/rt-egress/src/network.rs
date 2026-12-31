//! How the proxy reaches destinations: names are resolved here, addresses vetted and connections opened.

use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use http::StatusCode;
use tokio::net::TcpStream;
use tokio::time::timeout;

use crate::address::{Host, public_address, resolvable_name};
use crate::proxy::Ending;

/// The network behind the proxy. Tests may map public-looking names and addresses to local servers.
#[async_trait]
pub trait Network: Send + Sync {
    /// Every address of a host name.
    async fn resolve(&self, host: &str) -> io::Result<Vec<IpAddr>>;

    /// Connects to an address the proxy vetted.
    async fn connect(&self, address: SocketAddr) -> io::Result<TcpStream>;
}

/// The resolver and the TCP connections of the system.
pub struct SystemNetwork;

#[async_trait]
impl Network for SystemNetwork {
    async fn resolve(&self, host: &str) -> io::Result<Vec<IpAddr>> {
        lookup::addresses(host).await
    }

    async fn connect(&self, address: SocketAddr) -> io::Result<TcpStream> {
        let stream = TcpStream::connect(address).await?;
        stream.set_nodelay(true)?;
        Ok(stream)
    }
}

/// The public part of a network, which is all of it the proxy connects to.
pub(crate) struct PublicNetwork {
    pub network: Arc<dyn Network>,
    /// How long resolving a name may take, and connecting to its address.
    pub timeout: Duration,
}

impl PublicNetwork {
    /// Connects to a destination. What was vetted is what is connected to: a name is resolved once and never passed on.
    pub async fn connect(&self, host: &Host, port: u16) -> Result<TcpStream, Ending> {
        let address = self.vet(host).await.ok_or(Ending::Refused(StatusCode::FORBIDDEN))?;
        match timeout(self.timeout, self.network.connect(SocketAddr::new(address, port))).await {
            Ok(Ok(stream)) => Ok(stream),
            _ => Err(Ending::Refused(StatusCode::BAD_GATEWAY)),
        }
    }

    /// The address to connect to; None when `host` is no public destination. Of the answers for a name only the public
    /// ones count, and IPv4 is preferred because the proxy's host may have no IPv6 route.
    async fn vet(&self, host: &Host) -> Option<IpAddr> {
        let name = match host {
            Host::Address(address) => return public_address(*address),
            Host::Name(name) => name,
        };
        if !resolvable_name(name) {
            return None;
        }
        let answers = timeout(self.timeout, self.network.resolve(name)).await.ok()?.ok()?;
        let public: Vec<_> = answers.into_iter().filter_map(public_address).collect();
        public.iter().find(|address| address.is_ipv4()).or(public.first()).copied()
    }
}
