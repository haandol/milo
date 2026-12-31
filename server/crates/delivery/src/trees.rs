//! The changes a commit onto a pull request carries, worked out from the trees of both sides.

use std::collections::{HashMap, HashSet};

use base::Result;
use cruntime::{EEncoding, RuntimeSnapshot, RuntimeSnapshotFile, RuntimeSnapshotFileKind, RuntimeSnapshotFileMode};
use cstore::{EChangeEncoding, FileChange};
use domain::Code;
use indexmap::IndexMap;
use js::compare_utf16;
use workscope::baseline::changes_between;

/// What precedes the pull request's version of a conflicting file in a conflict-resolution round's workspace.
pub const CONFLICT_START: &str = "<<<<<<< Milo PR";
/// What separates it from the target's version.
pub const CONFLICT_MIDDLE: &str = "=======";
/// What closes the file.
pub const CONFLICT_END: &str = ">>>>>>> 대상 브랜치";

/// What a conflicting file shows of a side that deleted it.
const DELETED_SIDE: &str = "(이 쪽에서 파일이 삭제되었습니다)";

/// The file changes that turn `from` into `to`, as whole-file contents: each file of `to` that is new or differs in
/// digest or mode, in its order, then a deletion of each file of `from` it lacks. A changed file states whether it is
/// executable only when `to` names its mode. None when a changed file has no readable content (too large, a symlink or a
/// submodule), so it cannot be carried over safely.
pub(crate) fn snapshot_changes(from: &RuntimeSnapshot, to: &RuntimeSnapshot) -> Option<Vec<FileChange>> {
    let (before, after) = (files_by_path(from), files_by_path(to));
    let is_changed = |file: &&RuntimeSnapshotFile| {
        let prior = before.get(&*file.path);
        prior.is_none_or(|prior| prior.digest != file.digest || prior.mode != file.mode)
    };
    let written = to.files.iter().filter(is_changed).map(|file| {
        let is_readable = matches!(file.kind, RuntimeSnapshotFileKind::Text | RuntimeSnapshotFileKind::Binary);
        let content = file.content.clone().filter(|_| is_readable)?;
        Some(FileChange {
            path: file.path.clone(),
            content: Some(content),
            encoding: match file.encoding {
                EEncoding::Base64 => EChangeEncoding::Base64,
                EEncoding::Utf8 => EChangeEncoding::Utf8,
            },
            executable: file.mode.map(|mode| mode == RuntimeSnapshotFileMode::The100755),
        })
    });
    let removed = from.files.iter().filter(|file| !after.contains_key(&*file.path));
    let deletions =
        removed.map(|file| Some(FileChange { path: file.path.clone(), ..FileChange::new(EChangeEncoding::Utf8) }));
    written.chain(deletions).collect()
}

/// The files by path; a path listed twice is the later file.
fn files_by_path(snapshot: &RuntimeSnapshot) -> HashMap<&str, &RuntimeSnapshotFile> {
    snapshot.files.iter().map(|file| (file.path.as_str(), file)).collect()
}

/// The integration of the target tip into a pull request at file level.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TargetIntegration {
    /// The pull request's changes since its base.
    pub changes: Vec<FileChange>,
    /// Those of them the target also changed, differently, since then.
    pub conflicts: Vec<FileChange>,
    /// Whether a conflicting file is binary: it cannot be merged as text and is left to people.
    pub binary: bool,
}

