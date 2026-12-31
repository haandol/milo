use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use cruntime::{EEncoding, RuntimeSnapshotFile, RuntimeSnapshotFileKind, RuntimeSnapshotFileMode};
use domain::SnapshotTooLarge;
use jsjson::quoted_length;
use sha2::{Digest, Sha256};

use crate::values::is_binary;

// The fixed reasons a snapshot file carries no content or is not read as text.
pub const SENSITIVE_REASON: &str = "민감한 파일은 분석에서 제외합니다.";
pub const LINK_REASON: &str = "연결 파일은 실행·분석 범위를 별도로 확인해야 합니다.";
pub const FILE_TOO_LARGE_REASON: &str = "파일 크기가 개별 분석 한도를 초과합니다.";
pub const SNAPSHOT_TOO_LARGE_REASON: &str = "스냅샷 전체 분석 한도를 초과합니다.";
pub const BINARY_REASON: &str = "바이너리 의미는 별도로 검토합니다.";

/// The largest encoded size of a snapshot: what its files take as JSON in a work input. The work input holds at most
/// 64 MiB; the other 16 MiB are left for the rest of the input.
pub const SNAPSHOT_MAX_BYTES: usize = 48 * 1024 * 1024;

/// What a snapshot's JSON takes besides its files: its keys, commit and flag.
const SNAPSHOT_OVERHEAD: usize = 128;

/// A snapshot file with its content, base64 encoded when it is binary, its SHA-256 digest and its mode.
pub fn snapshot_file(path: impl Into<String>, content: &[u8], executable: bool) -> RuntimeSnapshotFile {
    use RuntimeSnapshotFileMode::{The100644, The100755};
    let file = RuntimeSnapshotFile {
        path: path.into(),
        digest: hex::encode(Sha256::digest(content)),
        mode: Some(if executable { The100755 } else { The100644 }),
        ..RuntimeSnapshotFile::new(EEncoding::Utf8, RuntimeSnapshotFileKind::Text)
    };
    if is_binary(content) {
        return RuntimeSnapshotFile {
            content: Some(STANDARD.encode(content)),
            encoding: EEncoding::Base64,
            kind: RuntimeSnapshotFileKind::Binary,
            reason: Some(BINARY_REASON.into()),
            ..file
        };
    }
    RuntimeSnapshotFile { content: Some(String::from_utf8_lossy(content).into_owned()), ..file }
}

/// What an optional text takes in JSON: quoted, or null.
fn quoted(text: Option<&str>) -> usize {
    text.map_or("null".len(), quoted_length)
}

/// What a file takes in a snapshot's JSON with this content and reason: its entry with every key and the separator
/// before it.
fn encoded_size(file: &RuntimeSnapshotFile, content: Option<&str>, reason: Option<&str>) -> usize {
    let mode = file.mode.map_or(0, |mode| r#","mode":"#.len() + quoted_length(mode.as_str()));
    r#",{"content":,"digest":,"encoding":,"kind":,"path":,"reason":}"#.len()
        + quoted(content)
        + quoted_length(&file.digest)
        + quoted_length(file.encoding.as_str())
        + quoted_length(file.kind.as_str())
        + quoted_length(&file.path)
        + quoted(reason)
        + mode
}

/// What the file takes as it is.
fn current_size(file: &RuntimeSnapshotFile) -> usize {
    encoded_size(file, file.content.as_deref(), file.reason.as_deref())
}

/// What the file takes once [`omit`] left its content out.
fn omitted_size(file: &RuntimeSnapshotFile) -> usize {
    encoded_size(file, None, Some(SNAPSHOT_TOO_LARGE_REASON))
}

/// The content the snapshot limit may leave out of the file: a binary file's.
fn omissible(file: &RuntimeSnapshotFile) -> Option<&str> {
    file.content.as_deref().filter(|_| file.kind == RuntimeSnapshotFileKind::Binary)
}

/// Leaves a binary file's content out for the snapshot limit. Its path, kind, encoding, mode and content digest stay, so
/// the file compares as the same file whether or not a snapshot kept its content.
fn omit(file: &mut RuntimeSnapshotFile) {
    file.content = None;
    file.reason = Some(SNAPSHOT_TOO_LARGE_REASON.into());
}

/// The least a snapshot that is being read can take, every binary file's content left out, so an adapter stops reading a
/// commit as soon as its text alone is past [`SNAPSHOT_MAX_BYTES`].
#[derive(Debug)]
pub struct SnapshotSize {
    least: usize,
}

impl Default for SnapshotSize {
    fn default() -> SnapshotSize {
        SnapshotSize { least: SNAPSHOT_OVERHEAD }
    }
}

impl SnapshotSize {
    /// Counts a file the snapshot lists; fails once what cannot be left out is past [`SNAPSHOT_MAX_BYTES`].
    pub fn add(&mut self, file: &RuntimeSnapshotFile) -> Result<(), SnapshotTooLarge> {
        self.least += if omissible(file).is_some() { omitted_size(file) } else { current_size(file) };
        if self.least > SNAPSHOT_MAX_BYTES { Err(SnapshotTooLarge) } else { Ok(()) }
    }
}

/// Fits a commit's files in [`SNAPSHOT_MAX_BYTES`]. Files that already fit are left as they are. Otherwise binary files
/// lose their content, the largest encoded content first and paths in UTF-16 order among equals, until the snapshot
/// fits; text never does. When the text alone is past the limit nothing changes and the snapshot is refused. Which files
/// lose their content depends only on their sizes and paths, never on the order they are listed in.
pub fn fit_snapshot(files: &mut [RuntimeSnapshotFile]) -> Result<(), SnapshotTooLarge> {
    fit_within(files, SNAPSHOT_MAX_BYTES)
}

pub(super) fn fit_within(files: &mut [RuntimeSnapshotFile], limit: usize) -> Result<(), SnapshotTooLarge> {
    /// A file the limit may leave the content of out.
    struct Candidate {
        index: usize,
        content: usize,
        /// What the file takes as it is, and without its content.
        size: usize,
        omitted: usize,
    }
    let mut total = SNAPSHOT_OVERHEAD;
    let mut least = SNAPSHOT_OVERHEAD;
    let mut candidates = Vec::new();
    for (index, file) in files.iter().enumerate() {
        let size = current_size(file);
        total += size;
        least += match omissible(file) {
            Some(content) => {
                let omitted = omitted_size(file);
                candidates.push(Candidate { index, content: quoted_length(content), size, omitted });
                omitted
            }
            None => size,
        };
    }
    if total <= limit {
        return Ok(());
    }
    if least > limit {
        return Err(SnapshotTooLarge);
    }
    candidates.sort_by(|a, b| {
        let by_path = || js::compare_utf16(&files[a.index].path, &files[b.index].path);
        b.content.cmp(&a.content).then_with(by_path)
    });
    for candidate in candidates {
        if total <= limit {
            break;
        }
        omit(&mut files[candidate.index]);
        total = total - candidate.size + candidate.omitted;
    }
    Ok(())
}
