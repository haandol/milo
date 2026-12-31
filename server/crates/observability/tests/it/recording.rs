//! The recorded calls of the dashboard and the factory telemetry.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use jsjson::{Object, Value};
use replaytest::{Fixture, RecordedSecret, unzipped};
use serde::Deserialize;
use storetest::{Audit, State};

pub static RECORDING: LazyLock<Recording> =
    LazyLock::new(|| Recording::read(include_bytes!("../../testdata/typescript-observability.json.gz")));

pub struct Recording {
    pub cases: Vec<Case>,
    states: Fixture,
}

/// One recorded call: what it started from, what its ports answered, and everything that came of it.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Case {
    /// The name of the test that made the call.
    pub test: String,
    pub service: String,
    pub call: String,
    pub args: Object,
    pub now: f64,
    pub telemetry: TelemetryState,
    pub emits: Vec<Emit>,
    pub queries: Vec<Query>,
    pub flushes: usize,
    /// Whether the process recorded alarm metrics.
    pub alarms_enabled: bool,
    pub alarms: Vec<Alarm>,
    /// What each tracker whose capabilities were asked for can do.
    pub capabilities: BTreeMap<String, Object>,
    /// The index of the records it started from; None for a call that reads none.
    pub before: Option<usize>,
    /// The audit entries of each project.
    audits: BTreeMap<String, Vec<AuditEntry>>,
    pub secrets: Vec<RecordedSecret>,
    /// Values the store redacts besides the secrets.
    pub sensitive: Vec<String>,
    /// What the telemetry remembered afterwards; null for a call that remembers nothing.
    pub later: Value,
    pub result: Value,
    /// The code of the public failure.
    pub failure: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct TelemetryState {
    pub enabled: bool,
    pub region: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Emit {
    pub batch: Value,
    /// The port failed, and what it said reached nobody.
    pub failed: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Query {
    pub promql: String,
    /// None when the query failed.
    pub answer: Option<QueryAnswer>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct QueryAnswer {
    pub value: Option<f64>,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Alarm {
    pub values: Object,
    pub at: f64,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AuditEntry {
    sequence: i64,
    actor_id: String,
    action: String,
    target_id: String,
    at: i64,
}

impl Recording {
    fn read(gzip: &[u8]) -> Recording {
        #[derive(Deserialize)]
        struct Recorded {
            records: Vec<String>,
            states: Vec<BTreeMap<String, Vec<usize>>>,
            cases: Vec<Case>,
        }
        let Recorded { records, states, cases } = jsjson::decode(&unzipped(gzip)).expect("a recording");
        Recording { cases, states: Fixture::new(records, states, Vec::new()) }
    }

    /// What the store holds before the call; None for a call that reads no record.
    pub fn state(&self, case: &Case) -> Option<State> {
        let audit = case.audits.iter().flat_map(|(project_id, entries)| {
            entries.iter().map(|entry| Audit {
                sequence: entry.sequence,
                project_id: project_id.clone(),
                actor_id: entry.actor_id.clone(),
                action: entry.action.clone(),
                target_id: entry.target_id.clone(),
                at: entry.at,
            })
        });
        Some(State { audit: audit.collect(), ..self.states.documents(case.before?) })
    }
}

impl Case {
    /// The queries as they are asked today (see [`asked_today`]).
    pub fn queries_today(&self) -> impl Iterator<Item = (String, &Query)> {
        self.queries.iter().map(|query| (asked_today(&query.promql), query))
    }
}

/// The query asked today for one that was recorded.
///
/// The recorded first-pass rate read its week through one range of seven days, which CloudWatch rejects (`Range selector
/// 604800000ms exceeds 86400000ms limit`), so the value could never be read. The same seven days are counted one at a
/// time now. Every other query is asked as it was.
fn asked_today(recorded: &str) -> String {
    let project = recorded.split(r#""milo.project.id"=""#).nth(1).and_then(|rest| rest.split('"').next());
    let project = project.expect("a query of a project");
    let rounds = |outcome: &str| format!(r#"{{"milo.runs.first_round","milo.project.id"="{project}"{outcome}}}"#);
    let (passed, all) = (rounds(r#","milo.outcome"="passed""#), rounds(""));
    let in_one_range = format!(
        "(sum(sum_over_time({passed}[7d])) or (0 * sum(sum_over_time({all}[7d])))) / sum(sum_over_time({all}[7d]))"
    );
    if recorded != in_one_range {
        return recorded.to_owned();
    }
    let week = |rounds: &str| {
        let offsets = ["", " offset 1d", " offset 2d", " offset 3d", " offset 4d", " offset 5d", " offset 6d"];
        offsets.map(|offset| format!("(sum(sum_over_time({rounds}[1d]{offset})) or vector(0))")).join(" + ")
    };
    format!("({}) / (({}) > 0)", week(&passed), week(&all))
}
