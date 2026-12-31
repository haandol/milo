//! The proxy itself: its listener and the client connections it carries.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use base::ResultExt;
use http::StatusCode;
use tokio::net::{UnixListener, UnixStream, unix};
use tokio::sync::Semaphore;
use tokio::time::{Instant, timeout, timeout_at};
use tokio_util::sync::{CancellationToken, DropGuard};
use tokio_util::task::TaskTracker;

use crate::conn::Connection;
use crate::forward::forward;
use crate::head::{Request, RequestHead, reason};
use crate::network::{Network, PublicNetwork, SystemNetwork};
use crate::tunnel::tunnel;

/// How many client connections are carried at once; further ones are closed at once. A package manager opens up to a few
/// connections for each of its 64 parallel downloads and reads a closed one as a network failure, so the bound stays
/// above what one installation opens.
pub const DEFAULT_MAX_CONNECTIONS: usize = 256;

/// How long a client or upstream connection may move no data.
pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(60);

/// How long resolving a name, connecting to its address and receiving a request head may take each.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a client connection that is kept alive may wait with its next request.
pub(crate) const KEEP_ALIVE_TIMEOUT: Duration = Duration::from_secs(5);

pub struct Options {
    pub network: Arc<dyn Network>,
    /// See [`DEFAULT_MAX_CONNECTIONS`].
    pub max_connections: usize,
    /// See [`DEFAULT_IDLE_TIMEOUT`].
    pub idle_timeout: Duration,
    /// See [`DEFAULT_CONNECT_TIMEOUT`].
    pub connect_timeout: Duration,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            network: Arc::new(SystemNetwork),
            max_connections: DEFAULT_MAX_CONNECTIONS,
            idle_timeout: DEFAULT_IDLE_TIMEOUT,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
        }
    }
}

/// A running proxy. It ends when it is closed or dropped; only [`Proxy::close`] waits for that.
pub struct Proxy {
    stop: DropGuard,
    tasks: TaskTracker,
}

impl Proxy {
    /// Listens on the Unix socket `socket`, which must not exist yet, and serves in the current runtime.
    pub fn start(socket: &Path, options: Options) -> base::Result<Proxy> {
        let listener = UnixListener::bind(socket).context("egress proxy listen")?;
        let stop = CancellationToken::new();
        let tasks = TaskTracker::new();
        let server = Server {
            network: PublicNetwork { network: options.network, timeout: options.connect_timeout },
            idle_timeout: options.idle_timeout,
            head_timeout: options.connect_timeout,
            stop: stop.clone(),
            tasks: tasks.clone(),
        };
        let free = Arc::new(Semaphore::new(options.max_connections));
        tasks.spawn(Arc::new(server).accept(listener, socket.to_owned(), free));
        Ok(Proxy { stop: stop.drop_guard(), tasks })
    }

    /// Stops listening, removes the socket, ends every connection the proxy carries and waits until all of that is done.
    pub async fn close(self) {
        drop(self.stop);
        self.tasks.close();
        self.tasks.wait().await;
    }
}

pub(crate) type Client<'a> = Connection<unix::ReadHalf<'a>, unix::WriteHalf<'a>>;

/// Why a request ends without a complete answer, and its connection with it.
pub(crate) enum Ending {
    /// The proxy refuses the request with this status.
    Refused(StatusCode),
    /// A connection broke, or the rest of an answer that was already begun cannot be had.
    Broken,
}

impl From<io::Error> for Ending {
    fn from(_: io::Error) -> Ending {
        Ending::Broken
    }
}

struct Server {
    network: PublicNetwork,
    idle_timeout: Duration,
    /// How long receiving a request head may take.
    head_timeout: Duration,
    stop: CancellationToken,
    tasks: TaskTracker,
}

impl Server {
    async fn accept(self: Arc<Server>, listener: UnixListener, socket: PathBuf, free: Arc<Semaphore>) {
        while let Some(accepted) = self.stop.run_until_cancelled(listener.accept()).await {
            let Ok((stream, _)) = accepted else {
                // A transient failure, such as running out of descriptors.
                tokio::time::sleep(Duration::from_millis(10)).await;
                continue;
            };
            if let Ok(permit) = free.clone().try_acquire_owned() {
                let server = self.clone();
                self.tasks.spawn(async move {
                    server.carry(stream).await;
                    drop(permit);
                });
            }
        }
        let _ = tokio::fs::remove_file(socket).await;
    }

    /// Carries one client connection until it ends, is idle or the proxy closes. It only relays bytes, so it may end
    /// between any two of them.
    async fn carry(&self, mut stream: UnixStream) {
        let mut client = Connection::new(stream.split(), self.idle_timeout);
        let activity = client.activity.clone();
        tokio::select! {
            biased;
            () = self.stop.cancelled() => {}
            () = activity.idle() => {}
            () = self.serve(&mut client) => {}
        }
    }

    /// Answers the requests of a client until one of them is refused, was a tunnel or cannot keep the connection alive.
    async fn serve(&self, client: &mut Client<'_>) {
        let mut deadline = Instant::now() + self.head_timeout;
        if let Ok(Ok(false) | Err(_)) = timeout_at(deadline, client.reader.ready()).await {
            return;
        }
        loop {
            match self.answer(client, deadline).await {
                Ok(true) => {}
                Ok(false) | Err(Ending::Broken) => return,
                Err(Ending::Refused(status)) => return refuse(client, status).await,
            }
            let Ok(Ok(true)) = timeout(KEEP_ALIVE_TIMEOUT, client.reader.ready()).await else { return };
            deadline = Instant::now() + self.head_timeout;
        }
    }

    /// Answers one request, whose head arrives before `deadline`. Whether the connection can carry another one.
    async fn answer(&self, client: &mut Client<'_>, deadline: Instant) -> Result<bool, Ending> {
        let head = timeout_at(deadline, RequestHead::read(&mut client.reader)).await;
        let Ok(Ok(head)) = head else { return Err(Ending::Refused(StatusCode::BAD_REQUEST)) };
        if head.is_connect() {
            return tunnel(client, &head, &self.network, self.idle_timeout).await.map(|()| false);
        }
        let request = Request::parse(&head).ok_or(Ending::Refused(StatusCode::BAD_REQUEST))?;
        forward(client, &request, &self.network, self.idle_timeout).await
    }
}

async fn refuse(client: &mut Client<'_>, status: StatusCode) {
    let line = format!("HTTP/1.1 {} {}\r\n", status.as_str(), reason(status));
    let answer = line + "Content-Length: 0\r\nConnection: close\r\n\r\n";
    // A client that is gone needs no answer.
    let _ = client.writer.write(answer.as_bytes()).await;
}
