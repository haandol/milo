use std::collections::HashMap;

use cstore::{EChangeEncoding, FileChange, RoundStart, RunCheckpoint};
use jsjson::{Object, Value, obj};
use sha2::{Digest, Sha256};

/// What one recorded change round contributes to its run's progress.
#[derive(Clone, Debug, PartialEq)]
pub struct Progress {
    /// The fixed start point the round worked from: the checkpoint's round (None: the base commit) and the digest of
    /// its changes.
    pub start: RoundStart,
    /// The paths the round changed relative to that start, in UTF-16 order.
    pub round_paths: Vec<String>,
    /// The checkpoint the next round starts from (None: the base commit).
    pub checkpoint: Option<RunCheckpoint>,
}

/// What the round's changes contribute to a run with this checkpoint (None: none yet). A round that advances the run
/// becomes the checkpoint, as round `round` with the digest of its changes. A round that does not advance the run (it
/// left the approved scope, or it stays evidence only) keeps the earlier checkpoint, so its changes never become another
/// round's start point.
pub fn round_progress(
    checkpoint: Option<&RunCheckpoint>,
    changes: &[FileChange],
    round: f64,
    advances: bool,
) -> Progress {
    let start = checkpoint.map(|checkpoint| checkpoint.changes.as_slice()).unwrap_or_default();
    let reached = || RunCheckpoint { round, digest: changes_digest(changes), changes: changes.to_vec() };
    Progress {
        start: RoundStart { round: checkpoint.map(|checkpoint| checkpoint.round), digest: changes_digest(start) },
        round_paths: changed_paths(start, changes),
        checkpoint: if advances { Some(reached()) } else { checkpoint.cloned() },
    }
}

/// The digest of a change set: the SHA-256, in hex, of its JSON with each change's keys in the order the runtime
/// contract defines them (path, content, encoding, then executable when present).
pub fn changes_digest(changes: &[FileChange]) -> String {
    let list: Value = changes.iter().map(change_json).collect();
    hex::encode(Sha256::digest(list.to_json()))
}

fn change_json(change: &FileChange) -> Object {
    obj! {
        "path" => &change.path,
        "content" => Value::or_null(change.content.as_deref()),
        "encoding" => change.encoding.as_str(),
        "executable" => Value::or_undefined(change.executable),
    }
}

/// The paths whose content, encoding, mode or presence differs between two change sets on the same base commit, in
/// UTF-16 order. A removed file's encoding does not count, and a change that does not say whether its file is executable
/// reads as one that does not say so. When a set names a path twice, its last change counts.
pub fn changed_paths(before: &[FileChange], after: &[FileChange]) -> Vec<String> {
    let (earlier, later) = (outcomes(before), outcomes(after));
    let mut paths: Vec<&str> =
        earlier.keys().chain(later.keys()).copied().filter(|path| earlier.get(path) != later.get(path)).collect();
    js::sort_utf16(&mut paths);
    paths.dedup();
    paths.into_iter().map(str::to_owned).collect()
}

/// What a path's change makes of its file: its content and encoding, None for a removed file, and whether it is
/// executable, when the change says so.
type Outcome<'a> = (Option<(&'a str, EChangeEncoding)>, Option<bool>);

fn outcomes(changes: &[FileChange]) -> HashMap<&str, Outcome<'_>> {
    changes
        .iter()
        .map(|change| {
            let written = change.content.as_deref().map(|content| (content, change.encoding));
            (change.path.as_str(), (written, change.executable))
        })
        .collect()
}
