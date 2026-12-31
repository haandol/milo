//! What tells an entry of a workspace that nothing touched since a moment from one that something did.

use std::collections::HashMap;
use std::time::{Duration, SystemTime};

use base::{Result, ResultExt, bail};
use cap_std::fs::{Dir, Metadata, MetadataExt};
use js::compare_utf16;
use sha2::{Digest, Sha256};

use crate::invalid_input;
use crate::tree::Tree;

/// Bounds the entries a stamped tree may have: hook-installed trees such as dependencies can be large, and beyond this
/// many entries the round is refused.
pub(crate) const ENTRIES_MAX: usize = 1_000_000;

/// How close to a baseline an entry's change time may be for a later write to leave it the same: file timestamps advance
/// in kernel ticks (up to 10 ms), so a rewrite of the same size within the tick in which the entry was stamped keeps its
/// stamp. Git calls such entries racily clean.
const RACY_WINDOW: Duration = Duration::from_millis(20);

/// Seconds and nanoseconds since the epoch.
type Moment = (i64, i64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Directory,
    File,
    Symlink,
    Other,
}

/// An entry's identity and change state. Any write or metadata change moves its change time, which an unprivileged
/// process cannot set back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Stamp {
    pub kind: Kind,
    pub size: u64,
    device: u64,
    inode: u64,
    modified: Moment,
    changed: Moment,
    mode: u32,
    links: u64,
}

impl Stamp {
    /// The stamp of an entry whose metadata was read without following a symbolic link.
    pub fn of(metadata: &Metadata) -> Stamp {
        let kind = match metadata.file_type() {
            kind if kind.is_dir() => Kind::Directory,
            kind if kind.is_file() => Kind::File,
            kind if kind.is_symlink() => Kind::Symlink,
            _ => Kind::Other,
        };
        Stamp {
            kind,
            size: metadata.size(),
            device: metadata.dev(),
            inode: metadata.ino(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
            mode: metadata.mode(),
            links: metadata.nlink(),
        }
    }

    /// Whether the entry is a regular file without another hard link.
    pub fn is_only_file(&self) -> bool {
        self.kind == Kind::File && self.links == 1
    }

    pub fn is_executable(&self) -> bool {
        self.mode & 0o111 != 0
    }
}

/// Visits every entry of a workspace outside the top-level `.git` in a sorted depth-first walk, without following
/// symbolic links and without ever leaving `root`.
pub(crate) fn walk(root: &Dir, mut visit: impl FnMut(&str, &Stamp) -> Result<()>) -> Result<()> {
    // The entries still to visit, the next one last, so the depth of a tree costs neither stack nor open directories.
    let mut open = entries(root, "")?;
    open.retain(|(path, _)| path != ".git");
    while let Some((path, stamp)) = open.pop() {
        visit(&path, &stamp)?;
        if stamp.kind == Kind::Directory {
            let directory = root.open_dir(&path).context("read workspace directory")?;
            open.extend(entries(&directory, &path)?);
        }
    }
    Ok(())
}

/// The entries of the directory at `parent`, the first in walk order last.
fn entries(directory: &Dir, parent: &str) -> Result<Vec<(String, Stamp)>> {
    let mut names = Vec::new();
    for entry in directory.entries().context("read workspace directory")? {
        let Ok(name) = entry.context("read workspace directory")?.file_name().into_string() else {
            // Such a name has no repository path; it cannot be read back as one.
            bail!("read workspace directory: an entry name is not UTF-8");
        };
        names.push(name);
    }
    names.sort_by(|a, b| compare_utf16(b, a));
    let stamped = |name: String| {
        let metadata = directory.symlink_metadata(&name).context("read workspace entry")?;
        let path = if parent.is_empty() { name } else { format!("{parent}/{name}") };
        Ok((path, Stamp::of(&metadata)))
    };
    names.into_iter().map(stamped).collect()
}

/// What a workspace looked like once something other than Codex changed it (workspace hooks before Codex, trusted checks
/// between turns), and the candidate view to keep. An entry unchanged since keeps its view value, so a file only a hook
/// or a check changed never enters the candidate, while anything Codex touches afterwards is read as it is.
pub(crate) struct Baseline {
    entries: HashMap<String, Stamped>,
    pub view: Tree,
}

struct Stamped {
    stamp: Stamp,
    content: Content,
}

/// What a baseline knows of an entry's content.
enum Content {
    /// The entry settled before the baseline: its stamp alone tells whether it changed.
    Settled,
    /// The digest of a file that changed within [`RACY_WINDOW`] before it was stamped: it is unchanged only while its
    /// content still has the digest.
    Racy([u8; 32]),
    /// Such a file whose content could not be read: it counts as changed.
    Unread,
}

impl Baseline {
    #[expect(clippy::disallowed_methods, reason = "compared with the files' times")]
    pub fn new(root: &Dir, view: Tree) -> Result<Baseline> {
        Baseline::since(moment(SystemTime::now() - RACY_WINDOW), root, view)
    }

    /// Stamps every entry outside `.git` but the directories, without validating names. It reads only the regular files
    /// that changed at `racy` or later.
    fn since(racy: Moment, root: &Dir, view: Tree) -> Result<Baseline> {
        let mut entries = HashMap::new();
        walk(root, |path, stamp| {
            if stamp.kind == Kind::Directory {
                return Ok(());
            }
            let content = match stamp.kind {
                Kind::File if stamp.changed >= racy || stamp.modified >= racy => {
                    digest(root, path).map_or(Content::Unread, Content::Racy)
                }
                _ => Content::Settled,
            };
            entries.insert(path.to_owned(), Stamped { stamp: stamp.clone(), content });
            if entries.len() > ENTRIES_MAX { Err(invalid_input()) } else { Ok(()) }
        })?;
        Ok(Baseline { entries, view })
    }

    /// Whether the entry was there at the baseline.
    pub fn has(&self, path: &str) -> bool {
        self.entries.contains_key(path)
    }

    /// Whether the entry is as the baseline stamped it.
    pub fn unchanged(&self, root: &Dir, path: &str, stamp: &Stamp) -> bool {
        self.entries.get(path).is_some_and(|before| {
            before.stamp == *stamp
                && match before.content {
                    Content::Settled => true,
                    Content::Racy(content) => digest(root, path) == Some(content),
                    Content::Unread => false,
                }
        })
    }
}

fn digest(root: &Dir, path: &str) -> Option<[u8; 32]> {
    root.read(path).ok().map(|bytes| Sha256::digest(bytes).into())
}

fn moment(time: SystemTime) -> Moment {
    let since = time.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
    (since.as_secs().try_into().unwrap_or(i64::MAX), since.subsec_nanos().into())
}

#[cfg(test)]
#[path = "stamps_tests.rs"]
mod stamps_tests;
