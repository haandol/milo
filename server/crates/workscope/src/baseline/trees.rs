use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use cruntime::{EEncoding, RuntimeSnapshot, RuntimeSnapshotFile, RuntimeSnapshotFileKind, RuntimeSnapshotFileMode};
use cstore::{EChangeEncoding, FileChange};

use crate::repeats::repeats;
use crate::scope::snapshot_files_by_path;
use crate::text::atob;

/// The file's mode; one without a mode is a regular non-executable file.
fn mode_of(file: &RuntimeSnapshotFile) -> RuntimeSnapshotFileMode {
    file.mode.unwrap_or(RuntimeSnapshotFileMode::The100644)
}

const fn mode_when(executable: bool) -> RuntimeSnapshotFileMode {
    if executable { RuntimeSnapshotFileMode::The100755 } else { RuntimeSnapshotFileMode::The100644 }
}

/// The mode a published change writes: the source's unless the change states the executable bit.
fn changed_mode(change: &FileChange, prior: Option<&RuntimeSnapshotFile>) -> RuntimeSnapshotFileMode {
    match change.executable {
        Some(executable) => mode_when(executable),
        None => prior.map_or(RuntimeSnapshotFileMode::The100644, mode_of),
    }
}

fn is_regular(file: &RuntimeSnapshotFile) -> bool {
    matches!(file.kind, RuntimeSnapshotFileKind::Text | RuntimeSnapshotFileKind::Binary)
}

const fn change_encoding(encoding: EEncoding) -> EChangeEncoding {
    match encoding {
        EEncoding::Utf8 => EChangeEncoding::Utf8,
        EEncoding::Base64 => EChangeEncoding::Base64,
    }
}

/// Whether two versions of a path are the same file: both absent, or the same digest, kind and mode.
pub fn same_source_file(prior: Option<&RuntimeSnapshotFile>, next: Option<&RuntimeSnapshotFile>) -> bool {
    match (prior, next) {
        (Some(prior), Some(next)) => {
            prior.digest == next.digest && prior.kind == next.kind && mode_of(prior) == mode_of(next)
        }
        (None, None) => true,
        _ => false,
    }
}

/// One path of two trees with its file in each.
struct ComparedPath<'a> {
    path: &'a str,
    before: Option<&'a RuntimeSnapshotFile>,
    after: Option<&'a RuntimeSnapshotFile>,
}

/// The paths whose file differs between two trees, in path order by UTF-16 code units. None when either tree is
/// incomplete or repeats a path, so the difference cannot be stated.
fn differences<'a>(base: &'a RuntimeSnapshot, head: &'a RuntimeSnapshot) -> Option<Vec<ComparedPath<'a>>> {
    let (before, after) = (whole_tree(base)?, whole_tree(head)?);
    let mut paths: Vec<&str> =
        before.keys().chain(after.keys()).copied().collect::<HashSet<_>>().into_iter().collect();
    js::sort_utf16(&mut paths);
    let compared = paths.into_iter().map(|path| ComparedPath {
        path,
        before: before.get(path).copied(),
        after: after.get(path).copied(),
    });
    Some(compared.filter(|path| !same_source_file(path.before, path.after)).collect())
}

/// The files of a complete tree that repeats no path.
fn whole_tree(tree: &RuntimeSnapshot) -> Option<HashMap<&str, &RuntimeSnapshotFile>> {
    let files = snapshot_files_by_path(tree);
    (tree.complete && files.len() == tree.files.len()).then_some(files)
}

/// The paths whose file differs between two trees (added, removed, or another digest, kind or mode), in path order by
/// UTF-16 code units. None when either tree is incomplete or repeats a path, so the difference cannot be stated.
pub fn changed_paths(base: &RuntimeSnapshot, head: &RuntimeSnapshot) -> Option<Vec<String>> {
    Some(differences(base, head)?.into_iter().map(|changed| changed.path.to_owned()).collect())
}

/// The changes that turn base into head as Milo writes them, in path order by UTF-16 code units: every added or changed
/// regular file with its bytes, encoding and executable bit, and every removed path. Paths in `leave` are not compared.
/// None when either tree is incomplete or repeats a path, or when a changed file is not a readable regular file, so the
/// difference cannot be stated.
pub fn changes_between(
    base: &RuntimeSnapshot,
    head: &RuntimeSnapshot,
    leave: &HashSet<String>,
) -> Option<Vec<FileChange>> {
    let compared = differences(base, head)?.into_iter().filter(|changed| !leave.contains(changed.path));
    compared.map(|changed| written_change(changed.path, changed.after)).collect()
}

