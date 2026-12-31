use std::collections::BTreeMap;

use base::Error;
use connectors::source::CommitLimitExceeded;
use domain::Code;
use jsjson::{Object, Value};
use platform::Dependencies;
use ports::{InfrastructureFailure, WorkDetached};
use serde::Deserialize;
use store::Kind;
use storetest::State;

use crate::fixture::RecordedSecret;
use crate::{Records, unzipped};

/// Recorded calls with the records they started from and left, the credentials of their projects and what a replay of
/// them goes by.
pub struct Fixture {
    pub cases: Vec<Case>,
    pub rules: Rules,
    records: crate::Fixture,
    secrets: BTreeMap<String, RecordedSecret>,
}

/// What a replay of a service goes by.
pub struct Rules {
    /// The kinds a call reads or writes, which are compared after it.
    pub kinds: &'static [Kind],
    /// The kinds of which the services write new records themselves. When a recorded answer came with changed records, a
    /// new one of these was written by the service and not by the provider.
    pub created: &'static [Kind],
    /// The actions the services audit: when a recorded answer came with changed records, the recorded audit entries of
    /// other actions are those of that change and not compared. None compares every entry.
    pub own_actions: Option<&'static [&'static str]>,
    /// Completes the dependencies of the calls' context.
    pub configure: fn(Dependencies) -> Dependencies,
    /// What a question is compared as: its operation and its input as [`sorted_json`](super::sorted_json). It is for
    /// what the contract changed since the recording.
    pub asked: fn(&str, String) -> String,
}

/// One recorded call. A test changes a copy of it to start from another state or to meet other answers.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Case {
    /// The name of the test that made the call.
    pub test: String,
    pub call: String,
    pub args: Object,
    /// The time of the call, until the first answer.
    pub now: i64,
    pub source: Vec<Call>,
    pub runner: Vec<Call>,
    /// What each tracker that was asked for can do, by its name.
    pub capabilities: Object,
    /// The functions of other features that the call used: `hook`, `args` and, where it answered, `answer` or `failure`.
    pub hooks: Vec<Object>,
    /// Whether a request waited for its ticket: `request`, `revision` and `waits`.
    pub waits: Vec<Object>,
    /// The records that failed before they were written: `changes` and `failure`.
    pub faults: Vec<Object>,
    /// The index of the records before the call.
    pub before: usize,
    pub after: usize,
    /// None when a hook of the call wrote too: then `result` and `audits` hold what the hook left.
    pub audits: Option<Vec<Object>>,
    /// The answer; null when the call failed or answered nothing.
    pub result: Value,
    /// The code of the public failure, or `thrown` for any other error.
    pub failure: Option<String>,
    /// What the failure is, such as `infrastructure`, where the recording tells.
    pub kind: Option<String>,
}

/// One question to the source provider or the runner with its answer.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Call {
    /// The name of the port's operation, such as `containsCommit`.
    pub operation: String,
    /// The arguments after the connection and the credential for the provider, and the runner's input.
    pub input: Value,
    pub answer: Value,
    pub failure: Option<String>,
    pub kind: Option<String>,
    /// The commit was refused as too large.
    pub limit: bool,
    /// What came of checking Milo's authority for a write: `ok` or the failure's code.
    pub authorized: Option<String>,
    /// When the answer came; None leaves the time.
    pub now: Option<i64>,
    /// The records as they were changed before the authority was checked.
    pub before_authorize: Option<usize>,
    /// The records as they were changed after it.
    pub after_answer: Option<usize>,
    /// The change was the test's own work, such as another call, so all of its new records are the change's.
    pub injected: bool,
    /// What the runner told the step before it answered.
    pub lifecycle: Vec<Object>,
}

impl Fixture {
    /// Reads a gzipped fixture: an object with the members `records`, `states`, `secrets` and `cases`. It takes a second
    /// or more, so a test binary does it once.
    pub fn read(gzip: &[u8], rules: Rules) -> Fixture {
        #[derive(Deserialize)]
        struct Recording {
            records: Vec<String>,
            states: Vec<BTreeMap<String, Vec<usize>>>,
            secrets: BTreeMap<String, Object>,
            cases: Vec<Case>,
        }
        let recording: Recording = jsjson::decode(&unzipped(gzip)).expect("a fixture");
        let secret = |(id, secret): (String, Object)| {
            let secret = jsjson::from_value(secret.with("id", id.clone()).into()).expect("a recorded credential");
            (id, secret)
        };
        Fixture {
            cases: recording.cases,
            rules,
            records: crate::Fixture::new(recording.records, recording.states, Vec::new()),
            secrets: recording.secrets.into_iter().map(secret).collect(),
        }
    }

    /// The first recorded `call` of the tests whose name contains `test`.
    pub fn find(&self, test: &str, call: &str) -> &Case {
        let mut cases = self.cases.iter();
        cases
            .find(|case| case.call == call && case.test.contains(test))
            .unwrap_or_else(|| panic!("no recorded {call} call in {test:?}"))
    }

    /// The records of the state with this index.
    pub fn records(&self, state: usize) -> Records {
        self.records.records(state)
    }

    /// The same records as a table holds them, at their revisions.
    pub fn documents(&self, state: usize) -> State {
        self.records.documents(state)
    }

    /// Whether the store reads every record the call started from. A recorded test may have stored one the contract
    /// refuses, and then its call says nothing of the service.
    pub fn is_canonical(&self, case: &Case) -> bool {
        let documents = self.documents(case.before).documents;
        documents.iter().all(|document| cstore::validate(&document.kind, document.body.as_bytes()).is_ok())
    }

    /// The credentials of the projects that the call started from.
    pub(super) fn secrets(&self, case: &Case) -> Vec<&RecordedSecret> {
        let secret = |project: Object| {
            let secret = self.secrets.get(&project.object("connection")?.text("credentialId"))?;
            (secret.project_id == project.text("id")).then_some(secret)
        };
        self.records(case.before).objects(Kind::Projects).into_iter().filter_map(secret).collect()
    }
}

impl Case {
    /// Whether a recorded answer of the call came with changed records.
    pub fn met_changes(&self) -> bool {
        let mut calls = self.source.iter().chain(&self.runner);
        calls.any(|call| call.before_authorize.is_some() || call.after_answer.is_some())
    }
}

impl Call {
    pub(super) fn error(&self) -> Option<Error> {
        let failure = self.failure.as_deref()?;
        let code = || Code::parse(failure).expect("a recorded failure's code");
        Some(match self.kind.as_deref() {
            Some("detached") => WorkDetached.into(),
            Some("infrastructure") => InfrastructureFailure::new(code()).into(),
            _ if self.limit => CommitLimitExceeded.into(),
            _ if failure == "thrown" => Error::msg("the port failed"),
            _ => code().error(),
        })
    }
}
