//! Recorded calls and the records they started from and left.

use std::collections::BTreeMap;
use std::io::Read;

use flate2::read::GzDecoder;
use jsjson::{Object, Value};
use serde::Deserialize;
use store::{Credential, Kind};
use storetest::{Document, State};

use crate::Records;
use crate::records::object;

/// The kinds that were listed after each call, in the order in which new records are matched.
pub const KINDS: [Kind; 21] = [
    Kind::Users,
    Kind::Memberships,
    Kind::Reviewers,
    Kind::Projects,
    Kind::Profiles,
    Kind::Baselines,
    Kind::Ontologies,
    Kind::Requests,
    Kind::Decisions,
    Kind::Runs,
    Kind::Pulls,
    Kind::Examples,
    Kind::Policies,
    Kind::Operations,
    Kind::Feedback,
    Kind::Reviews,
    Kind::Evolutions,
    Kind::EvaluationCases,
    Kind::Benchmarks,
    Kind::FactoryDefinitions,
    Kind::FactoryLoopDefinitions,
];

/// Recorded calls with the records they started from and left. A record is kept once, and so is a set of records, which
/// the calls name by its index.
pub struct Fixture {
    /// The kinds a replay compares: [`KINDS`] unless the calls were recorded with others. A record that a call writes in
    /// another kind goes unnoticed.
    pub kinds: Vec<Kind>,
    pub cases: Vec<Case>,
    records: Vec<Record>,
    states: Vec<BTreeMap<String, Vec<usize>>>,
}

/// A recorded record: its JSON as the store writes it, and the members the table has columns of.
struct Record {
    id: String,
    project_id: String,
    revision: i64,
    json: String,
}

/// One recorded call. A test changes a copy of it to start from another state or to meet other answers.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Case {
    /// The name of the test that made the call.
    pub test: String,
    pub service: String,
    pub call: String,
    pub args: Object,
    /// The time of the call, until the provider's first answer.
    pub now: i64,
    pub origins: Vec<String>,
    pub concurrency: usize,
    /// What the source provider was asked and answered, in order.
    pub source: Vec<SourceCall>,
    pub hooks: Vec<RecordedHook>,
    pub secrets: Vec<RecordedSecret>,
    /// The values the installation keeps out of every record.
    pub sensitive: Vec<String>,
    /// The index of the records before the call.
    pub before: usize,
    pub after: usize,
    /// None when a hook of the call wrote too: then `after` holds only what the hook found.
    pub audits: Option<Vec<RecordedAudit>>,
    /// The answer; null when the call failed or answered nothing.
    #[serde(default)]
    pub result: Value,
    /// The code of the public failure, or `thrown` for any other error.
    pub failure: Option<String>,
}

/// One question to the source provider with its answer.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceCall {
    /// The name of the port's operation, such as `containsCommit`.
    pub operation: String,
    pub connection: Object,
    pub credential: Credential,
    /// The arguments after the connection and the credential.
    pub input: Vec<Value>,
    #[serde(default)]
    pub answer: Value,
    #[serde(default)]
    pub failure: Option<String>,
    /// When the answer came.
    pub now: i64,
}

/// A function of another feature that the call used.
#[derive(Clone, Debug, Deserialize)]
pub struct RecordedHook {
    pub hook: String,
    pub args: Object,
}

/// A credential that a project of the call holds sealed.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordedSecret {
    pub project_id: String,
    pub id: String,
    pub credential: Credential,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordedAudit {
    pub project_id: String,
    pub actor_id: String,
    pub action: String,
    pub target_id: String,
    pub at: i64,
}

/// The text of a compressed fixture.
pub fn unzipped(gzip: &[u8]) -> Vec<u8> {
    let mut text = Vec::new();
    GzDecoder::new(gzip).read_to_end(&mut text).expect("a gzipped fixture");
    text
}

impl Fixture {
    /// Reads a gzipped fixture: an object with the members `records`, `states` and `cases`. It takes a second or more, so
    /// a test binary does it once.
    pub fn read(gzip: &[u8]) -> Fixture {
        #[derive(Deserialize)]
        struct Recording {
            records: Vec<String>,
            states: Vec<BTreeMap<String, Vec<usize>>>,
            cases: Vec<Case>,
        }
        let recording: Recording = jsjson::decode(&unzipped(gzip)).expect("a fixture");
        Fixture::new(recording.records, recording.states, recording.cases)
    }

    /// A fixture of these records' JSON, states and calls. A state names its records by their index, by kind.
    pub fn new(records: Vec<String>, states: Vec<BTreeMap<String, Vec<usize>>>, cases: Vec<Case>) -> Fixture {
        Fixture { kinds: KINDS.to_vec(), cases, records: records.into_iter().map(Record::read).collect(), states }
    }

    /// The first recorded call `call` of the tests whose name contains `test`, or the one after `skip` such calls.
    pub fn find(&self, test: &str, call: &str, skip: usize) -> &Case {
        let mut found = self.cases.iter().filter(|case| case.call == call && case.test.contains(test));
        found.nth(skip).unwrap_or_else(|| panic!("no recorded {call} call in {test:?}"))
    }

    /// The record with this index.
    pub fn record(&self, index: usize) -> Object {
        object(&self.records[index].json)
    }

    /// The records of the state with this index.
    pub fn records(&self, state: usize) -> Records {
        let mut records = Records::default();
        for (kind, record) in self.state(state) {
            let kind = Kind::parse(kind).unwrap_or_else(|| panic!("a recorded kind {kind}"));
            records.insert(kind, record.id.clone(), record.json.clone());
        }
        records
    }

    /// The same records as a table holds them, at their revisions.
    pub fn documents(&self, state: usize) -> State {
        let document = |(kind, record): (&str, &Record)| {
            Document::new(kind, &record.id, &record.project_id, record.revision, &record.json)
        };
        State { documents: self.state(state).map(document).collect(), ..State::default() }
    }

    fn state(&self, index: usize) -> impl Iterator<Item = (&str, &Record)> {
        let kinds = self.states[index].iter();
        kinds.flat_map(move |(kind, records)| records.iter().map(move |record| (&**kind, &self.records[*record])))
    }
}

impl Record {
    fn read(json: String) -> Record {
        let record = object(&json);
        Record {
            id: record.text("id"),
            project_id: record.text("projectId"),
            revision: record.number("revision").unwrap_or_default() as i64,
            json,
        }
    }
}

impl Case {
    /// The user who made the call; empty for a call without one.
    pub fn actor_id(&self) -> String {
        self.args.object("actor").map(|actor| actor.text("id")).unwrap_or_default()
    }

    /// The recorded audit entries as [`World::audits`](crate::World::audits) answers those of a store.
    pub fn audits(&self) -> Option<Vec<String>> {
        let audits = self.audits.as_ref()?.iter().map(|entry| {
            format!("{} {} {} {} {}", entry.project_id, entry.actor_id, entry.action, entry.target_id, entry.at)
        });
        let mut audits: Vec<String> = audits.collect();
        audits.sort_unstable();
        Some(audits)
    }

    /// The recorded hook calls as [`HookCalls`](crate::HookCalls) notes them.
    pub fn hooks(&self) -> Vec<String> {
        self.hooks.iter().map(|hook| format!("{} {}", hook.hook, hook.args.text("id"))).collect()
    }
}
