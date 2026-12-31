//! The recorded acceptances: what came of the results workers returned, from the records of that time.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use cruntime::RuntimeSnapshot;
use domain::Code;
use jsjson::{Object, Value};
use platform::DEFAULT_CONCURRENCY;
use replaytest::{Case, Fixture, RecordedAudit, RecordedSecret, unzipped};
use serde::Deserialize;
use store::Kind;

pub static RECORDING: LazyLock<Fixture> = LazyLock::new(|| {
    let text = unzipped(include_bytes!("../../testdata/typescript-candidate-results.json.gz"));
    let recording: Recording = jsjson::decode(&text).expect("the recording");
    recording.into_fixture()
});

/// The kinds an acceptance reads or writes.
const KINDS: [Kind; 23] = [
    Kind::Users,
    Kind::Memberships,
    Kind::Projects,
    Kind::Profiles,
    Kind::Baselines,
    Kind::Ontologies,
    Kind::Requests,
    Kind::Decisions,
    Kind::Runs,
    Kind::Pulls,
    Kind::Operations,
    Kind::Reviews,
    Kind::Evolutions,
    Kind::Screens,
    Kind::UiTestReports,
    Kind::TicketReviews,
    Kind::TicketStatuses,
    Kind::EventConnections,
    Kind::Benchmarks,
    Kind::FactoryDefinitions,
    Kind::FactoryDrafts,
    Kind::FactoryLoopDefinitions,
    Kind::EvaluationCases,
];

/// How the recording names the refusal of a malformed ticket review. It is an `invalid_input` failure, so the case holds
/// that code and says in this member of its arguments that the refusal is of this sort.
const REJECTED: &str = "model_output_rejected";

#[derive(Deserialize)]
struct Recording {
    records: Vec<String>,
    states: Vec<BTreeMap<String, Vec<usize>>>,
    cases: Vec<Call>,
}

/// One recorded acceptance: `accept`, `acceptPlan` or `acceptEvaluation`.
#[derive(Deserialize)]
struct Call {
    test: String,
    call: String,
    /// The run's `id`, the `candidate`, the `result`, whether it is `partial`, and the place of the `snapshot` among the
    /// records.
    args: Object,
    now: i64,
    before: usize,
    after: usize,
    secrets: Vec<RecordedSecret>,
    audits: Vec<RecordedAudit>,
    failure: Option<String>,
}

impl Recording {
    fn into_fixture(mut self) -> Fixture {
        let mut calls = std::mem::take(&mut self.cases);
        for call in &mut calls {
            self.keep_stalled_usage(call);
        }
        let cases = calls.into_iter().map(Call::into_case).collect();
        let mut fixture = Fixture::new(self.records, self.states, cases);
        fixture.kinds = KINDS.to_vec();
        fixture
    }

    /// The contract changed since the recording: a plan or an evaluation that stopped for a stall without reporting usage
    /// leaves the run its usage as it was, where the recorded call cleared it and so lost the tokens of every earlier
    /// phase.
    fn keep_stalled_usage(&mut self, call: &mut Call) {
        let result = call.args.member("result");
        let reports_none = result.member("stalled").truthy() && result.member("usage").is_nullish();
        if call.call == "accept" || !reports_none {
            return;
        }
        let id = call.args.text("id");
        let (Some((_, earlier)), Some((at, recorded))) = (self.run(call.before, &id), self.run(call.after, &id))
        else {
            return;
        };
        if recorded.member("usage").is_null() {
            let mut after = self.states[call.after].clone();
            after.get_mut("runs").expect("the state's runs")[at] = self.records.len();
            self.records.push(recorded.with("usage", earlier.member("usage")).to_json());
            call.after = self.states.len();
            self.states.push(after);
        }
    }

    /// The run in the state with its place among the state's runs.
    fn run(&self, state: usize, id: &str) -> Option<(usize, Object)> {
        let runs = self.states[state]
            .get("runs")?
            .iter()
            .map(|record| jsjson::decode::<Object>(self.records[*record].as_bytes()).expect("a recorded run"));
        runs.enumerate().find(|(_, run)| run.text("id") == id)
    }
}

impl Call {
    fn into_case(self) -> Case {
        let is_rejected = self.failure.as_deref() == Some(REJECTED);
        Case {
            test: self.test,
            service: String::new(),
            call: self.call,
            args: self.args.with(REJECTED, is_rejected),
            now: self.now,
            origins: Vec::new(),
            concurrency: DEFAULT_CONCURRENCY,
            source: Vec::new(),
            hooks: Vec::new(),
            secrets: self.secrets,
            sensitive: Vec::new(),
            before: self.before,
            after: self.after,
            audits: Some(self.audits),
            result: Value::Null,
            failure: if is_rejected { Some(Code::InvalidInput.to_string()) } else { self.failure },
        }
    }
}

/// Whether the recorded call refused the model's answer as malformed.
pub fn is_rejected(case: &Case) -> bool {
    case.args.truthy(REJECTED)
}

/// Whether the store reads every record the call started from. A recorded test may have stored one the contract refuses,
/// and then its call says nothing of the service.
pub fn is_canonical(case: &Case) -> bool {
    let documents = RECORDING.documents(case.before).documents;
    documents.iter().all(|document| cstore::validate(&document.kind, document.body.as_bytes()).is_ok())
}

/// The first of the calls that succeeded on canonical records and match.
pub fn accepted(call: &str, matches: impl Fn(&Case) -> bool) -> &'static Case {
    let mut cases = RECORDING.cases.iter();
    let is_wanted =
        |case: &&Case| case.call == call && case.failure.is_none() && is_canonical(case) && matches(case);
    cases.find(is_wanted).unwrap_or_else(|| panic!("no such recorded {call}"))
}

/// Whether the call's candidate is of the kind.
pub fn is_of_kind(case: &Case, kind: &str) -> bool {
    case.args.object("candidate").is_some_and(|candidate| candidate.text("kind") == kind)
}

/// The fixed source version the call's run worked on.
pub fn snapshot(case: &Case) -> RuntimeSnapshot {
    let at = case.args.number("snapshot").expect("the place of the snapshot");
    jsjson::from_value(RECORDING.record(at as usize).into()).expect("a snapshot")
}

/// The call's run as the state before or after it holds it.
pub fn recorded_run(case: &Case, state: usize) -> Option<Object> {
    let id = case.args.text("id");
    let records = RECORDING.records(state);
    records.json(Kind::Runs, &id).map(|_| records.object(Kind::Runs, &id))
}

/// The case with its candidate or its result changed.
pub fn with_argument(case: &Case, name: &str, change: impl FnOnce(&mut Object)) -> Case {
    let mut case = case.clone();
    change(case.args.object_mut(name).unwrap_or_else(|| panic!("the call has no {name}")));
    case
}
