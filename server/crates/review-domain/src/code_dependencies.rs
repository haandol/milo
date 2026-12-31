//! The external code a changed file brings in by itself.

use std::borrow::Cow;
use std::collections::HashSet;

use cruntime::RuntimeSnapshotFile;
use cstore::{DiffFile, FileKind};

use crate::check_changes::added_lines;
use crate::inline_declarations::INLINE_DECLARATIONS;
use crate::source::{Source, content, is_text};

/// The external references the content makes in every registered inline form its file name allows.
fn external_references<'t>(path: &str, content: &'t str) -> HashSet<&'t str> {
    INLINE_DECLARATIONS.iter().filter(|form| form.applies(path)).flat_map(|form| form.references(content)).collect()
}

/// The code a file holds: nothing for an entry that is no text. None when it could not be read.
fn code(file: &RuntimeSnapshotFile) -> Option<Cow<'_, str>> {
    if is_text(file) { content(file) } else { Some("".into()) }
}

/// Whether a changed code, markup, style, script or notebook file brings in external code no declaration file records, in
/// one of the registered inline forms ([`INLINE_DECLARATIONS`]): an external module specifier or URL import, a script or
/// stylesheet tag loading from another host, an import map entry, a stylesheet import, or inline script dependency
/// metadata such as a Python script block or a Ruby `bundler/inline` Gemfile, that the file's base version (its earlier
/// path for a rename) does not already make.
///
/// A head version that cannot be read may bring in anything the change adds. With an unreadable base version an external
/// reference on an added line counts as new, or any when the diff is unknown. Either is unconfirmed, never none.
pub(crate) fn brings_external_code(file: &DiffFile, base: &Source<'_>, head: &Source<'_>) -> bool {
    if file.kind == FileKind::Binary || !INLINE_DECLARATIONS.iter().any(|form| form.applies(&file.path)) {
        return false;
    }
    let Some(next) = head.file(&file.path) else { return false };
    let Some(after) = code(next) else { return file.additions > 0.0 };
    let now = external_references(&file.path, &after);
    if now.is_empty() {
        return false;
    }
    let from = file.previous_path.as_ref().unwrap_or(&file.path);
    match base.file(from).map_or(Some("".into()), code) {
        Some(before) => !now.is_subset(&external_references(from, &before)),
        None => adds_any(file.patch.as_deref().unwrap_or_default(), &now),
    }
}

/// Whether an added line of the diff holds one of the references; an unknown diff may.
fn adds_any(patch: &str, references: &HashSet<&str>) -> bool {
    let added = added_lines(patch).collect::<Vec<_>>().join("\n");
    patch.is_empty() || references.iter().any(|reference| added.contains(reference))
}
