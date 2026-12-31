//! The recorded calls of the evolutions, the improvement batches and the pattern periods, with what each took from outside
//! the factory loop.

use std::collections::BTreeMap;
use std::ptr;

use jsjson::Object;
use replaytest::{Case, Fixture, KINDS, unzipped};
use serde::Deserialize;
use store::Kind;

use crate::runs::HookCall;

/// The kinds the calls were recorded with besides the usual ones.
const MORE_KINDS: [Kind; 6] = [
    Kind::PatternPeriods,
    Kind::FactoryDrafts,
    Kind::TicketStatuses,
    Kind::TicketReviews,
    Kind::Screens,
    Kind::EventConnections,
];

pub struct Recording {
    pub calls: Fixture,
    /// What each call took from outside the factory loop, in the order of the calls.
    taken: Vec<Taken>,
}

/// What a call took from outside the factory loop.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Taken {
    pub hook_calls: Vec<HookCall>,
    /// The ids it drew.
    pub uuids: Vec<String>,
}

impl Recording {
    /// The recording with the JSON of each record and each call as `complete` leaves it. Texts that several of them contain
    /// are kept once in the file, as `values`.
    pub fn read(complete: impl Fn(String) -> String) -> Recording {
        #[derive(Deserialize)]
        struct Shortened {
            values: Vec<String>,
            records: Vec<String>,
            states: Vec<BTreeMap<String, Vec<usize>>>,
            cases: Vec<Object>,
        }
        let gzip = include_bytes!("../../testdata/typescript-factory-loop-evolutions.json.gz");
        let shortened: Shortened = jsjson::decode(&unzipped(gzip)).expect("the recording");
        let mut values = Vec::new();
        for value in &shortened.values {
            values.push(completed(value, &values));
        }
        let records = shortened.records.iter().map(|json| complete(completed(json, &values))).collect();
        let read = |case: &Object| {
            let case = complete(completed(&case.to_json(), &values));
            let taken: Taken = jsjson::decode(case.as_bytes()).expect("what a call took");
            (jsjson::decode::<Case>(case.as_bytes()).expect("a case"), taken)
        };
        let (cases, taken) = shortened.cases.iter().map(read).unzip();
        let mut calls = Fixture::new(records, shortened.states, cases);
        calls.kinds = [&KINDS[..], &MORE_KINDS].concat();
        Recording { calls, taken }
    }

    /// What the call took; `case` is the recorded one itself and no copy, because several calls can read the same.
    pub fn taken(&self, case: &Case) -> Taken {
        let at = self.calls.cases.iter().position(|recorded| ptr::eq(recorded, case)).expect("a recorded call");
        self.taken[at].clone()
    }
}

/// The JSON with each `"\u0000<index>"` in it replaced by the value it stands for.
fn completed(json: &str, values: &[String]) -> String {
    let mut parts = json.split(r#""\u0000"#);
    let mut completed = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        let (index, rest) = part.split_once('"').expect("the end of a placeholder");
        completed.push_str(&values[index.parse::<usize>().expect("the index of a value")]);
        completed.push_str(rest);
    }
    completed
}
