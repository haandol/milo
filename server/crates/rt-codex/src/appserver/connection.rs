//! Newline-delimited JSON-RPC over a session's standard streams.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use base::{Error, Result};
use cruntime::RuntimeError;
use ctx::Ctx;
use jsjson::{Object, Value, obj, parse_bytes, stringify};
use rt_process::{ExitResult, RuntimeFailure};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::timeout;

use super::{Opener, Session};

/// The bound on one protocol message; a longer line is a protocol violation and ends the session.
const MESSAGE_BYTES: usize = 16 * 1024 * 1024;

/// A session the runtime could not use. What the server said of it never leaves the runtime.
pub(super) fn unavailable() -> Error {
    RuntimeFailure(RuntimeError::ToolUnavailable).into()
}

/// What the client does with what the server says on its own. It is called from the session's output, one message at a
/// time.
pub(super) trait Peer: Send + Sync {
    /// The server wrote something.
    fn activity(&self) {}

    fn notification(&self, _method: &str, _params: &Object) {}

    /// Answers a server request; None is a method the client does not support.
    fn request(&self, _method: &str, _params: &Object) -> Option<Object> {
        None
    }

    /// The session ended.
    fn ended(&self) {}
}

pub(super) struct Connection {
    peer: Arc<dyn Peer>,
    session: OnceLock<Arc<dyn Session>>,
    requests: Mutex<Requests>,
}

#[derive(Default)]
struct Requests {
    sent: i64,
    /// Refuses every request; nothing more is sent.
    closed: bool,
    /// The server broke the message bound.
    violated: bool,
    /// The requests that wait for their response. Dropping one refuses it.
    pending: HashMap<i64, oneshot::Sender<Value>>,
}

impl Connection {
    /// Starts a session and observes its end: once it ended, the peer is told and the connection closes.
    pub(super) async fn open(
        ctx: &Ctx,
        open: Opener<'_>,
        peer: Arc<dyn Peer>,
    ) -> Result<(Arc<Connection>, Arc<dyn Session>, JoinHandle<ExitResult>)> {
        let connection = Arc::new(Connection { peer, session: OnceLock::new(), requests: Mutex::default() });
        let mut lines = Lines { connection: connection.clone(), partial: Vec::new() };
        let session = open(ctx.clone(), Box::new(move |chunk| lines.receive(chunk)))
            .await
            .map_err(|error| error.context("start the app-server"))?;
        let session = connection.session.get_or_init(|| session).clone();
        let observed = connection.clone();
        let running = session.clone();
        let end = tokio::spawn(async move {
            let exit = running.wait().await;
            observed.peer.ended();
            observed.close();
            exit
        });
        Ok((connection, session, end))
    }

    fn requests(&self) -> MutexGuard<'_, Requests> {
        self.requests.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the server broke the message bound.
    pub(super) fn violated(&self) -> bool {
        self.requests().violated
    }

    /// Sends a request and waits, at most `patience`, for its response. A refused, unanswered or unanswerable request is
    /// `tool_unavailable`.
    pub(super) async fn request(&self, method: &str, params: Object, patience: Duration) -> Result<Value> {
        let (answer, answered) = oneshot::channel();
        let id = {
            let mut requests = self.requests();
            if requests.closed {
                return Err(unavailable());
            }
            requests.sent += 1;
            let id = requests.sent;
            requests.pending.insert(id, answer);
            id
        };
        self.send(obj! { "id" => id, "method" => method, "params" => params });
        let answer = timeout(patience, answered).await;
        self.requests().pending.remove(&id);
        answer.ok().and_then(|answer| answer.ok()).ok_or_else(unavailable)
    }

    pub(super) fn notify(&self, method: &str) {
        self.send(obj! { "method" => method });
    }

    fn close(&self) {
        let mut requests = self.requests();
        requests.closed = true;
        requests.pending.clear();
    }

    fn violate(&self) {
        self.requests().violated = true;
        self.close();
        if let Some(session) = self.session.get() {
            session.stop();
        }
    }

    /// Writes one message unless the connection is closed.
    fn send(&self, message: Object) {
        if self.requests().closed {
            return;
        }
        if let (Some(session), Ok(message)) = (self.session.get(), stringify(&message.into())) {
            session.write(message + "\n");
        }
    }

    fn dispatch(&self, line: &[u8]) {
        let Ok(Value::Object(message)) = parse_bytes(line) else { return };
        let id = message.member("id");
        if let Some(method) = message.string("method") {
            let method = method.well_formed();
            let none = Object::new();
            let params = message.object("params").unwrap_or(&none);
            if !matches!(id, Value::String(_) | Value::Number(_)) {
                return self.peer.notification(&method, params);
            }
            let (key, answer) = match self.peer.request(&method, params) {
                Some(result) => ("result", result),
                None => ("error", obj! { "code" => -32601, "message" => "Method not supported." }),
            };
            return self.send(obj! { "id" => id, key => answer });
        }
        // A request's number is small and whole; any other number was never sent.
        let Some(id) = id.as_number().filter(|id| id.fract() == 0.0 && id.abs() <= f64::from(i32::MAX)) else {
            return;
        };
        let Some(answer) = self.requests().pending.remove(&(id as i64)) else { return };
        // A response with an error drops its request, which refuses it: the server's text goes no further.
        if !message.has("error") {
            let _ = answer.send(message.member("result").clone());
        }
    }
}

/// Splits the session's output into messages.
struct Lines {
    connection: Arc<Connection>,
    /// The start of a line whose end has not arrived.
    partial: Vec<u8>,
}

impl Lines {
    fn receive(&mut self, chunk: &[u8]) {
        self.connection.peer.activity();
        for piece in chunk.split_inclusive(|byte| *byte == b'\n') {
            let end = piece.strip_suffix(b"\n");
            self.partial.extend_from_slice(end.unwrap_or(piece));
            if self.partial.len() > MESSAGE_BYTES {
                self.partial = Vec::new();
                self.connection.violate();
            } else if end.is_some() {
                self.connection.dispatch(&std::mem::take(&mut self.partial));
            }
        }
    }
}
