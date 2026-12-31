//! The proxy behind its Unix socket, with a network that maps a public address to servers of the test.

testmods::dir!("tests/it");

use std::collections::{HashMap, VecDeque};
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use rt_egress::{Network, Options, Proxy};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream, UnixStream};

/// A public address the network of the tests has servers behind.
const PUBLIC: Ipv4Addr = Ipv4Addr::new(93, 184, 216, 34);

const NAME: &str = "registry.example.test";

/// A network of names with their answers and of servers behind [`PUBLIC`], which keeps what it was asked for.
#[derive(Default)]
struct TestNetwork {
    /// The answers for each name in turn; the last one stays.
    names: Mutex<HashMap<String, VecDeque<Vec<IpAddr>>>>,
    /// The local port of the server behind each port.
    servers: HashMap<u16, u16>,
    resolved: Mutex<Vec<String>>,
    connected: Mutex<Vec<SocketAddr>>,
}

impl TestNetwork {
    /// A network with an HTTP server on port 80 that states the request it received, and an echo on port 443.
    async fn new() -> TestNetwork {
        let report = |request: Message| {
            let host = request.header("Host").unwrap_or("no host").to_owned();
            answer(&format!("registry-ok {} {host}", request.line.trim_end_matches(" HTTP/1.1")))
        };
        TestNetwork::default()
            .name(NAME, &[&["93.184.216.34"]])
            .server(80, origin(report).await)
            .server(443, echo().await)
    }

    fn name(self, name: &str, answers: &[&[&str]]) -> TestNetwork {
        let addresses = |answer: &&[&str]| answer.iter().map(|address| address.parse().unwrap()).collect();
        self.names.lock().unwrap().insert(name.to_owned(), answers.iter().map(addresses).collect());
        self
    }

    fn server(mut self, port: u16, local: u16) -> TestNetwork {
        self.servers.insert(port, local);
        self
    }

    fn resolved(&self) -> Vec<String> {
        self.resolved.lock().unwrap().clone()
    }

    fn connected(&self) -> Vec<SocketAddr> {
        self.connected.lock().unwrap().clone()
    }
}

#[async_trait]
impl Network for TestNetwork {
    async fn resolve(&self, host: &str) -> io::Result<Vec<IpAddr>> {
        self.resolved.lock().unwrap().push(host.to_owned());
        let mut names = self.names.lock().unwrap();
        let answers = names.get_mut(host).ok_or(io::ErrorKind::NotFound)?;
        let answer = if answers.len() > 1 { answers.pop_front() } else { answers.front().cloned() };
        answer.ok_or(io::ErrorKind::NotFound.into())
    }

    async fn connect(&self, address: SocketAddr) -> io::Result<TcpStream> {
        self.connected.lock().unwrap().push(address);
        // Only the vetted public address is ever dialled; anything else fails the test.
        assert_eq!(address.ip(), PUBLIC);
        let local = self.servers.get(&address.port()).ok_or(io::ErrorKind::ConnectionRefused)?;
        TcpStream::connect((Ipv4Addr::LOCALHOST, *local)).await
    }
}

/// Serves each connection to a local port with `serve`.
async fn listen<F: Future<Output = ()> + Send + 'static>(serve: impl Fn(TcpStream) -> F + Send + 'static) -> u16 {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(serve(stream));
        }
    });
    port
}

async fn echo() -> u16 {
    listen(|mut stream| async move {
        let (mut reader, mut writer) = stream.split();
        let _ = tokio::io::copy(&mut reader, &mut writer).await;
    })
    .await
}

/// An HTTP server that reads a whole request and answers it with the bytes `answer` states, then closes.
async fn origin(answer: impl Fn(Message) -> String + Send + Sync + 'static) -> u16 {
    let answer = Arc::new(answer);
    listen(move |stream| {
        let answer = answer.clone();
        async move {
            let mut stream = BufReader::new(stream);
            let request = Message::read(&mut stream, false).await;
            let _ = stream.write_all(answer(request).as_bytes()).await;
        }
    })
    .await
}

fn answer(body: &str) -> String {
    format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len())
}

