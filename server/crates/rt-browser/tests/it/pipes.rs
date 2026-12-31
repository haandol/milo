//! The browser's side of a connection's two pipes, held by the test.

use std::sync::{Arc, Mutex};

use ctx::Ctx;
use jsjson::{Object, Value};
use rt_browser::cdp::{Connection, Failure, Result};
use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, duplex};
use tokio::task::JoinHandle;

use crate::soon;

/// A bound no message of a test reaches unless it is about the bound.
pub const MESSAGE_BYTES: usize = 4 * 1024 * 1024;

pub struct Pipes {
    pub connection: Arc<Connection>,
    pub commands: BufReader<DuplexStream>,
    pub replies: DuplexStream,
}

/// A command as the browser receives it.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Command {
    pub id: i64,
    pub method: String,
    pub params: Option<Object>,
    pub session_id: Option<String>,
}

impl Command {
    /// A parameter; undefined when it is absent.
    pub fn param(&self, name: &str) -> Value {
        self.params.as_ref().map_or(Value::Undefined, |params| params.member(name).clone())
    }
}

/// What the tests' own commands answer.
#[derive(Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Answer {
    pub v: String,
}

pub fn answer(v: &str) -> Answer {
    Answer { v: v.to_owned() }
}

/// A context that has ended, for a wait that only takes what is kept.
pub fn ended() -> Ctx {
    let (ctx, guard) = Ctx::background().with_cancel();
    guard.cancel();
    ctx
}

impl Pipes {
    pub fn open(max_message: usize) -> Pipes {
        let (commands, theirs) = duplex(64 * 1024);
        let (replies, ours) = duplex(64 * 1024);
        let connection = Arc::new(Connection::open(commands, ours, max_message));
        Pipes { connection, commands: BufReader::new(theirs), replies }
    }

    /// The next command the connection wrote; None once it closed the pipe.
    pub async fn read(&mut self) -> Option<Command> {
        let mut raw = Vec::new();
        self.commands.read_until(0, &mut raw).await.unwrap();
        let (end, body) = raw.split_last()?;
        assert_eq!(*end, 0, "a command ends with a NUL");
        Some(jsjson::decode(body).expect("a command is JSON"))
    }

    pub async fn next(&mut self) -> Command {
        soon(self.read()).await.expect("the pipe is open")
    }

    /// Writes one message.
    pub async fn message(&mut self, message: impl AsRef<[u8]>) {
        soon(self.replies.write_all(&[message.as_ref(), b"\0"].concat())).await.unwrap();
    }

    pub async fn reply(&mut self, id: i64, result: &str) {
        self.message(format!(r#"{{"id":{id},"result":{result}}}"#)).await;
    }

    pub async fn event(&mut self, session: &str, method: &str, params: &str) {
        let session = if session.is_empty() { String::new() } else { format!(r#","sessionId":"{session}""#) };
        self.message(format!(r#"{{"method":"{method}","params":{params}{session}}}"#)).await;
    }

    /// Makes the connection read everything written before: it reads a reply after every earlier message.
    pub async fn settle(&mut self) {
        let fence = self.call("", "Settle.fence", None);
        let id = self.next().await.id;
        self.reply(id, "{}").await;
        assert_eq!(soon(fence).await.unwrap(), Ok(answer("")));
    }

    /// Starts a command that runs beside the test.
    pub fn call(&self, session: &str, method: &'static str, params: Option<Object>) -> JoinHandle<Result<Answer>> {
        self.call_in(Ctx::background(), session, method, params)
    }

    pub fn call_in(
        &self,
        ctx: Ctx,
        session: &str,
        method: &'static str,
        params: Option<Object>,
    ) -> JoinHandle<Result<Answer>> {
        let (connection, session) = (self.connection.clone(), session.to_owned());
        tokio::spawn(async move { connection.call(&ctx, &session, method, params).await })
    }

    /// Takes a kept event of a method, whatever its parameters.
    pub async fn kept(&self, session: &str, method: &str) -> Option<String> {
        let taken = soon(self.connection.wait(&ended(), session, method, |_| true)).await;
        match taken {
            Ok(params) => Some(params.get().to_owned()),
            Err(failure) => {
                assert_eq!(failure, Failure::Ended);
                None
            }
        }
    }

    /// Takes every kept event of a method, in order.
    pub async fn all_kept(&self, session: &str, method: &str) -> Vec<String> {
        let mut kept = Vec::new();
        while let Some(params) = self.kept(session, method).await {
            kept.push(params);
        }
        kept
    }
}

/// A browser that answers every command with the result its method has, `{}` when it has none, after the events that come
/// before it.
pub struct Scripted {
    pub connection: Arc<Connection>,
    received: Arc<Mutex<Vec<Command>>>,
}

impl Scripted {
    pub fn new(results: &[(&'static str, &str)]) -> Scripted {
        Scripted::with_events(results, &[])
    }

    pub fn with_events(results: &[(&'static str, &str)], events: &[(&'static str, &'static str)]) -> Scripted {
        let mut pipes = Pipes::open(MESSAGE_BYTES);
        let connection = pipes.connection.clone();
        let received = Arc::new(Mutex::new(Vec::new()));
        let record = received.clone();
        let results: Vec<_> = results.iter().map(|(method, result)| (*method, (*result).to_owned())).collect();
        let events = events.to_vec();
        tokio::spawn(async move {
            // The connection closes its pipe when the test drops it.
            pipes.connection = Arc::new(Connection::open(tokio::io::sink(), tokio::io::empty(), 0));
            while let Some(command) = pipes.read().await {
                record.lock().unwrap().push(command.clone());
                for (_, event) in events.iter().filter(|(method, _)| *method == command.method) {
                    pipes.message(event).await;
                }
                let result = results.iter().find(|(method, _)| *method == command.method);
                pipes.reply(command.id, result.map_or("{}", |(_, result)| result)).await;
            }
        });
        Scripted { connection, received }
    }

    /// The commands so far, in order.
    pub fn received(&self) -> Vec<Command> {
        self.received.lock().unwrap().clone()
    }
}
