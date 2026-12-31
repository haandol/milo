//! What the composed services once did with the change of one request: its publication, its merge and the same merge read
//! again, and then the removal of a ticket and the cancellation of its queued work.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use cruntime::TicketEvent;
use jsjson::{Object, Value};
use replaytest::{Case, Fixture, RecordedSecret, Records, SourceCall, unzipped};
use serde::Deserialize;
use store::Kind;

pub static RECORDING: LazyLock<Recording> =
    LazyLock::new(|| Recording::read(include_bytes!("../../testdata/typescript-services.json.gz")));

pub struct Recording {
    ids: BTreeMap<String, String>,
    /// The tracker's word that the ticket is gone.
    pub removed: TicketEvent,
    /// The steps, each a call of its name.
    pub steps: Fixture,
    points: BTreeMap<String, Vec<Point>>,
}

/// One number a step sent.
#[derive(Clone, Deserialize)]
pub struct Point {
    pub name: String,
    pub value: f64,
    pub attributes: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct Step {
    now: i64,
    before: Before,
    source: Vec<Asked>,
    after: BTreeMap<String, Vec<Object>>,
    telemetry: Vec<Batch>,
}

#[derive(Deserialize)]
struct Before {
    records: BTreeMap<String, Vec<Object>>,
    secrets: Vec<RecordedSecret>,
}

/// One question to the source provider. Each was answered.
#[derive(Deserialize)]
struct Asked {
    operation: String,
    answer: Object,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Batch {
    points: Vec<Point>,
}

/// The origins of the recorded installation.
const ORIGINS: [&str; 2] = ["https://api.github.com", "https://codecommit.ap-northeast-1.amazonaws.com"];

impl Recording {
    fn read(gzip: &[u8]) -> Recording {
        #[derive(Deserialize)]
        struct Recorded {
            ids: BTreeMap<String, String>,
            removed: TicketEvent,
            steps: BTreeMap<String, Step>,
        }
        let recorded: Recorded = jsjson::decode(&unzipped(gzip)).expect("the recorded steps");
        let (mut records, mut states, mut cases) = (Vec::new(), Vec::new(), Vec::new());
        let mut points = BTreeMap::new();
        for (name, step) in recorded.steps {
            let sent = step.telemetry.iter().flat_map(|batch| batch.points.iter().cloned());
            points.insert(name.clone(), sent.collect());
            let mut state = |of_kinds: &BTreeMap<String, Vec<Object>>| {
                let mut state = BTreeMap::new();
                for (kind, held) in of_kinds {
                    let first = records.len();
                    records.extend(held.iter().map(Object::to_json));
                    state.insert(kind.clone(), (first..records.len()).collect());
                }
                states.push(state);
                states.len() - 1
            };
            let (before, after) = (state(&step.before.records), state(&step.after));
            cases.push(case(name, step, before, after));
        }
        Recording {
            ids: recorded.ids,
            removed: recorded.removed,
            steps: Fixture::new(records, states, cases),
            points,
        }
    }

    pub fn step(&self, name: &str) -> &Case {
        self.steps.find("", name, 0)
    }

    /// The records the step left.
    pub fn after(&self, step: &str) -> Records {
        self.steps.records(self.step(step).after)
    }

    /// The numbers of this name that the step sent.
    pub fn points(&self, step: &str, name: &str) -> Vec<&Point> {
        self.points[step].iter().filter(|point| point.name == name).collect()
    }

    /// The id the recording gives this name.
    pub fn id(&self, name: &str) -> &str {
        &self.ids[name]
    }
}

/// The step as a call on the services. Of a question only the operation and the answer were recorded, which tells of what
/// was asked; each was asked with the credential of the project's connection.
fn case(name: String, step: Step, before: usize, after: usize) -> Case {
    let project = step.before.records[Kind::Projects.as_str()].first().expect("the project");
    let credential_id = project.object("connection").expect("its connection").text("credentialId");
    let secrets = step.before.secrets;
    let secret = secrets.iter().find(|secret| secret.id == credential_id).expect("the connection's credential");
    let source = step.source.into_iter().map(|asked| {
        let of_answer = |key: &str| asked.answer.member(key).clone();
        let input = match asked.operation.as_str() {
            "pull" => vec![of_answer("remoteId")],
            "publish" => vec![of_answer("branch"), of_answer("baseSha")],
            operation => panic!("an unknown question {operation}"),
        };
        SourceCall {
            input,
            answer: asked.answer.into(),
            operation: asked.operation,
            connection: Object::new(),
            credential: secret.credential.clone(),
            failure: None,
            now: step.now,
        }
    });
    Case {
        test: String::new(),
        service: String::new(),
        call: name,
        args: Object::new(),
        now: step.now,
        origins: ORIGINS.map(str::to_owned).to_vec(),
        concurrency: 2,
        source: source.collect(),
        hooks: Vec::new(),
        secrets,
        sensitive: Vec::new(),
        before,
        after,
        audits: None,
        result: Value::Null,
        failure: None,
    }
}
