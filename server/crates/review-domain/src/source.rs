//! A repository's source at one commit, as a provider read it.

use std::borrow::Cow;
use std::collections::HashMap;

use cruntime::{EEncoding, RuntimeSnapshot, RuntimeSnapshotFile, RuntimeSnapshotFileKind};
use cstore::DiffFile;
use workscope::scope::snapshot_files_by_path;

/// A snapshot with its files found by path.
pub(crate) struct Source<'a> {
    pub snapshot: &'a RuntimeSnapshot,
    by_path: HashMap<&'a str, &'a RuntimeSnapshotFile>,
}

impl<'a> Source<'a> {
    pub fn new(snapshot: &'a RuntimeSnapshot) -> Source<'a> {
        Source { snapshot, by_path: snapshot_files_by_path(snapshot) }
    }

    /// Whether every file of the commit is in the snapshot.
    pub fn complete(&self) -> bool {
        self.snapshot.complete
    }

    pub fn paths(&self) -> impl Iterator<Item = &'a str> {
        self.snapshot.files.iter().map(|file| file.path.as_str())
    }

    pub fn has(&self, path: &str) -> bool {
        self.by_path.contains_key(path)
    }

    pub fn file(&self, path: &str) -> Option<&'a RuntimeSnapshotFile> {
        self.by_path.get(path).copied()
    }

    /// The text of the file; None when there is no file, it holds no text or it could not be read.
    pub fn text(&self, path: &str) -> Option<Cow<'a, str>> {
        self.file(path).filter(|file| is_text(file)).and_then(content)
    }
}

/// Whether the entry is a text file, not a binary one, a link or a submodule.
pub(crate) fn is_text(file: &RuntimeSnapshotFile) -> bool {
    file.kind == RuntimeSnapshotFileKind::Text
}

/// The content of a text file, a base64 one decoded with replacement; None when it could not be read.
pub(crate) fn content(file: &RuntimeSnapshotFile) -> Option<Cow<'_, str>> {
    file.content.as_deref().map(|content| decoded(content, file.encoding == EEncoding::Base64))
}

/// The text that a content, which may be base64, stands for.
pub(crate) fn decoded(content: &str, is_base64: bool) -> Cow<'_, str> {
    if !is_base64 {
        return content.into();
    }
    jsjson::decode_utf8(&js::decode_base64(content)).into_owned().into()
}

/// The path a renamed file had at the base.
pub(crate) fn previous_path(file: &DiffFile) -> Option<&str> {
    file.previous_path.as_deref().filter(|path| !path.is_empty())
}