/// A request or an answer.
#[derive(Debug)]
struct Message {
    line: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl Message {
    /// Reads a message. One that does not delimit its body has none, or one until the end when `until_close`.
    async fn read(stream: &mut (impl AsyncBufReadExt + Unpin), until_close: bool) -> Message {
        let mut head = Vec::new();
        while head.last().is_none_or(|line: &String| !line.is_empty()) {
            let mut line = String::new();
            let read = stream.read_line(&mut line).await.unwrap();
            assert!(read > 0, "the stream ended in a head: {head:?}");
            head.push(line.strip_suffix("\r\n").expect("a line of a head ends in CRLF").to_owned());
        }
        head.pop();
        let line = head.remove(0);
        let field = |line: String| line.split_once(": ").map(|(name, value)| (name.to_owned(), value.to_owned()));
        let headers = head.into_iter().map(|line| field(line).expect("a header line")).collect();
        let mut message = Message { line, headers, body: String::new() };
        let mut body = Vec::new();
        if message.header("Transfer-Encoding") == Some("chunked") {
            loop {
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                let length = usize::from_str_radix(line.trim_end(), 16).expect("the length of a chunk");
                let mut chunk = vec![0; length + 2];
                stream.read_exact(&mut chunk).await.unwrap();
                assert!(chunk.ends_with(b"\r\n"));
                body.extend_from_slice(&chunk[..length]);
                if length == 0 {
                    break;
                }
            }
        } else if let Some(length) = message.header("Content-Length") {
            body.resize(length.parse().unwrap(), 0);
            stream.read_exact(&mut body).await.unwrap();
        } else if until_close {
            stream.read_to_end(&mut body).await.unwrap();
        }
        message.body = String::from_utf8(body).unwrap();
        message
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(known, _)| known == name).map(|(_, value)| value.as_str())
    }

    fn status(&self) -> u16 {
        self.line.split(' ').nth(1).and_then(|status| status.parse().ok()).expect("a status line")
    }
}

/// A running proxy and the network behind it.
struct Fixture {
    network: Arc<TestNetwork>,
    proxy: Proxy,
    directory: TempDir,
}

impl Fixture {
    fn new(network: TestNetwork) -> Fixture {
        Fixture::with(network, Options::default())
    }

    fn with(network: TestNetwork, options: Options) -> Fixture {
        let network = Arc::new(network);
        // The path of a Unix socket is short; a test's own temporary directory may be too long for it.
        let directory = tempfile::Builder::new().prefix("milo-egress-").tempdir_in("/tmp").unwrap();
        let options = Options { network: network.clone(), ..options };
        let proxy = Proxy::start(&directory.path().join("proxy.sock"), options).unwrap();
        Fixture { network, proxy, directory }
    }

    fn socket(&self) -> PathBuf {
        self.directory.path().join("proxy.sock")
    }

    async fn connect(&self) -> BufReader<UnixStream> {
        BufReader::new(UnixStream::connect(self.socket()).await.unwrap())
    }

    /// Sends `request` over a connection of its own and reads the answer.
    async fn send(&self, request: impl AsRef<[u8]>) -> Message {
        let mut client = self.connect().await;
        // A refused request may not be read to its end.
        let _ = client.write_all(request.as_ref()).await;
        Message::read(&mut client, true).await
    }

    async fn get(&self, uri: &str) -> Message {
        // The Host header does not decide the destination.
        self.send(format!("GET {uri} HTTP/1.1\r\nHost: named-by-the-client.example\r\n\r\n")).await
    }

    /// Asks for a tunnel: the status of the answer and the connection behind it.
    async fn tunnel(&self, target: &str) -> (u16, BufReader<UnixStream>) {
        let mut client = self.connect().await;
        let request = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n");
        client.write_all(request.as_bytes()).await.unwrap();
        (Message::read(&mut client, false).await.status(), client)
    }
}

/// The public address with a port, as the network is asked to connect to it.
fn public(port: u16) -> SocketAddr {
    (PUBLIC, port).into()
}

/// Asserts that the other side closed the connection without sending anything more.
async fn assert_closed(client: &mut BufReader<UnixStream>) {
    let mut rest = Vec::new();
    match client.read_to_end(&mut rest).await {
        Ok(_) => assert_eq!(rest, b""),
        Err(error) => assert_eq!(error.kind(), io::ErrorKind::ConnectionReset),
    }
}