/// Integrates the tip into the pull request that goes from base to head: None when a changed file on either side has no
/// readable content or a snapshot is incomplete. A change of the pull request conflicts when the target changed the same
/// path since the base and the two sides hold different contents (the same edit on both sides does not).
pub fn integrate_target(
    base: &RuntimeSnapshot,
    head: &RuntimeSnapshot,
    tip: &RuntimeSnapshot,
) -> Option<TargetIntegration> {
    let changes = snapshot_changes(base, head)?;
    let moved = snapshot_changes(base, tip)?;
    if !base.complete || !head.complete || !tip.complete {
        return None;
    }
    let moved: HashSet<&str> = moved.iter().map(|change| change.path.as_str()).collect();
    let mut integration = TargetIntegration::default();
    for change in changes.iter().filter(|change| moved.contains(&*change.path)) {
        let sides = [first_file(head, &change.path), first_file(tip, &change.path)];
        let [ours, theirs] = sides.map(|side| side.map(|file| &file.digest));
        if ours == theirs {
            continue;
        }
        let is_base64 =
            |side: Option<&RuntimeSnapshotFile>| side.is_some_and(|file| file.encoding == EEncoding::Base64);
        integration.binary |= change.encoding == EChangeEncoding::Base64 || sides.into_iter().any(is_base64);
        integration.conflicts.push(change.clone());
    }
    integration.changes = changes;
    Some(integration)
}

/// The first file listed at the path.
fn first_file<'a>(snapshot: &'a RuntimeSnapshot, path: &str) -> Option<&'a RuntimeSnapshotFile> {
    snapshot.files.iter().find(|file| file.path == path)
}

/// The workspace a conflict-resolution round starts from, as changes applied on the tip: the pull request's changes
/// since the base, each conflicting file replaced by both versions between the conflict markers, the pull request's
/// first. None when the integration cannot be made (see [`integrate_target`]) or a conflict is binary.
pub fn conflict_workspace(
    head: &RuntimeSnapshot,
    tip: &RuntimeSnapshot,
    base: &RuntimeSnapshot,
) -> Option<Vec<FileChange>> {
    let TargetIntegration { changes, conflicts, .. } =
        integrate_target(base, head, tip).filter(|merged| !merged.binary)?;
    let conflicting: HashSet<&str> = conflicts.iter().map(|change| change.path.as_str()).collect();
    let both_sides = |change: FileChange| {
        if !conflicting.contains(&*change.path) {
            return change;
        }
        let ours = side_text(first_file(head, &change.path));
        let theirs = side_text(first_file(tip, &change.path));
        let content = [CONFLICT_START, ours, CONFLICT_MIDDLE, theirs, CONFLICT_END, ""].join("\n");
        FileChange { path: change.path, content: Some(content), ..FileChange::new(EChangeEncoding::Utf8) }
    };
    Some(changes.into_iter().map(both_sides).collect())
}

/// What a conflicting file shows of one side: its text, or that the side deleted it. No side of it is base64: such a
/// conflict is binary and gets no workspace.
fn side_text(file: Option<&RuntimeSnapshotFile>) -> &str {
    file.and_then(|file| file.content.as_deref()).unwrap_or(DELETED_SIDE)
}

/// The changes that turn the target tip into the head with a repair applied, in path order by UTF-16 code units: the
/// repair's own changes (the last for a repeated path; a deletion of a path the tip lacks is none) and every other
/// difference from the tip to the head.
///
/// A file the head has exactly as the tip does is no change, even when its content cannot be read. Any other file that is
/// not a readable regular file cannot be published and stops the repair (`not_ready`), as does an incomplete tree.
pub(crate) fn repaired_from_tip(
    tip: &RuntimeSnapshot,
    head: &RuntimeSnapshot,
    repair: &[FileChange],
) -> Result<Vec<FileChange>> {
    let repaired: IndexMap<&str, &FileChange> =
        repair.iter().map(|change| (change.path.as_str(), change)).collect();
    let leave = repaired.keys().map(|path| (*path).to_owned()).collect();
    let mut changes = changes_between(tip, head, &leave).ok_or(Code::NotReady)?;
    let present = files_by_path(tip);
    let changes_tip = |change: &&FileChange| change.content.is_some() || present.contains_key(&*change.path);
    changes.extend(repaired.into_values().filter(changes_tip).cloned());
    changes.sort_by(|a, b| compare_utf16(&a.path, &b.path));
    Ok(changes)
}
