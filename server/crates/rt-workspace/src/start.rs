//! The fixed start point of a round: a base snapshot and the changes on top of it, validated before anything is written.

use std::collections::BTreeSet;

use base::Result;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use cruntime::{
    Change, EEncoding, INPUT_MAX_BYTES, RuntimeSnapshot, RuntimeSnapshotFileKind, RuntimeSnapshotFileMode,
};
use sha2::{Digest, Sha256};

use crate::invalid_input;
use crate::tree::{File, Tree};

/// The most UTF-16 code units a file change's content may have, the contract's bound on a change and on one changed file
/// a round may return.
pub const CHANGE_CONTENT_MAX: usize = 4_000_000;

/// The most UTF-16 code units a repository path may have.
const PATH_MAX: usize = 2_000;

/// The start point as files.
pub(crate) struct Start {
    /// The base snapshot's files.
    pub original: Tree,
    /// The base snapshot's paths that cannot be materialized: no content, symbolic links and submodules.
    pub unavailable: BTreeSet<String>,
    /// The tree the base snapshot plus the changes yields.
    pub expected: Tree,
}

impl Start {
    pub fn new(snapshot: &RuntimeSnapshot, changes: &[Change]) -> Result<Start> {
        let mut start = Start { original: Tree::new(), unavailable: BTreeSet::new(), expected: Tree::new() };
        start.read(snapshot)?;
        start.expected = start.original.clone();
        start.change(changes)?;
        Ok(start)
    }

    fn read(&mut self, snapshot: &RuntimeSnapshot) -> Result<()> {
        let mut total = 0;
        for file in &snapshot.files {
            check_repository_path(&file.path)?;
            if self.original.contains_key(&file.path) || self.unavailable.contains(&file.path) {
                return Err(invalid_input());
            }
            let linked =
                [RuntimeSnapshotFileKind::Symlink, RuntimeSnapshotFileKind::Submodule].contains(&file.kind);
            let Some(content) = file.content.as_ref().filter(|_| !linked) else {
                self.unavailable.insert(file.path.clone());
                continue;
            };
            let bytes = content_bytes(content, file.encoding)?;
            total += bytes.len();
            if total > INPUT_MAX_BYTES || hex::encode(Sha256::digest(&bytes)) != file.digest {
                return Err(invalid_input());
            }
            let executable = file.mode == Some(RuntimeSnapshotFileMode::The100755);
            self.original.insert(file.path.clone(), File { bytes, executable });
        }
        Ok(())
    }

    fn change(&mut self, changes: &[Change]) -> Result<()> {
        let mut changed = BTreeSet::new();
        for change in changes {
            let content = change.content.as_ref();
            if content.is_some_and(|content| content.encode_utf16().count() > CHANGE_CONTENT_MAX) {
                return Err(invalid_input());
            }
            check_repository_path(&change.path)?;
            if !changed.insert(&change.path) || self.unavailable.contains(&change.path) {
                return Err(invalid_input());
            }
            let Some(content) = content else {
                self.expected.remove(&change.path);
                continue;
            };
            let bytes = content_bytes(content, change.encoding)?;
            let before = self.original.get(&change.path).is_some_and(|file| file.executable);
            let executable = change.executable.unwrap_or(before);
            self.expected.insert(change.path.clone(), File { bytes, executable });
        }
        Ok(())
    }
}

/// Refuses a path that is not the contract's repository path (1 to 2,000 UTF-16 code units, relative, without
/// backslashes, empty, `.` or `..` segments, or control characters) or that names `.git` in any case.
pub(crate) fn check_repository_path(path: &str) -> Result<()> {
    let allowed = (1..=PATH_MAX).contains(&path.encode_utf16().count())
        && !path.contains(|character| character < ' ' || character == '\\')
        && path.split('/').all(|part| !["", ".", ".."].contains(&part) && !names_git(part));
    if allowed { Ok(()) } else { Err(invalid_input()) }
}

fn names_git(part: &str) -> bool {
    // One character's first lowercase letter, so that a dotted capital I counts as an i.
    part.chars().filter_map(|character| character.to_lowercase().next()).eq(".git".chars())
}

/// A file's content; base64 must be canonical.
pub(crate) fn content_bytes(content: &str, encoding: EEncoding) -> Result<Bytes> {
    match encoding {
        EEncoding::Utf8 => Ok(Bytes::copy_from_slice(content.as_bytes())),
        EEncoding::Base64 => STANDARD.decode(content).map(Bytes::from).map_err(|_| invalid_input()),
    }
}
