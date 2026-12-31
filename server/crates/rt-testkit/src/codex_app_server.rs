//! The plan of the scripted app-server, a stand-in for `codex app-server`, and what it logs.

use std::path::{Path, PathBuf};

use jsjson::{Object, Value, arr, obj};
use serde::{Deserialize, Serialize};

/// What the program `codex-app-server` does. It reads the plan's JSON from the file its one argument names.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Plan {
    /// Where it appends one JSON object per line: its own `pid`, each message it `received`, each `response` to a
    /// request it made, the number of a `background` process it started, and the `end` of its input.
    pub log: PathBuf,
    /// Never answers `turn/start`.
    pub silent: bool,
    /// How long it takes to answer `initialize`.
    pub initialize_delay_ms: u64,
    /// The turns in order; the last one is taken again by every later turn.
    pub turns: Vec<Turn>,
}

/// One turn of the scripted app-server.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Turn {
    /// The files it writes, by path from its working directory, and their content.
    pub write: Vec<(String, String)>,
    /// Its final answer; None is [`change`].
    pub answer: Option<Value>,
    /// The input and output totals of the thread it reports, one report each.
    pub usage: Vec<(i64, i64)>,
    /// The `rateLimits` of the account it reports.
    pub rate_limits: Option<Value>,
    /// What it asks of the client before it goes on.
    pub request: Option<Request>,
    /// Starts a process that appends to this file until it is ended.
    pub background: Option<String>,
    /// Reports its usage once the turn started and writes nothing more.
    pub stall: bool,
    /// Writes one line longer than any message may be instead of answering.
    pub flood: bool,
}

/// What a turn asks of the client. After an answer the client refused to give, the turn waits for its interruption.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Request {
    UserInput,
    Approval,
    Tool,
}

/// The answer of a turn whose plan names none.
pub fn change() -> Object {
    obj! {
        "kind" => "change", "changes" => arr![], "checks" => arr![], "summary" => "Answer updated.",
        "scopeChanged" => false,
    }
}

/// The entries of a scripted app-server's log.
pub fn log(path: &Path) -> Vec<Object> {
    let text = std::fs::read_to_string(path).expect("the app-server wrote its log");
    let entry = |line| match jsjson::parse(line) {
        Ok(Value::Object(entry)) => entry,
        other => panic!("a log entry is no object: {other:?}"),
    };
    text.lines().map(entry).collect()
}
