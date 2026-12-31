use std::collections::BTreeMap;
use std::sync::LazyLock;

use jsjson::{Object, Value};
use replaytest::{Fixture, RecordedSecret, Records, unzipped};
use serde::Deserialize;
use store::Kind;
use storetest::State;

/// What recorded tests of the control plane did: each call they made with the records, the credentials and the time it
/// started from, the questions it asked its ports with their answers, and what it answered and left.
pub struct Recorded {
    pub cases: Vec<Case>,
    records: Fixture,
}

/// One recorded test. Its calls are in the order the test made them.
#[derive(Debug, Deserialize)]
pub struct Case {
    /// The file, the groups and the test, separated by ` > `.
    pub name: String,
    pub file: String,
    pub calls: Vec<Call>,
}

/// One recorded call: a pass (`dispatchPass`), a conductor's step (`conductorStep`) or the record of its end
/// (`recordConductorEnd`), the control jobs' `jobs.<method>`, or a run's step alone (`runs.advance`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Call {
    pub call: String,
    pub args: Value,
    /// When the call began and ended.
    pub now: i64,
    pub now_after: i64,
    /// The index of the records before the call, and after it.
    pub before: usize,
    pub after: usize,
    pub secrets: Vec<RecordedSecret>,
    /// The values the installation keeps out of every record.
    pub sensitive: Vec<String>,
    /// The answer; null when the call failed or answered nothing.
    #[serde(default)]
    pub answer: Value,
    /// The code of the public failure, `invalid_input` for a malformed input, or `thrown` for any other error.
    #[serde(default)]
    pub failure: Option<String>,
    /// Whether someone else wrote records while the call ran, so that `before` and `after` may hold those writes.
    pub overlapping: bool,
    pub ports: Vec<PortCall>,
}

/// One question to a port: `runner`, `conductors`, `source` or `events`.
#[derive(Debug, Deserialize)]
pub struct PortCall {
    pub port: String,
    pub operation: String,
    /// The arguments with the connection, an object, as the first one of a source or tracker question. A credential is
    /// `[credential]`, a function `[function]`, and a deep record its id and revision.
    pub args: Vec<Value>,
    #[serde(default)]
    pub answer: Value,
    #[serde(default)]
    pub failure: Option<String>,
    /// What the failure is: `domain`, `infrastructure`, `detached` or `thrown`.
    #[serde(default)]
    pub kind: Option<String>,
    /// Whether the port had not answered when the call ended.
    pub pending: bool,
}

static RECORDED: LazyLock<Recorded> = LazyLock::new(Recorded::read);

/// The recording, which is read once.
pub fn recorded() -> &'static Recorded {
    &RECORDED
}

impl Recorded {
    fn read() -> Recorded {
        #[derive(Deserialize)]
        struct Recording {
            records: Vec<String>,
            states: Vec<BTreeMap<String, Vec<usize>>>,
            tests: Vec<Case>,
        }
        let text = unzipped(include_bytes!("../testdata/typescript-control.json.gz"));
        let recording: Recording = jsjson::decode(&text).expect("the recorded tests");
        let records = Fixture::new(recording.records, recording.states, Vec::new());
        Recorded { cases: recording.tests, records }
    }

    /// The one recorded test whose name contains `name`.
    pub fn case(&self, name: &str) -> &Case {
        let found: Vec<&Case> = self.cases.iter().filter(|case| case.name.contains(name)).collect();
        match *found {
            [case] => case,
            _ => {
                panic!("{name:?} is in the names of {:?}", found.iter().map(|case| &case.name).collect::<Vec<_>>())
            }
        }
    }

    /// The records of the state with this index.
    pub fn records(&self, state: usize) -> Records {
        self.records.records(state)
    }

    /// The same records as a table holds them, at their revisions.
    pub fn documents(&self, state: usize) -> State {
        self.records.documents(state)
    }
}

impl Case {
    /// The recorded call `call` after `skip` such calls.
    pub fn call(&self, call: &str, skip: usize) -> &Call {
        let mut found = self.calls.iter().filter(|recorded| recorded.call == call);
        found.nth(skip).unwrap_or_else(|| panic!("{}: no {call} call after {skip} of them", self.name))
    }

    /// The questions that the test's calls asked the port with this operation, in order.
    pub fn asked<'a>(&'a self, port: &'a str, operation: &'a str) -> impl Iterator<Item = &'a PortCall> {
        let ports = self.calls.iter().flat_map(|call| &call.ports);
        ports.filter(move |asked| asked.port == port && asked.operation == operation)
    }

    /// The matching records of the kind as they were recorded first: what the test wrote while one of its calls ran, or
    /// between them.
    pub fn first(&self, kind: Kind, matches: impl Fn(&Object) -> bool) -> Vec<Object> {
        let states = self.calls.iter().flat_map(|call| [call.after, call.before]);
        let matching = |state| recorded().records(state).objects(kind).into_iter().filter(&matches).collect();
        states.map(matching).find(|found: &Vec<Object>| !found.is_empty()).unwrap_or_default()
    }
}

impl PortCall {
    /// The answer; None when there was none, or null.
    pub fn answered(&self) -> Option<&Value> {
        Some(&self.answer).filter(|answer| !answer.is_nullish())
    }
}
