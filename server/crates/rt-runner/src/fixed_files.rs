//! What the runner knows of the fixed source and a model's answer leaves to it: the digest of each cited file and an
//! account of every tracked one.

use std::collections::{HashMap, HashSet};

use cruntime::{CandidateCoverage, ECoverageStatus, RuntimeSnapshotFile};
use jsjson::Value;

/// The reason of a tracked file that no coverage entry of the answer names.
const UNCOVERED: &str = "The import did not account for this file.";

/// The end of a coverage path that stands for every tracked file under its directory.
const TREE: &str = "/**";

/// Gives every evidence in the answer that cites a fixed-source file that file's digest: the prompt lists the files
/// without digests, and the runner is what fixed them. The quote stays the model's and is still judged against the file.
pub(crate) fn cite(answer: &mut Value, files: &[RuntimeSnapshotFile]) {
    let digests = files.iter().map(|file| (file.path.as_str(), file.digest.as_str())).collect();
    cite_all(answer, &digests);
}

fn cite_all(value: &mut Value, digests: &HashMap<&str, &str>) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(|item| cite_all(item, digests)),
        Value::Object(object) => {
            let path = object.string("path").and_then(|path| path.to_str());
            let digest = path.and_then(|path| digests.get(path));
            if let Some(digest) = digest
                && object.has("quote")
                && object.string("digest").is_some()
            {
                object.set("digest", *digest);
            }
            object.values_mut().for_each(|member| cite_all(member, digests));
        }
        _ => {}
    }
}

/// Gives every fixed-source file its own coverage entry from an answer whose entries name files or directories: a file's
/// own entry wins, then the closest directory's, and a file none covers is unknown. An entry that repeats a path or
/// names no fixed-source file is kept, so the control service refuses the answer; a directory without such files
/// accounts for nothing and is dropped.
pub(crate) fn cover(coverage: Vec<CandidateCoverage>, files: &[RuntimeSnapshotFile]) -> Vec<CandidateCoverage> {
    let mut given: HashMap<&str, &CandidateCoverage> = HashMap::new();
    let mut refused = Vec::new();
    for entry in &coverage {
        if given.contains_key(entry.path.as_str()) {
            refused.push(entry.clone());
        } else {
            given.insert(&entry.path, entry);
        }
    }
    let mut covered: Vec<CandidateCoverage> = files.iter().map(|file| covering(&given, &file.path)).collect();
    let fixed: HashSet<&str> = files.iter().map(|file| file.path.as_str()).collect();
    let unknown =
        coverage.iter().filter(|entry| !fixed.contains(entry.path.as_str()) && !entry.path.ends_with(TREE));
    covered.extend(refused);
    covered.extend(unknown.cloned());
    covered
}

/// The file's coverage entry: its own, the closest directory's, or that no entry accounts for it.
fn covering(given: &HashMap<&str, &CandidateCoverage>, path: &str) -> CandidateCoverage {
    let directories = path.rmatch_indices('/').map(|(at, _)| format!("{}{TREE}", &path[..at]));
    let entry = given.get(path).copied();
    let entry = entry.or_else(|| directories.into_iter().find_map(|tree| given.get(tree.as_str()).copied()));
    match entry {
        Some(entry) => CandidateCoverage { path: path.into(), ..entry.clone() },
        None => CandidateCoverage {
            path: path.into(),
            reason: UNCOVERED.into(),
            ..CandidateCoverage::new(ECoverageStatus::Unknown)
        },
    }
}
