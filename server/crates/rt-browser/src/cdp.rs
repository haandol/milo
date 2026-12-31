//! A minimal Chrome DevTools Protocol client over the browser's `--remote-debugging-pipe`: commands go to the browser as
//! NUL-terminated JSON on one pipe, and replies and events come back the same way on the other. Flattened sessions
//! (`Target.attachToTarget` with `flatten`) share the one connection by their session id.
//!
//! The browser runs beside a candidate application that can write to the browser's descriptors, so every byte the
//! connection reads is untrusted input. A message over the connection's bound ends it, a message that is not JSON or
//! answers no pending command is dropped, and events are kept only for sessions the caller named and only up to a bound.
//! What the browser says of a refused command is not kept, and what a command answers is the browser's own output:
//! callers never log it.

mod commands;

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use ctx::Ctx;
use jsjson::{Object, Value, obj};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::value::RawValue;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{Notify, mpsc, oneshot};
use tokio_util::sync::CancellationToken;

pub use commands::{Emulation, Key, LIFECYCLE_EVENT, Navigation, Node, Quad};

/// The session of the commands to the browser itself and of its own events.
pub const BROWSER: &str = "";

/// The most events a session keeps for a later [`Connection::wait`]; a newer event drops the oldest one.
pub const EVENT_BUFFER: usize = 256;

const ATTACH: &str = "Target.attachToTarget";

/// Why a command or a wait has no answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The connection ended: the browser closed its pipe, a write failed, or the caller closed the connection.
    Closed,
    /// The connection ended because the browser sent a message over its bound.
    Oversized,
    /// The reply to this method does not have the shape the command reads.
    Malformed(&'static str),
    /// The browser refused the command with this code.
    Refused(i64),
    /// The caller's context ended first; it tells as what.
    Ended,
}

impl Failure {
    /// Whether the connection ended, and with it every later command.
    pub fn is_disconnected(self) -> bool {
        matches!(self, Failure::Closed | Failure::Oversized)
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Failure::Closed => f.write_str("cdp: connection closed"),
            Failure::Oversized => f.write_str("cdp: message over its bound"),
            Failure::Malformed(method) => write!(f, "cdp: malformed reply: {method}"),
            Failure::Refused(code) => write!(f, "cdp: browser error {code}"),
            Failure::Ended => f.write_str("cdp: the caller's context ended"),
        }
    }
}

impl std::error::Error for Failure {}

pub type Result<T> = std::result::Result<T, Failure>;

/// One connection to a browser. It ends when it is closed or dropped, or with either pipe; both pipes are closed then.
pub struct Connection {
    shared: Arc<Shared>,
    /// One command at a time waits for the pipe, so a command the browser does not read holds up its caller only as long
    /// as the caller's context lasts.
    writes: mpsc::Sender<String>,
}

/// What the connection's callers share with the two tasks that own its pipes.
struct Shared {
    /// The bound on one message read and on the events a session keeps, in bytes.
    max_message: usize,
    state: Mutex<State>,
    /// Told of every event and of the connection's end.
    changed: Notify,
    closed: CancellationToken,
}

#[derive(Default)]
struct State {
    /// How the connection ended.
    ended: Option<Failure>,
    sent: i64,
    pending: HashMap<i64, Pending>,
    /// The kept events of each tracked session; the events of any other are dropped.
    sessions: HashMap<String, Events>,
    received: u64,
}

/// A command that waits for its reply. Dropping it tells the caller that the connection ended.
struct Pending {
    method: &'static str,
    reply: oneshot::Sender<Result<Option<Box<RawValue>>>>,
}

#[derive(Default)]
struct Events {
    items: VecDeque<Event>,
    /// The length of all their parameters.
    bytes: usize,
}

struct Event {
    number: u64,
    method: String,
    params: Box<RawValue>,
}

/// A message of the browser: a reply to a command when it has an id, an event otherwise.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Message<'a> {
    id: Option<i64>,
    method: Option<String>,
    #[serde(borrow)]
    params: Option<&'a RawValue>,
    session_id: Option<String>,
    #[serde(borrow)]
    result: Option<&'a RawValue>,
    #[serde(borrow)]
    error: Option<&'a RawValue>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Refusal {
    code: i64,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Attached {
    session_id: String,
}

