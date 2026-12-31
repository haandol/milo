//! The recorded calls of the runs: what each was given, what its ports and followers answered, and what came of it.

use std::ops::Range;
use std::sync::LazyLock;

use base::Error;
use connectors::source::CommitLimitExceeded;
use cruntime::ModelCall;
use cstore::{Run, RunKind};
use domain::Code;
use jsjson::{Object, Value};
use liquid::TemplateError;
use ports::{InfrastructureFailure, ModelCallRound, WorkDetached, WorkResult};
use replaytest::{Case, Fixture, unzipped};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use store::Kind;
use storetest::Document;

pub static RECORDING: LazyLock<Recording> =
    LazyLock::new(|| Recording::read(include_bytes!("../../testdata/typescript-runs.json.gz")));

/// The kinds that were listed before and after each call.
const KINDS: [Kind; 28] = [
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
    Kind::FactoryDrafts,
    Kind::RuntimeExecutions,
    Kind::TicketReviews,
    Kind::TicketStatuses,
    Kind::EventConnections,
    Kind::Screens,
    Kind::PatternPeriods,
];

/// The recording, which has 150 MB of text: each call is read when it is asked for.
pub struct Recording {
    /// The records and states the calls name; it has no cases.
    pub fixture: Fixture,
    text: Vec<u8>,
    calls: Vec<Range<usize>>,
}

/// One recorded call, whose arguments and recorded answers are in `args` and `replay` instead of in the case.
#[derive(Clone)]
pub struct Call {
    pub case: Case,
    pub args: Args,
    pub replay: Replay,
}

/// The arguments of the calls; each has those of its method.
#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Args {
    pub actor: Object,
    pub project_id: String,
    pub kind: String,
    pub request_id: Option<String>,
    pub options: ReviewOptions,
    pub task: Task,
    pub run_id: String,
    pub revision: f64,
    pub input: SettlementInput,
    pub admitted_before: Value,
    pub picks: bool,
    pub horizon: Option<f64>,
    pub conductor: String,
    pub slice_ms: i64,
    pub ended: Vec<String>,
    pub step: Step,
}

#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReviewOptions {
    pub review_id: String,
    pub review_revision: f64,
}

#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Task {
    pub pull_id: String,
    pub kind: Option<RunKind>,
    pub head_sha: String,
    pub base_sha: String,
    pub fingerprint: String,
    pub failures: Option<Vec<Value>>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub struct SettlementInput {
    pub revision: f64,
    pub reason: String,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub struct Step {
    pub resuming: bool,
    pub attach: Option<String>,
}

/// What a call asked of its ports and told its followers, each in order.
#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Replay {
    pub runner: Vec<RunnerCall>,
    pub conductors: Vec<ConductorCall>,
    /// The time the conductor port stated for a first step.
    pub first_step_ms: Option<i64>,
    /// Whether the runner could read executions again.
    pub observes: bool,
    /// The followers there were.
    pub present: Vec<String>,
    /// What each tracker that was asked for can do, by its name.
    pub capabilities: Object,
    pub logs: Vec<Object>,
    pub picks: Vec<PickCall>,
    pub spawned: Vec<Spawned>,
    pub hooks: Vec<HookCall>,
    /// Earlier revisions of records that the call may read by revision.
    pub revisions: Vec<Write>,
}

/// How a port failed: the code, or `thrown`, and what kind of failure it was.
#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub struct Failed {
    pub failure: Option<String>,
    pub kind: Option<String>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RunnerCall {
    pub operation: String,
    pub input: Value,
    pub attach: Option<String>,
    pub detach: bool,
    pub events: Vec<LifecycleEvent>,
    pub followed: Option<Vec<String>>,
    pub run_id: String,
    pub collected: Vec<Collected>,
    pub answer: Value,
    pub now: i64,
    /// The execution records the runner wrote.
    pub writes: Vec<Write>,
    #[serde(flatten)]
    pub failed: Failed,
}

/// What the runner told the step: `waiting`, `started` or `modelCalls`.
#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LifecycleEvent {
    pub event: String,
    pub work_id: Option<String>,
    pub answer: Option<f64>,
    pub failure: Option<String>,
    pub round: Option<Round>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Round {
    work_id: String,
    model: Option<String>,
    calls: Vec<ModelCall>,
    interrupted: bool,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Collected {
    pub round: Round,
    pub run_id: Option<String>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ConductorCall {
    pub operation: String,
    pub run_id: String,
    pub conductor: String,
    pub answer: Option<Vec<String>>,
    pub now: i64,
    #[serde(flatten)]
    pub failed: Failed,
}

#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PickCall {
    pub run_id: String,
    pub answer: Option<String>,
    pub now: i64,
    #[serde(flatten)]
    pub failed: Failed,
}

#[derive(Clone, Deserialize)]
pub struct Spawned {
    pub id: String,
    pub step: Step,
}

/// One call of a follower or of the pull request task executor.
#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub struct HookCall {
    pub hook: String,
    pub args: Object,
    pub events: Vec<LifecycleEvent>,
    pub answer: Value,
    pub now: Option<i64>,
    pub writes: Vec<Write>,
    pub audits: Vec<Audit>,
    /// The index of the records the follower started from, when it wrote.
    pub before: Option<usize>,
    #[serde(flatten)]
    pub failed: Failed,
}

