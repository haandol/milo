use std::collections::HashMap;

use base::Result;
use cruntime::{RuntimeSnapshotFile, RuntimeSnapshotFileKind};
use jsjson::Value;
use serde::Serialize;

use crate::data::data;

/// Bounds the paths a prompt lists, in bytes. A session reads its prompt again on every turn, so a longer list costs
/// more than the listing the model can run itself in the workspace.
const FILE_LIST_MAX: usize = 40_000;

/// Bounds the paths of the directories a prompt counts files in instead.
const DIRECTORY_LIST_MAX: usize = 4_000;

/// A snapshot's files as a prompt lists them.
pub(crate) struct FileListing {
    /// The paths, or the [`FileCounts`] when the paths pass [`FILE_LIST_MAX`].
    pub files: Value,
    /// The exceptions: each by itself, or grouped by what they share when the files are counted.
    pub notes: Value,
    pub counted: bool,
}

/// A listed file that is not plain text or came without its content.
#[derive(Serialize)]
struct FileNote<'a> {
    path: &'a str,
    kind: RuntimeSnapshotFileKind,
    reason: Option<&'a str>,
}

/// The files that share a kind and a reason.
#[derive(Serialize)]
struct FileNoteGroup<'a> {
    kind: RuntimeSnapshotFileKind,
    reason: Option<&'a str>,
    paths: Vec<&'a str>,
}

#[derive(Serialize)]
struct FileCounts<'a> {
    total: usize,
    directories: Vec<DirectoryCount<'a>>,
}

#[derive(Serialize)]
struct DirectoryCount<'a> {
    path: &'a str,
    files: usize,
}

/// The snapshot's files without their digests: every path, and a note for each exception. When the paths pass
/// [`FILE_LIST_MAX`] they are counted instead: the number of files under each directory down to the deepest level that
/// fits [`DIRECTORY_LIST_MAX`], and the exceptions still by path, grouped by what they share.
pub(crate) fn list_files(files: &[RuntimeSnapshotFile]) -> Result<FileListing> {
    let size: usize = files.iter().map(|file| file.path.len()).sum();
    if size > FILE_LIST_MAX {
        return Ok(FileListing {
            files: data(&count_files(files))?,
            notes: data(&group_notes(files))?,
            counted: true,
        });
    }
    let paths: Vec<&str> = files.iter().map(|file| file.path.as_str()).collect();
    let notes: Vec<FileNote> = exceptions(files)
        .map(|file| FileNote { path: &file.path, kind: file.kind, reason: file.reason.as_deref() })
        .collect();
    Ok(FileListing { files: data(&paths)?, notes: data(&notes)?, counted: false })
}

fn exceptions(files: &[RuntimeSnapshotFile]) -> impl Iterator<Item = &RuntimeSnapshotFile> {
    files.iter().filter(|file| file.kind != RuntimeSnapshotFileKind::Text || file.reason.is_some())
}

fn count_files(files: &[RuntimeSnapshotFile]) -> FileCounts<'_> {
    let mut counts = FileCounts { total: files.len(), directories: Vec::new() };
    for depth in 1.. {
        let level = count_directories(files, depth);
        if level.size > DIRECTORY_LIST_MAX {
            break;
        }
        counts.directories = level.directories;
        if !level.deeper {
            break;
        }
    }
    counts
}

struct Level<'a> {
    /// The directories of at most the level's depth, in the order of their first files.
    directories: Vec<DirectoryCount<'a>>,
    /// The bytes their paths take.
    size: usize,
    /// Whether a file lies deeper.
    deeper: bool,
}

fn count_directories(files: &[RuntimeSnapshotFile], depth: usize) -> Level<'_> {
    let mut level = Level { directories: Vec::new(), size: 0, deeper: false };
    let mut known = HashMap::new();
    for file in files {
        let mut above = directories_of(&file.path);
        for path in above.by_ref().take(depth) {
            let at = *known.entry(path).or_insert_with(|| {
                level.directories.push(DirectoryCount { path, files: 0 });
                level.size += path.len();
                level.directories.len() - 1
            });
            level.directories[at].files += 1;
        }
        level.deeper |= above.next().is_some();
    }
    level
}

/// The directories a file's path lies in, the topmost first.
pub(crate) fn directories_of(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices('/').map(|(at, _)| &path[..at])
}

fn group_notes(files: &[RuntimeSnapshotFile]) -> Vec<FileNoteGroup<'_>> {
    let mut groups: Vec<FileNoteGroup> = Vec::new();
    let mut known = HashMap::new();
    for file in exceptions(files) {
        let (kind, reason) = (file.kind, file.reason.as_deref());
        let at = *known.entry((kind, reason)).or_insert_with(|| {
            groups.push(FileNoteGroup { kind, reason, paths: Vec::new() });
            groups.len() - 1
        });
        groups[at].paths.push(&file.path);
    }
    groups
}