/// The change that leaves the path with this file, or without one. None when the file is not a readable regular one.
fn written_change(path: &str, file: Option<&RuntimeSnapshotFile>) -> Option<FileChange> {
    let path = path.to_owned();
    let Some(file) = file else {
        return Some(FileChange { path, content: None, encoding: EChangeEncoding::Utf8, executable: None });
    };
    let content = file.content.as_ref().filter(|_| is_regular(file))?;
    Some(FileChange {
        path,
        content: Some(content.clone()),
        encoding: change_encoding(file.encoding),
        executable: Some(mode_of(file) == RuntimeSnapshotFileMode::The100755),
    })
}

/// Whether tree is exactly source with the changes applied: the changes between the two complete trees are exactly the
/// given changes that change anything, each with the written bytes, encoding and mode. Every other file keeps its
/// digest, kind and mode, and no file is added or removed beyond the changes. An incomplete tree, a repeated path on
/// either side or among the changes, or an unreadable changed file never matches, so an unclear read never confirms a
/// tree.
pub fn tree_is_source_plus_changes(
    source: &RuntimeSnapshot,
    changes: &[FileChange],
    tree: &RuntimeSnapshot,
) -> bool {
    let Some(actual) = changes_between(source, tree, &HashSet::new()) else { return false };
    if repeats(changes.iter().map(|change| &change.path)) {
        return false;
    }
    let before = snapshot_files_by_path(source);
    let prior = |path: &str| before.get(path).copied();
    let effective: HashMap<&str, &FileChange> = changes
        .iter()
        .filter(|change| !change_keeps_source(change, prior(&change.path)))
        .map(|change| (change.path.as_str(), change))
        .collect();
    actual.len() == effective.len()
        && actual.iter().all(|found| {
            effective.get(found.path.as_str()).is_some_and(|change| wrote(change, found, prior(&found.path)))
        })
}

/// Whether the change found in a tree is what writing the intended one leaves.
fn wrote(intended: &FileChange, found: &FileChange, prior: Option<&RuntimeSnapshotFile>) -> bool {
    match (&intended.content, &found.content) {
        (None, None) => true,
        (Some(intended_content), Some(content)) => {
            intended_content == content
                && intended.encoding == found.encoding
                && changed_mode(intended, prior) == mode_when(found.executable == Some(true))
        }
        _ => false,
    }
}

/// Whether a change would leave the source file exactly as it is: the same bytes, encoding and mode of a regular file,
/// or the deletion of an absent one.
pub fn change_keeps_source(change: &FileChange, file: Option<&RuntimeSnapshotFile>) -> bool {
    match (&change.content, file) {
        (None, file) => file.is_none(),
        (Some(_), None) => false,
        (content, Some(file)) => {
            is_regular(file)
                && file.content == *content
                && change_encoding(file.encoding) == change.encoding
                && mode_of(file) == changed_mode(change, Some(file))
        }
    }
}

/// The text of a path after the changes. None for a missing, deleted or unreadable file.
pub fn resulting_text<'a>(
    source: &'a RuntimeSnapshot,
    changes: &'a [FileChange],
    path: &str,
) -> Option<Cow<'a, str>> {
    if let Some(change) = changes.iter().find(|change| change.path == path) {
        return Some(text(change.content.as_deref()?, change.encoding));
    }
    file_text(source.files.iter().find(|file| file.path == path)?)
}

/// The file's content as text. None for an unreadable file.
pub(super) fn file_text(file: &RuntimeSnapshotFile) -> Option<Cow<'_, str>> {
    Some(text(file.content.as_deref()?, change_encoding(file.encoding)))
}

/// Content as text: UTF-8 content as it is, and base64 content decoded, its leading byte order mark dropped. Content
/// that is not base64 reads as empty.
fn text(content: &str, encoding: EChangeEncoding) -> Cow<'_, str> {
    if encoding == EChangeEncoding::Utf8 {
        return Cow::Borrowed(content);
    }
    let bytes = atob(content).unwrap_or_default();
    let text = jsjson::decode_utf8(&bytes);
    Cow::Owned(text.strip_prefix('\u{FEFF}').unwrap_or(&text).to_owned())
}