/// A record as another writer left it.
#[derive(Clone, Deserialize)]
pub struct Write {
    pub kind: String,
    pub record: Object,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Audit {
    pub project_id: String,
    pub actor_id: String,
    pub action: String,
    pub target_id: String,
    pub at: i64,
}

impl Recording {
    fn read(gzip: &[u8]) -> Recording {
        #[derive(Deserialize)]
        struct Shared {
            records: Vec<String>,
            states: Vec<std::collections::BTreeMap<String, Vec<usize>>>,
        }
        /// What follows the records and states. A quote inside a record is escaped, so no record holds this.
        const CASES: &[u8] = b"],\"cases\":[";
        let text = unzipped(gzip);
        let at = text.windows(CASES.len()).position(|window| window == CASES).expect("the recorded calls");
        let shared: Shared = jsjson::decode(&[&text[..at], b"]}"].concat()).expect("the records and states");
        let mut fixture = Fixture::new(shared.records, shared.states, Vec::new());
        fixture.kinds = KINDS.to_vec();
        let calls = objects(&text, at + CASES.len());
        Recording { fixture, text, calls }
    }

    pub fn len(&self) -> usize {
        self.calls.len()
    }

    pub fn call(&self, index: usize) -> Call {
        #[derive(Deserialize)]
        struct Replayed {
            replay: Replay,
        }
        let mut case: Case = jsjson::decode(&self.text[self.calls[index].clone()]).expect("a recorded call");
        let args = Value::from(std::mem::take(&mut case.args));
        let Replayed { replay } = read(args.clone());
        Call { case, args: read(args), replay }
    }

    /// The first recorded call of these that started from canonical records.
    pub fn first(&self, is_wanted: impl Fn(&Call) -> bool) -> Call {
        let mut calls = (0..self.len()).map(|index| self.call(index));
        let found = calls.find(|call| is_wanted(call) && self.uncanonical(call).is_none());
        found.expect("such a recorded call")
    }

    /// The kind and the refusal of a record the call started from that the contract refuses, as a partial one a recorded test
    /// stored: the store's readers refuse it, so the call says nothing of the service.
    pub fn uncanonical(&self, call: &Call) -> Option<String> {
        let documents = self.fixture.documents(call.case.before).documents;
        documents.iter().find_map(|document| {
            let refusal = cstore::validate(&document.kind, document.body.as_bytes()).err()?;
            Some(format!("{}: {refusal}", document.kind))
        })
    }

    /// The call's run as the state before or after it holds it.
    pub fn run(&self, call: &Call, state: usize) -> Option<Run> {
        self.fixture.records(state).json(Kind::Runs, &call.args.run_id).map(run)
    }
}

/// The run a recorded record holds.
pub fn run(json: &str) -> Run {
    jsjson::decode(json.as_bytes()).expect("a recorded run")
}

/// The places of the JSON objects of an array whose items start at `from`, none of them read.
fn objects(text: &[u8], from: usize) -> Vec<Range<usize>> {
    let (mut found, mut depth, mut start) = (Vec::new(), 0, from);
    let (mut is_text, mut is_escaped) = (false, false);
    for (at, byte) in text.iter().enumerate().skip(from) {
        if is_text {
            is_text = *byte != b'"' || is_escaped;
            is_escaped = *byte == b'\\' && !is_escaped;
            continue;
        }
        match byte {
            b'"' => is_text = true,
            b'{' => {
                if depth == 0 {
                    start = at;
                }
                depth += 1;
            }
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    found.push(start..at + 1);
                }
            }
            b']' if depth == 0 => break,
            _ => {}
        }
    }
    found
}

fn read<T: DeserializeOwned>(value: Value) -> T {
    jsjson::from_value(value).expect("a recorded value")
}

impl Failed {
    /// The recorded failure as the port fails; None when it answered.
    pub fn error(&self) -> Option<Error> {
        let failure = self.failure.as_deref()?;
        let code = || Code::parse(failure).expect("a recorded failure's code");
        Some(match self.kind.as_deref() {
            Some("detached") => WorkDetached.into(),
            Some("infrastructure") => InfrastructureFailure::new(code()).into(),
            Some("commitLimit") => CommitLimitExceeded.into(),
            Some("thrown") => Error::msg("the port failed"),
            Some("template:parse") => TemplateError::Parse.into(),
            Some("template:render") => TemplateError::Render.into(),
            _ => code().error(),
        })
    }
}

impl From<Round> for ModelCallRound {
    fn from(round: Round) -> ModelCallRound {
        let Round { work_id, model, calls, interrupted } = round;
        ModelCallRound { work_id, model, calls, interrupted }
    }
}

impl Write {
    pub fn document(&self, json: String) -> Document {
        let record: Object = jsjson::decode(json.as_bytes()).expect("a written record");
        let revision = record.number("revision").unwrap_or_default() as i64;
        Document::new(&*self.kind, record.text("id"), record.text("projectId"), revision, json)
    }
}

/// The work result a recorded answer is, or why the runtime contract refuses it.
pub fn work_result(answer: &Value) -> Result<WorkResult, String> {
    let mut result = answer.as_object().ok_or("no object")?.clone();
    let work_id = result.text("workId");
    result.delete("workId");
    let result = cruntime::decode_as("runtimeWorkResult", result.to_json().as_bytes());
    Ok(WorkResult { result: result.map_err(|refusal| refusal.to_string())?, work_id })
}