impl Connection {
    /// Starts a connection that writes commands to one pipe and reads replies and events from the other. A message read
    /// is at most `max_message` bytes long. It is called inside a Tokio runtime.
    pub fn open(
        commands: impl AsyncWrite + Send + Unpin + 'static,
        replies: impl AsyncRead + Send + Unpin + 'static,
        max_message: usize,
    ) -> Connection {
        let sessions = HashMap::from([(BROWSER.to_owned(), Events::default())]);
        let shared = Arc::new(Shared {
            max_message,
            state: Mutex::new(State { sessions, ..State::default() }),
            changed: Notify::new(),
            closed: CancellationToken::new(),
        });
        let (writes, queue) = mpsc::channel(1);
        tokio::spawn(write(shared.clone(), commands, queue));
        tokio::spawn(read(shared.clone(), replies));
        Connection { shared, writes }
    }

    /// Ends the connection: commands in flight and later ones fail as [`Failure::Closed`].
    pub fn close(&self) {
        self.shared.end(Failure::Closed);
    }

    /// Sends a command to a session and reads the result of its reply; a reply without a result is the empty one. A
    /// session a command names is tracked from then on, so its events are kept for [`Connection::wait`].
    pub async fn call<T: Default + DeserializeOwned>(
        &self,
        ctx: &Ctx,
        session: &str,
        method: &'static str,
        params: impl Into<Option<Object>>,
    ) -> Result<T> {
        match self.request(ctx, session, method, params.into()).await? {
            Some(result) => jsjson::decode(result.get().as_bytes()).map_err(|_| Failure::Malformed(method)),
            None => Ok(T::default()),
        }
    }

    /// Sends a command as [`Connection::call`] does and answers its result unread.
    async fn request(
        &self,
        ctx: &Ctx,
        session: &str,
        method: &'static str,
        params: Option<Object>,
    ) -> Result<Option<Box<RawValue>>> {
        if ctx.is_ended() {
            return Err(Failure::Ended);
        }
        let (reply, answered) = oneshot::channel();
        let id = self.shared.state().expect(session, Pending { method, reply })?;
        let mut command = obj! { "id" => id, "method" => method };
        if let Some(params) = params {
            command.set("params", params);
        }
        if session != BROWSER {
            command.set("sessionId", session);
        }
        let answer = ctx.run(async {
            // A connection that ended has no writer any more, and its commands were dropped.
            let _ = self.writes.send(Value::from(command).to_json()).await;
            answered.await
        });
        let answer = answer.await;
        let mut state = self.shared.state();
        state.pending.remove(&id);
        match answer {
            Ok(Ok(answer)) => answer,
            Ok(Err(_)) => Err(state.ended.unwrap_or(Failure::Closed)),
            Err(_) => Err(Failure::Ended),
        }
    }

    /// Takes the first event of a method in a session whose parameters match, and waits for it when none is kept. Events
    /// that arrived before the call count, from when the session was first tracked; [`Connection::drain`] drops them when
    /// only a later event should do. `matches` returns promptly: the connection reads nothing meanwhile.
    pub async fn wait(
        &self,
        ctx: &Ctx,
        session: &str,
        method: &str,
        matches: impl Fn(&RawValue) -> bool,
    ) -> Result<Box<RawValue>> {
        let mut tested = 0;
        loop {
            // It is told of every change from here on, so none between the look and the wait is lost.
            let changed = self.shared.changed.notified();
            {
                let mut state = self.shared.state();
                if let Some(params) = state.track(session).take(method, &mut tested, &matches) {
                    return Ok(params);
                }
                if let Some(ended) = state.ended {
                    return Err(ended);
                }
            }
            ctx.run(changed).await.map_err(|_| Failure::Ended)?;
        }
    }

    /// Drops the kept events of a method in a session.
    pub fn drain(&self, session: &str, method: &str) {
        if let Some(events) = self.shared.state().sessions.get_mut(session) {
            events.items.retain(|event| event.method != method);
            events.bytes = events.items.iter().map(Event::len).sum();
        }
    }

    /// Stops keeping the events of a session and drops those it holds, for a session whose target is gone. A later
    /// command that names it tracks it again.
    pub fn forget(&self, session: &str) {
        self.shared.state().sessions.remove(session);
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.close();
    }
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Ends the connection with its first failure; every caller that waits is told.
    fn end(&self, failure: Failure) {
        {
            let mut state = self.state();
            if state.ended.is_some() {
                return;
            }
            state.ended = Some(failure);
            state.pending.clear();
        }
        self.closed.cancel();
        self.changed.notify_waiters();
    }

