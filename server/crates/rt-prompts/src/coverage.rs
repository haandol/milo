use std::collections::{HashMap, HashSet};

use base::Result;
use cruntime::{ECoverageStatus, RuntimeWorkInput, RuntimeWorkInputPreviousBaselineCoverage};
use jsjson::{Object, Value};
use serde::Serialize;

use crate::data::data;
use crate::files::directories_of;

/// The earlier baseline candidate as a prompt carries it: its coverage grouped as an answer may give it, since a row for
/// every tracked file repeats the whole file list. Null without one, and for one that analyzed no file and proposed
/// nothing: a run's own record of its files before their analysis is one, and there is no work in it to continue.
pub(crate) fn previous_baseline(input: &RuntimeWorkInput) -> Result<Value> {
    let worked = input.previous_baseline.get().filter(|previous| {
        !previous.changes.is_empty()
            || !previous.conflicts.is_empty()
            || previous.coverage.iter().any(|entry| entry.status == ECoverageStatus::Analyzed)
    });
    let Some(previous) = worked else { return Ok(Value::Null) };
    let baseline = Object::new()
        .with("coverage", data(&group_coverage(&previous.coverage))?)
        .with("conflicts", data(&previous.conflicts)?)
        .with("summary", &previous.summary)
        .with("changes", data(&previous.changes)?);
    Ok(baseline.into())
}

/// A coverage entry of a file, or of a directory followed by `/**`.
#[derive(Serialize)]
struct CoverageGroup<'a> {
    path: String,
    status: ECoverageStatus,
    reason: &'a str,
}

/// One entry for each topmost directory whose files all have the same status and reason, and for each remaining file its
/// own, in the order of their first files.
fn group_coverage(coverage: &[RuntimeWorkInputPreviousBaselineCoverage]) -> Vec<CoverageGroup<'_>> {
    // What all files of a directory say; None once two of them differ.
    let mut directories: HashMap<&str, Option<(ECoverageStatus, &str)>> = HashMap::new();
    for entry in coverage {
        let found = Some((entry.status, entry.reason.as_str()));
        for path in directories_of(&entry.path) {
            let shared = directories.entry(path).or_insert(found);
            if *shared != found {
                *shared = None;
            }
        }
    }
    let mut written = HashSet::new();
    let mut groups = Vec::new();
    for entry in coverage {
        let whole = directories_of(&entry.path).find(|path| directories[path].is_some());
        let path = whole.map_or_else(|| entry.path.clone(), |directory| format!("{directory}/**"));
        if written.insert(path.clone()) {
            groups.push(CoverageGroup { path, status: entry.status, reason: &entry.reason });
        }
    }
    groups
}
