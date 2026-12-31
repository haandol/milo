//! The recorded behaviour of the run rules, for this crate's own tests.

use std::sync::LazyLock;

use cstore::Run;
use jsjson::{Object, Value};
use storetest::{Document, State, Table};

static RECORDING: LazyLock<Value> = LazyLock::new(|| {
    jsjson::parse(include_str!("../testdata/typescript-run-support.json")).expect("the recording")
});

pub fn recorded(name: &str) -> &'static Value {
    RECORDING.member(name)
}

pub fn cases(name: &str) -> impl Iterator<Item = &'static Object> {
    let cases = recorded(name).as_array().expect("recorded cases").iter();
    cases.map(|case| case.as_object().expect("a recorded case"))
}

/// The recorded code work with the case's members set over it.
pub fn edited_run(case: &Object) -> Object {
    let mut run = recorded("change").as_object().expect("the recorded run").clone();
    run.extend(case.object("edit").expect("the case's edit").clone());
    run
}

pub fn read_run(run: &Object) -> Run {
    cstore::decode(run.to_json().as_bytes()).expect("a run")
}

/// Puts the record into the table as it is.
pub async fn seed(table: &Table, kind: &str, record: &Object) {
    let revision = record.number("revision").expect("the record's revision") as i64;
    let project = record.text("projectId");
    let document = Document::new(kind, record.text("id"), project, revision, record.to_json());
    table.seed(&State { documents: vec![document], ..State::default() }).await;
}