    /// Hands one message to the command it answers or to the events of its session. A message that is not JSON, answers no
    /// pending command or names an untracked session is dropped.
    fn dispatch(&self, message: &[u8]) {
        let text = String::from_utf8_lossy(message);
        let Ok(message) = serde_json::from_str::<Message>(&text) else { return };
        match message.id {
            Some(id) => self.state().answer(id, &message),
            None => {
                self.state().keep(message, self.max_message);
                self.changed.notify_waiters();
            }
        }
    }
}

impl State {
    /// Registers a command to the session and answers its id.
    fn expect(&mut self, session: &str, command: Pending) -> Result<i64> {
        if let Some(ended) = self.ended {
            return Err(ended);
        }
        self.track(session);
        self.sent += 1;
        self.pending.insert(self.sent, command);
        Ok(self.sent)
    }

    fn track(&mut self, session: &str) -> &mut Events {
        self.sessions.entry(session.to_owned()).or_default()
    }

    fn answer(&mut self, id: i64, message: &Message) {
        let Some(command) = self.pending.remove(&id) else { return };
        let answer = match (message.error, message.result) {
            // A refusal whose detail cannot be read is still one.
            (Some(error), _) => {
                Err(Failure::Refused(serde_json::from_str::<Refusal>(error.get()).unwrap_or_default().code))
            }
            (None, result) => Ok(result.map(ToOwned::to_owned)),
        };
        if command.method == ATTACH
            && let Ok(Some(result)) = &answer
            && let Ok(Attached { session_id }) = jsjson::decode(result.get().as_bytes())
            && !session_id.is_empty()
        {
            // The new session is tracked before the next message is read, so none of its first events is dropped.
            self.track(&session_id);
        }
        let _ = command.reply.send(answer);
    }

    fn keep(&mut self, message: Message, max_bytes: usize) {
        let Some(method) = message.method.filter(|method| !method.is_empty()) else { return };
        let Some(events) = self.sessions.get_mut(message.session_id.as_deref().unwrap_or(BROWSER)) else { return };
        self.received += 1;
        let params = message.params.unwrap_or(RawValue::NULL).to_owned();
        events.push(Event { number: self.received, method, params }, max_bytes);
    }
}

impl Events {
    fn push(&mut self, event: Event, max_bytes: usize) {
        self.bytes += event.len();
        self.items.push_back(event);
        while self.items.len() > EVENT_BUFFER || self.bytes > max_bytes {
            let Some(oldest) = self.items.pop_front() else { break };
            self.bytes -= oldest.len();
        }
    }

    /// Takes the first event after number `tested` that matches, or moves `tested` past them all.
    fn take(
        &mut self,
        method: &str,
        tested: &mut u64,
        matches: impl Fn(&RawValue) -> bool,
    ) -> Option<Box<RawValue>> {
        let new = |event: &Event| event.number > *tested && event.method == method && matches(&event.params);
        if let Some(index) = self.items.iter().position(new) {
            let event = self.items.remove(index)?;
            self.bytes -= event.len();
            return Some(event.params);
        }
        *tested = self.items.back().map_or(*tested, |last| last.number);
        None
    }
}

impl Event {
    fn len(&self) -> usize {
        self.params.get().len()
    }
}

/// Writes what is queued to the browser until the connection ends.
async fn write(shared: Arc<Shared>, mut commands: impl AsyncWrite + Unpin, mut queue: mpsc::Receiver<String>) {
    let written = async {
        while let Some(command) = queue.recv().await {
            if commands.write_all(format!("{command}\0").as_bytes()).await.is_err()
                || commands.flush().await.is_err()
            {
                return;
            }
        }
    };
    tokio::select! {
        () = shared.closed.cancelled() => {}
        () = written => shared.end(Failure::Closed),
    }
}

/// Reads the browser's messages until the connection ends.
async fn read(shared: Arc<Shared>, replies: impl AsyncRead + Unpin) {
    let mut replies = BufReader::with_capacity(64 * 1024, replies);
    let messages = async {
        let mut message = Vec::new();
        loop {
            // One byte past the bound tells a message over it, whether or not that message ever ends.
            let mut bounded = (&mut replies).take(shared.max_message as u64 + 1);
            let read = bounded.read_until(0, &mut message).await;
            match message.split_last() {
                Some((0, body)) if read.is_ok() => shared.dispatch(body),
                Some(_) if message.len() > shared.max_message => return Failure::Oversized,
                // A message the pipe ended in is dropped.
                _ => return Failure::Closed,
            }
            message.clear();
        }
    };
    tokio::select! {
        biased;
        () = shared.closed.cancelled() => {}
        failure = messages => shared.end(failure),
    }
}
