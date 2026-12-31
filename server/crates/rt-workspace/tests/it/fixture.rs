use std::path::Path;

use base::Result;
use cruntime::{Change, EEncoding, RuntimeError, RuntimeSnapshot, RuntimeSnapshotFile, RuntimeSnapshotFileKind};
use rt_process::RuntimeFailure;
use sha2::{Digest, Sha256};

pub fn digest(text: &str) -> String {
    hex::encode(Sha256::digest(text))
}

pub fn text_file(path: &str, content: &str) -> RuntimeSnapshotFile {
    RuntimeSnapshotFile {
        path: path.into(),
        content: Some(content.into()),
        digest: digest(content),
        ..RuntimeSnapshotFile::new(EEncoding::Utf8, RuntimeSnapshotFileKind::Text)
    }
}

/// A complete source snapshot of text files, whose commit is made up from a label.
pub fn snapshot(files: &[(&str, &str)], label: &str) -> RuntimeSnapshot {
    RuntimeSnapshot {
        sha: digest(label)[..40].into(),
        complete: true,
        files: files.iter().map(|(path, content)| text_file(path, content)).collect(),
    }
}

pub fn write_change(path: &str, content: &str) -> Change {
    Change { path: path.into(), content: Some(content.into()), ..Change::new(EEncoding::Utf8) }
}

pub fn remove_change(path: &str) -> Change {
    Change { path: path.into(), ..Change::new(EEncoding::Utf8) }
}

/// The change as a round answers it: with the file's execute bit.
pub fn with_mode(change: Change, executable: bool) -> Change {
    Change { executable: Some(executable), ..change }
}

pub fn write(root: &Path, path: &str, content: &str) {
    let path = root.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

pub fn read(root: &Path, path: &str) -> String {
    std::fs::read_to_string(root.join(path)).unwrap()
}

pub fn exists(root: &Path, path: &str) -> bool {
    root.join(path).symlink_metadata().is_ok()
}

#[track_caller]
pub fn assert_refused<T>(result: Result<T>, code: RuntimeError) {
    assert_eq!(RuntimeFailure::code_of(&result.err().expect("a refusal")), Some(code));
}
