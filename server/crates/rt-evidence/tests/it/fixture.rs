use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use base::Result;
use cruntime::{BusinessScenario, EvaluationPlan, EvaluationProbesOutputProbe, RuntimeError};
use jsjson::Value;
use rt_process::RuntimeFailure;
use serde::Deserialize;
use tempfile::TempDir;

/// The plan and approved scenarios of a recorded evaluation, with the document and start point they gave.
#[derive(Deserialize)]
struct RecordedPlan {
    plan: Value,
    approved: Vec<Value>,
    document: Value,
    snapshot: Value,
}

pub struct Planned {
    pub plan: EvaluationPlan,
    pub approved: Vec<BusinessScenario>,
    pub document: Value,
    pub snapshot: Value,
}

pub fn planned() -> Planned {
    let recorded: RecordedPlan = jsjson::decode(include_bytes!("../../testdata/typescript-plan.json")).unwrap();
    let scenario = |value: &Value| cruntime::decode(value.to_json().as_bytes()).unwrap();
    Planned {
        plan: cruntime::decode(recorded.plan.to_json().as_bytes()).unwrap(),
        approved: recorded.approved.iter().map(scenario).collect(),
        document: recorded.document,
        snapshot: recorded.snapshot,
    }
}

/// The value without the order of its keys, to compare two values by.
pub fn plain(value: &Value) -> serde_json::Value {
    serde_json::from_str(&value.to_json()).unwrap()
}

pub fn strings(values: &[&str]) -> Vec<String> {
    values.iter().copied().map(String::from).collect()
}

/// A workspace that holds the files given.
pub fn evaluator<P: AsRef<str>, C: AsRef<[u8]>>(files: impl IntoIterator<Item = (P, C)>) -> TempDir {
    let root = tempfile::tempdir().unwrap();
    for (path, content) in files {
        write(root.path(), path.as_ref(), content);
    }
    root
}

pub fn write(root: &Path, path: &str, content: impl AsRef<[u8]>) {
    let target = root.join(path);
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    std::fs::write(target, content).unwrap();
}

pub fn link(root: &Path, path: &str, target: impl AsRef<Path>) {
    let link = root.join(path);
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(target, link).unwrap();
}

/// The permissions of what is at the path for anyone but its owner.
pub fn open_to_others(path: &Path) -> u32 {
    path.metadata().unwrap().permissions().mode() & 0o077
}

pub fn declare(scenario: &str, paths: &[&str]) -> EvaluationProbesOutputProbe {
    EvaluationProbesOutputProbe {
        scenario_id: scenario.into(),
        paths: strings(paths),
        command: strings(&["node", paths[0]]),
    }
}

#[track_caller]
pub fn assert_refused<T>(result: Result<T>, code: RuntimeError) {
    assert_eq!(RuntimeFailure::code_of(&result.err().expect("a refusal")), Some(code));
}
