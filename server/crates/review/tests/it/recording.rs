//! The recorded behaviour of the review services: what they answered and wrote for the records of an earlier state.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use cstore::{EvolutionTarget, Operation, Review, RunStatus};
use jsjson::{Object, Value, obj};
use replaytest::Records;
use serde::Deserialize;
use store::{Credential, Kind};
use storetest::{Document, State};

pub static RECORDING: LazyLock<Recording> = LazyLock::new(|| {
    jsjson::decode(include_bytes!("../../testdata/typescript-review.json")).expect("the recording")
});

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Recording {
    /// The time of every call.
    pub now: i64,
    pub project_id: String,
    pub credential: ProjectCredential,
    /// The kinds whose records are held with every revision they had.
    history: Vec<Kind>,
    pub merge_stopped: BTreeMap<String, String>,
    /// The records, which the states name by their place here.
    pool: Vec<Object>,
    pub syncs: Vec<Sync>,
    pub admissions: Vec<Admission>,
    pub target_state: Before,
    pub targets: Vec<Target>,
    pub adoptions: Vec<Adoption>,
    pub iterations: Vec<Iteration>,
    pub variants: Vec<Iteration>,
    pub terminal: Vec<Reviewable>,
    pub digests: Vec<Digest>,
    pub tier_writes: Vec<TierWrite>,
    pub merges: Vec<Merge>,
}

/// The project's credential, which no review may show.
#[derive(Deserialize)]
pub struct ProjectCredential {
    pub id: String,
    #[serde(flatten)]
    pub credential: Credential,
}

/// The records a call started from, by kind: each with the revisions it had, oldest first.
pub type Before = BTreeMap<Kind, Vec<Vec<usize>>>;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Sync {
    pub name: String,
    pub project_id: Option<String>,
    pub before: Before,
    after: BTreeMap<Kind, Vec<usize>>,
    /// Whether a second scan wrote nothing.
    pub stable: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Admission {
    pub name: String,
    pub state: Before,
    pub review: Review,
    pub actor_id: String,
    pub failure: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Target {
    pub name: String,
    #[serde(rename = "ref")]
    pub reference: EvolutionTarget,
    pub project_id: String,
    pub failure: Option<String>,
    pub record: Value,
}

#[derive(Deserialize)]
pub struct Adoption {
    pub name: String,
    pub state: Before,
    pub id: String,
    pub failure: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Iteration {
    pub run: Object,
    pub iteration_id: String,
    /// The one the run records.
    #[serde(default)]
    pub recorded: Option<String>,
}

#[derive(Deserialize)]
pub struct Reviewable {
    pub status: RunStatus,
    pub terminal: bool,
}

#[derive(Deserialize)]
pub struct Digest {
    pub evidence: Object,
    pub digest: String,
    pub recorded: String,
}

#[derive(Deserialize)]
pub struct TierWrite {
    operation: Object,
    pub unsettled: bool,
}

impl TierWrite {
    /// What the recording says of a tier write is made up. The rules ask only whether an operation is one.
    pub fn operation(&self) -> Operation {
        let mut operation = self.operation.clone();
        if operation.truthy("tierWrite") {
            operation.set("tierWrite", obj! { "kind" => "tier_label" });
        }
        jsjson::from_value(operation.into()).expect("an operation")
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Merge {
    /// The id of an operation of the tier writes.
    pub operation: String,
    pub pull_id: String,
    pub head: Option<String>,
    pub unclear: bool,
}

impl Recording {
    pub fn sync(&self, name: &str) -> &Sync {
        self.syncs.iter().find(|sync| sync.name == name).unwrap_or_else(|| panic!("no recorded sync {name}"))
    }

    /// What a table holds before a call. A record recorded at its last revision alone is held as if it had been written
    /// that often.
    pub fn state(&self, before: &Before) -> State {
        let mut state = State::default();
        for (kind, records) in before {
            for revisions in records {
                let mut history: Vec<Document> = match revisions.as_slice() {
                    [only] if !self.history.contains(kind) => {
                        let record = &self.pool[*only];
                        let last = record.number("revision").expect("a revision") as i64;
                        (1..=last).map(|revision| document(*kind, record, revision)).collect()
                    }
                    all => {
                        (1..).zip(all).map(|(revision, at)| document(*kind, &self.pool[*at], revision)).collect()
                    }
                };
                state.documents.extend(history.pop());
                state.revisions.extend(history);
            }
        }
        state
    }

    pub fn after(&self, sync: &Sync) -> Records {
        let mut records = Records::default();
        for (kind, places) in &sync.after {
            for record in places.iter().map(|at| &self.pool[*at]) {
                records.insert(*kind, record.text("id"), record.to_json());
            }
        }
        records
    }
}

pub fn document(kind: Kind, record: &Object, revision: i64) -> Document {
    let body = record.clone().with("revision", revision);
    Document::new(kind.as_str(), record.text("id"), record.text("projectId"), revision, body.to_json())
}
