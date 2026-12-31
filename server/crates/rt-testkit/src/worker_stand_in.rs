//! The plan of the scripted runtime worker, a stand-in for `runtime-worker`, and what it logs.

use std::path::{Path, PathBuf};

use jsjson::{Object, Value};
use serde::{Deserialize, Serialize};

/// The file in the worker's directory that states its plan.
pub const PLAN: &str = "plan.json";

/// The file in the worker's directory it logs to: one JSON object per line, with its own number as `pid`, each message
/// it `received`, and the number of a process it started as `background` or `apart`.
pub const LOG: &str = "log.jsonl";

/// What the program `worker-stand-in` does, by what it was told. Without a step for a message it goes on
/// reading; once its channel ended it exits with 0.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Plan {
    /// Before it reads its first message.
    pub start: Vec<Step>,
    pub launch: Vec<Step>,
    pub run: Vec<Step>,
    pub cancel: Vec<Step>,
    pub stall: Vec<Step>,
    /// Once its channel ended.
    pub end: Vec<Step>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Step {
    /// Writes a line to its channel.
    Send(String),
    /// Does nothing for so many milliseconds.
    Wait(u64),
    /// Closes its channel and lives on.
    Disconnect,
    /// Exits with the code, which also closes its channel.
    Exit(i32),
    /// Starts a process in its own group, without its channel, that appends to this file until it is ended.
    Background(PathBuf),
    /// Starts a process outside its group that holds its channel open.
    Apart,
}

/// A stand-in in a directory of its own.
pub struct StandIn {
    directory: PathBuf,
}

impl StandIn {
    pub fn new(directory: impl Into<PathBuf>, plan: &Plan) -> StandIn {
        let directory = directory.into();
        let plan = jsjson::encode(plan).expect("a plan is written as JSON");
        std::fs::write(directory.join(PLAN), plan).expect("the plan is written");
        StandIn { directory }
    }

    /// The executable and its arguments.
    pub fn command(&self) -> Vec<String> {
        [&crate::program("worker-stand-in"), &self.directory].map(|path| text(path)).into()
    }

    /// What it logged so far; empty when it never ran.
    pub fn log(&self) -> Vec<Object> {
        let log = std::fs::read(self.directory.join(LOG)).unwrap_or_default();
        let lines = log.split(|byte| *byte == b'\n').filter(|line| !line.is_empty());
        let entry = |line| match jsjson::parse_bytes(line) {
            Ok(Value::Object(entry)) => entry,
            other => panic!("a log entry is no object: {other:?}"),
        };
        lines.map(entry).collect()
    }

    /// The messages it received so far, in order.
    pub fn received(&self) -> Vec<Object> {
        self.log().iter().filter_map(|entry| entry.object("received").cloned()).collect()
    }

    /// The number of a process it logged under this name.
    pub fn number(&self, name: &str) -> Option<i32> {
        self.log().iter().find_map(|entry| entry.number(name)).map(|number| number as i32)
    }
}

fn text(path: &Path) -> String {
    path.to_str().expect("a test's path is text").to_owned()
}
