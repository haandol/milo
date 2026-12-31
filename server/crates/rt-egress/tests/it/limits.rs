use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rt_egress::{Network, Options, Proxy};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpStream, UnixStream};
use tokio::time::Instant;

use crate::{Fixture, Message, TestNetwork, assert_closed, public};

/// A network that never answers.
struct Silence;

#[async_trait]
impl Network for Silence {
    async fn resolve(&self, _: &str) -> io::Result<Vec<IpAddr>> {
        std::future::pending().await
    }

    async fn connect(&self, _: SocketAddr) -> io::Result<TcpStream> {
        std::future::pending().await
    }
}

/// Sends `request` to a proxy without a network, and answers the status and how long it took.
async fn ask_silence(request: &str) -> (u16, Duration) {
    let directory = tempfile::Builder::new().prefix("milo-egress-").tempdir_in("/tmp").unwrap();
    let socket = directory.path().join("proxy.sock");
    let _proxy = Proxy::start(&socket, Options { network: Arc::new(Silence), ..Options::default() }).unwrap();
    let started = Instant::now();
    let mut client = BufReader::new(UnixStream::connect(&socket).await.unwrap());
    client.write_all(request.as_bytes()).await.unwrap();
    (Message::read(&mut client, false).await.status(), started.elapsed())
}

#[tokio::test(start_paused = true)]
async fn refuses_a_name_whose_resolution_or_an_address_whose_connection_takes_too_long() {
    let slow_name = ask_silence("CONNECT slow.example.test:443 HTTP/1.1\r\n\r\n").await;
    assert_eq!(slow_name, (403, Duration::from_secs(10)));
    let slow_address = ask_silence("CONNECT 93.184.216.34:443 HTTP/1.1\r\n\r\n").await;
    assert_eq!(slow_address, (502, Duration::from_secs(10)));
}

#[tokio::test(start_paused = true)]
async fn refuses_a_request_whose_head_takes_too_long() {
    for begun in ["", "GET http://registry.example.test/ HTTP/1.1\r\nHost: "] {
        assert_eq!(ask_silence(begun).await, (400, Duration::from_secs(10)), "{begun:?}");
    }
}

#[tokio::test]
async fn closes_a_tunnel_without_traffic_after_the_idle_timeout() {
    let options = Options { idle_timeout: Duration::from_millis(300), ..Options::default() };
    let fixture = Fixture::with(TestNetwork::new().await, options);
    let (status, mut client) = fixture.tunnel("registry.example.test:443").await;
    assert_eq!(status, 200);
    assert_closed(&mut client).await;
}

#[tokio::test]
async fn closes_connections_beyond_the_limit() {
    let options = Options { max_connections: 1, ..Options::default() };
    let fixture = Fixture::with(TestNetwork::new().await, options);
    let (status, held) = fixture.tunnel("registry.example.test:443").await;
    assert_eq!(status, 200);
    assert_closed(&mut fixture.connect().await).await;
    // The place is free again once the proxy ended the first connection.
    drop(held);
    while !is_answered(&fixture).await {}
}

/// Whether the proxy answers a request on a new connection, if only to refuse it.
async fn is_answered(fixture: &Fixture) -> bool {
    let mut client = fixture.connect().await;
    client.write_all(b"\n\n").await.is_ok() && client.fill_buf().await.is_ok_and(|answer| !answer.is_empty())
}

#[tokio::test]
async fn closing_ends_every_connection_and_removes_the_socket() {
    let fixture = Fixture::new(TestNetwork::new().await);
    let socket = fixture.socket();
    let (status, mut client) = fixture.tunnel("registry.example.test:443").await;
    assert_eq!(status, 200);
    fixture.proxy.close().await;
    assert_closed(&mut client).await;
    assert!(UnixStream::connect(&socket).await.is_err());
    assert!(!socket.exists());
}

#[tokio::test]
async fn dropping_the_proxy_ends_its_connections_too() {
    let fixture = Fixture::new(TestNetwork::new().await);
    let (_, mut client) = fixture.tunnel("registry.example.test:443").await;
    drop(fixture.proxy);
    assert_closed(&mut client).await;
}

#[tokio::test]
async fn does_not_take_over_a_socket_that_exists() {
    let fixture = Fixture::new(TestNetwork::new().await);
    let error = Proxy::start(&fixture.socket(), Options::default()).err().expect("a second proxy cannot listen");
    assert!(error.to_string().starts_with("egress proxy listen: "), "{error}");
    // The first one still serves.
    assert_eq!(fixture.tunnel("registry.example.test:443").await.0, 200);
    assert_eq!(fixture.network.connected(), [public(443)]);
}
