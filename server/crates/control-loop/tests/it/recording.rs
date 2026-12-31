//! What the loop once did: each call with what it started from, what the features and the ports answered it and what they
//! wrote meanwhile, how its lease checks were answered and what it wrote itself.

use std::collections::{BTreeMap, HashSet};
use std::sync::LazyLock;

use control_loop::{PassOptions, RemoteOptions};
use jsjson::{Object, Value};
use replaytest::{Fixture, RecordedAudit, RecordedSecret, Records, unzipped};
use serde::Deserialize;
use store::Kind;

pub static RECORDING: LazyLock<Recording> = LazyLock::new(|| {
    #[derive(Deserialize)]
    struct Recorded {
        records: Vec<String>,
        states: Vec<BTreeMap<String, Vec<usize>>>,
        cases: Vec<Call>,
    }
    let text = unzipped(include_bytes!("../../testdata/typescript-control-loop.json.gz"));
    let Recorded { records, states, cases } = jsjson::decode(&text).expect("the recorded calls");
    Recording { fixture: Fixture::new(records, states, Vec::new()), calls: cases }
});

/// The kinds a call reads or writes.
pub const KINDS: [Kind; 28] = [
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
    Kind::PatternPeriods,
    Kind::FactoryDefinitions,
    Kind::FactoryLoopDefinitions,
    Kind::FactoryDrafts,
    Kind::ControlJobs,
    Kind::TicketStatuses,
    Kind::TicketReviews,
    Kind::EventConnections,
    Kind::EventReceipts,
];

pub struct Recording {
    /// The records and states the calls name; it has no cases.
    pub fixture: Fixture,
    pub calls: Vec<Call>,
}

/// One recorded call. A test changes a copy of it to meet other answers.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Call {
    /// The name of the test that made the call.
    pub test: String,
    /// The loop's method: `pass`, `remote` or `beside`.
    pub call: String,
    pub args: Args,
    pub now: i64,
    pub state: State,
    /// The calls on the features, in order.
    pub services: Vec<FeatureCall>,
    /// The answers of the source provider's probes.
    pub ports: Vec<Probe>,
    /// What each tracker that was asked for can do, by its name.
    pub capabilities: Object,
    /// How each lease check was answered: `ok` or the code of its failure.
    pub controls: Vec<String>,
    /// What the loop wrote itself.
    pub own: Vec<Write>,
    #[serde(default)]
    pub secrets: Vec<RecordedSecret>,
    #[serde(default)]
    pub sensitive: Vec<String>,
    /// The code of the public failure, or `thrown` for any other error.
    pub failure: Option<String>,
    /// The index of the records before the call; None for a loop without a store.
    pub before: Option<usize>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub struct Args {
    due: Option<HashSet<String>>,
    options: Options,
    pub until: Option<i64>,
}

/// The parts of a call that were left out or added.
#[derive(Clone, Copy, Default, Deserialize)]
#[serde(default)]
struct Options {
    tickets: Option<bool>,
    polls: Option<bool>,
    remote: Option<bool>,
    beside: Option<bool>,
    cleanup: bool,
    heads: bool,
}

/// What the loop did before the call. Nothing ran in it but the work beside it.
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct State {
    pub last_remote: i64,
    pub observing_factories: bool,
    pub writing_tickets: bool,
}

/// One call on a feature, with its answer or failure and what it wrote.
#[derive(Clone, Deserialize)]
pub struct FeatureCall {
    pub service: String,
    pub method: String,
    pub args: Value,
    #[serde(default)]
    pub answer: Value,
    pub failure: Option<String>,
    pub writes: Vec<Write>,
    /// When the answer came.
    pub now: i64,
}

#[derive(Clone, Deserialize)]
pub struct Probe {
    pub answer: Value,
    pub now: i64,
}

/// A record that was stored or an audit entry. One write is neither: a removed credential, which nothing read again.
#[derive(Clone, Deserialize)]
pub struct Write {
    /// The write's place among all of the call.
    seq: usize,
    kind: Option<String>,
    record: Option<usize>,
    audit: Option<RecordedAudit>,
}

impl Recording {
    /// The first recorded `call` of the tests whose name contains `test`.
    pub fn find(&self, test: &str, call: &str) -> &'static Call {
        let mut calls = RECORDING.calls.iter();
        let found = calls.find(|recorded| recorded.call == call && recorded.test.contains(test));
        found.unwrap_or_else(|| panic!("no recorded {call} of {test:?}"))
    }

    /// The records the call started from.
    pub fn before(&self, call: &Call) -> Records {
        call.before.map(|state| self.fixture.records(state)).unwrap_or_default()
    }
}

impl Call {
    pub fn due(&self) -> Option<&HashSet<String>> {
        self.args.due.as_ref()
    }

    pub fn pass_options(&self) -> PassOptions {
        let Options { tickets, polls, remote, beside, .. } = self.args.options;
        let [skip_tickets, skip_polls, skip_remote, skip_beside] =
            [tickets, polls, remote, beside].map(|part| part == Some(false));
        PassOptions { skip_tickets, skip_polls, skip_remote, skip_beside }
    }

    pub fn remote_options(&self) -> RemoteOptions {
        let Options { cleanup, heads, .. } = self.args.options;
        RemoteOptions { cleanup, heads }
    }

    /// The records the call left and its audit entries, each as [`audit_line`]: those before it, with every write of the
    /// loop, of the features and of the ports in their order.
    pub fn after(&self) -> (Records, Vec<String>) {
        let mut writes: Vec<&Write> = self.services.iter().flat_map(|call| &call.writes).chain(&self.own).collect();
        writes.sort_by_key(|write| write.seq);
        let (mut records, mut audits) = (RECORDING.before(self), Vec::new());
        for write in writes {
            if let Some((kind, record)) = write.record() {
                records.insert(kind, record.text("id"), record.to_json());
            }
            audits.extend(write.audit.as_ref().map(audit_line));
        }
        (records, audits)
    }
}

impl FeatureCall {
    pub fn name(&self) -> String {
        format!("{}.{}", self.service, self.method)
    }
}

impl Write {
    pub fn record(&self) -> Option<(Kind, Object)> {
        let kind = Kind::parse(self.kind.as_ref()?).expect("a recorded kind");
        Some((kind, RECORDING.fixture.record(self.record?)))
    }

    pub fn audit(&self) -> Option<&RecordedAudit> {
        self.audit.as_ref()
    }
}

/// The entry as one line, for the order of a project's entries.
pub fn audit_line(entry: &RecordedAudit) -> String {
    let RecordedAudit { project_id, actor_id, action, target_id, at } = entry;
    format!("{project_id} {actor_id} {action} {target_id} {at}")
}
