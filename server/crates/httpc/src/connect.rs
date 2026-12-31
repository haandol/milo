//! Connections: straight to the server or through a proxy, in TLS for an `https` URL.

use std::io;
use std::io::IoSlice;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, LazyLock};
use std::task::{Context, Poll};
use std::time::Duration;

use futures::future::BoxFuture;
use http::Uri;
use hyper::rt::{Read, ReadBufCursor, Write};
use hyper_rustls::{ConfigBuilderExt, HttpsConnector, HttpsConnectorBuilder, MaybeHttpsStream};
use hyper_util::client::legacy::connect::dns::Name;
use hyper_util::client::legacy::connect::proxy::{SocksV5, Tunnel};
use hyper_util::client::legacy::connect::{Connected, Connection, HttpConnector};
use hyper_util::rt::TokioIo;
use rustls::{ClientConfig, RootCertStore};
use tokio::net::TcpStream;
use tower_service::Service;

use crate::proxies::{Proxies, Proxy};

/// How long the name lookup, the connection, a proxy's answer and the TLS handshake may take together.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// TLS 1.2 and 1.3, trusting the certificate authorities the system does. A system without any is known at the first
/// handshake, so a client can be made where only plain HTTP is spoken.
#[expect(deprecated, reason = "for its key exchanges, none of which resists a quantum computer; ring has no other")]
static TLS: LazyLock<ClientConfig> = LazyLock::new(|| {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("ring supports the default protocol versions");
    match builder.clone().with_native_roots() {
        Ok(trusting) => trusting.with_no_client_auth(),
        Err(_) => builder.with_root_certificates(RootCertStore::empty()).with_no_client_auth(),
    }
});

/// Makes the connections of a client.
#[derive(Clone)]
pub(crate) struct Connector {
    tls: HttpsConnector<Route>,
}

impl Connector {
    pub(crate) fn new(proxies: Arc<Proxies>) -> Connector {
        let mut tcp = HttpConnector::new_with_resolver(Resolver);
        tcp.enforce_http(false);
        tcp.set_nodelay(true);
        tcp.set_keepalive(Some(Duration::from_secs(30)));
        let to_proxy = HttpsConnectorBuilder::new().with_tls_config(TLS.clone()).https_or_http().enable_http1();
        let route = Route { to_proxy: to_proxy.wrap_connector(tcp.clone()), tcp, proxies };
        let tls = HttpsConnectorBuilder::new().with_tls_config(TLS.clone()).https_or_http().enable_all_versions();
        Connector { tls: tls.wrap_connector(route) }
    }
}

impl Service<Uri> for Connector {
    type Response = MaybeHttpsStream<Stream>;
    type Error = BoxError;
    type Future = BoxFuture<'static, Result<Self::Response, BoxError>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), BoxError>> {
        self.tls.poll_ready(cx)
    }

    fn call(&mut self, target: Uri) -> Self::Future {
        let connection = self.tls.call(target);
        Box::pin(async move {
            tokio::time::timeout(CONNECT_TIMEOUT, connection).await.unwrap_or_else(|elapsed| Err(elapsed.into()))
        })
    }
}

/// Looks up the servers' and proxies' names.
#[derive(Clone)]
struct Resolver;

impl Service<Name> for Resolver {
    type Response = std::vec::IntoIter<SocketAddr>;
    type Error = io::Error;
    type Future = BoxFuture<'static, io::Result<Self::Response>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, name: Name) -> Self::Future {
        Box::pin(async move {
            let addresses = lookup::addresses(name.as_str()).await?;
            // The connector puts the port in.
            Ok(addresses.into_iter().map(|address| SocketAddr::new(address, 0)).collect::<Vec<_>>().into_iter())
        })
    }
}

/// Opens the stream to a server that TLS or HTTP is spoken on.
#[derive(Clone)]
struct Route {
    tcp: HttpConnector<Resolver>,
    to_proxy: HttpsConnector<HttpConnector<Resolver>>,
    proxies: Arc<Proxies>,
}

impl Service<Uri> for Route {
    type Response = Stream;
    type Error = BoxError;
    type Future = BoxFuture<'static, Result<Stream, BoxError>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), BoxError>> {
        Poll::Ready(std::task::ready!(self.tcp.poll_ready(cx)).map_err(Into::into))
    }

    fn call(&mut self, target: Uri) -> Self::Future {
        let mut route = self.clone();
        Box::pin(async move {
            let Some(proxy) = route.proxies.of(&target).cloned() else {
                let io = MaybeHttpsStream::Http(route.tcp.call(target).await?);
                return Ok(Stream { io, forwarded: false });
            };
            let forwarded = proxy.forwards(&target);
            Ok(Stream { io: route.through(proxy, target, forwarded).await?, forwarded })
        })
    }
}

impl Route {
    async fn through(
        mut self,
        proxy: Proxy,
        target: Uri,
        forwarded: bool,
    ) -> Result<MaybeHttpsStream<TokioIo<TcpStream>>, BoxError> {
        if forwarded {
            return self.to_proxy.call(proxy.address).await;
        }
        if proxy.socks {
            let mut socks = SocksV5::new(proxy.address, self.to_proxy);
            if let Some((name, password)) = proxy.user {
                socks = socks.with_auth(name, password);
            }
            return Ok(socks.call(target).await?);
        }
        let authorization = proxy.authorization();
        let mut tunnel = Tunnel::new(proxy.address, self.to_proxy);
        if let Some(authorization) = authorization {
            tunnel = tunnel.with_auth(authorization);
        }
        Ok(tunnel.call(target).await?)
    }
}

/// A stream to the server, or to a proxy that forwards the requests for it.
pub(crate) struct Stream {
    io: MaybeHttpsStream<TokioIo<TcpStream>>,
    forwarded: bool,
}

impl Connection for Stream {
    fn connected(&self) -> Connected {
        self.io.connected().proxy(self.forwarded)
    }
}

impl Read for Stream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: ReadBufCursor<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_read(cx, buffer)
    }
}

impl Write for Stream {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.io).poll_write(cx, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }

    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        slices: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.io).poll_write_vectored(cx, slices)
    }
}
