//! The regular files of a workspace, and what a round changed of them.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;

use base::{Result, ResultExt};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use cap_std::ambient_authority;
use cap_std::fs::Dir;
use cruntime::{Change, EEncoding, INPUT_MAX_BYTES};
use js::compare_utf16;

use crate::invalid_input;
use crate::stamps::{Baseline, ENTRIES_MAX, Kind, Stamp, walk};
use crate::start::{CHANGE_CONTENT_MAX, check_repository_path};
use crate::workspace::Workspace;

/// One regular file: its bytes and whether any execute bit is set.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct File {
    pub bytes: Bytes,
    pub executable: bool,
}

/// The regular files of a workspace outside `.git`, by repository path. Two equal trees hold the same paths with the
/// same bytes and modes.
pub type Tree = BTreeMap<String, File>;

/// The tree's files in the order of a sorted depth-first walk of the workspace: segment by segment, by UTF-16 code
/// units.
pub fn in_walk_order(tree: &Tree) -> Vec<(&str, &File)> {
    let mut files: Vec<(&str, &File)> = tree.iter().map(|(path, file)| (path.as_str(), file)).collect();
    files.sort_by(|(a, _), (b, _)| walk_order(a, b));
    files
}

fn walk_order(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.split('/'), b.split('/'));
    loop {
        match (a.next(), b.next()) {
            (Some(left), Some(right)) if left == right => {}
            (Some(left), Some(right)) => return compare_utf16(left, right),
            (left, right) => return left.is_some().cmp(&right.is_some()),
        }
    }
}

/// Whether every file of `before` is still in `after` with the same bytes and mode. Build artifacts may be added;
/// registered checks cannot rewrite any source they were meant to verify.
pub fn unchanged_source(before: &Tree, after: &Tree) -> bool {
    before.iter().all(|(path, file)| after.get(path) == Some(file))
}

/// The regular files of the workspace at `root`. Read it only after namespace cleanup; it never uses candidate-reported
/// diffs or repository-controlled Git filters. Symbolic links, special files, hard links, paths that are not repository
/// paths, and trees over [`INPUT_MAX_BYTES`] are invalid input.
pub fn read_tree(root: &Path) -> Result<Tree> {
    let root = open_root(root)?;
    let mut reader = Reader::default();
    walk(&root, |path, stamp| {
        check_repository_path(path)?;
        match stamp.kind {
            Kind::Directory => Ok(()),
            _ => reader.read(&root, path, stamp),
        }
    })?;
    Ok(reader.files)
}

pub(crate) fn open_root(root: &Path) -> Result<Dir> {
    Dir::open_ambient_dir(root, ambient_authority()).context("open workspace directory")
}

/// The files read so far and their size.
#[derive(Default)]
struct Reader {
    files: Tree,
    total: u64,
}

impl Reader {
    fn read(&mut self, root: &Dir, path: &str, stamp: &Stamp) -> Result<()> {
        if !stamp.is_only_file() {
            return Err(invalid_input());
        }
        self.add(stamp.size)?;
        let bytes = root.read(path).context("read workspace file")?.into();
        self.files.insert(path.to_owned(), File { bytes, executable: stamp.is_executable() });
        Ok(())
    }

    fn keep(&mut self, path: &str, file: &File) {
        self.total = self.total.saturating_add(file.bytes.len() as u64);
        self.files.insert(path.to_owned(), file.clone());
    }

    fn add(&mut self, size: u64) -> Result<()> {
        self.total = self.total.saturating_add(size);
        self.check_total()
    }

    fn check_total(&self) -> Result<()> {
        if self.total > INPUT_MAX_BYTES as u64 { Err(invalid_input()) } else { Ok(()) }
    }
}

impl Workspace {
    /// Reads the workspace as [`read_tree`] does. A workspace with a baseline yields its candidate view instead: entries
    /// unchanged since the baseline keep their view value (or stay out), and everything else is read and validated as
    /// it is.
    pub fn tree(&self) -> Result<Tree> {
        match &self.baseline {
            None => read_tree(&self.path),
            Some(baseline) => candidate_view(&self.path, baseline),
        }
    }

    /// Whether every file of `source`, a tree of this workspace, still has the same bytes and mode, as a registered check
    /// has to leave them. What the check added is not judged: a build may leave links and more than a candidate may hold,
    /// and a [`rebase`](Workspace::rebase) on `source` keeps all of it out of the candidate.
    pub fn keeps(&self, source: &Tree) -> Result<bool> {
        let root = open_root(&self.path)?;
        let baseline = self.baseline.as_ref();
        let mut missing: HashSet<&str> = source.keys().map(String::as_str).collect();
        let mut kept = true;
        walk(&root, |path, stamp| {
            let Some(file) = source.get(path) else { return Ok(()) };
            missing.remove(path);
            kept = kept
                && match baseline.filter(|baseline| baseline.unchanged(&root, path, stamp)) {
                    Some(baseline) => baseline.view.get(path) == Some(file),
                    None => is_file(&root, path, stamp, file)?,
                };
            Ok(())
        })?;
        // As in the candidate view: what was absent at the baseline and still is keeps its value.
        let absent = |path: &str| {
            baseline.is_some_and(|baseline| !baseline.has(path) && baseline.view.get(path) == source.get(path))
        };
        Ok(kept && missing.into_iter().all(absent))
    }

    /// The round's file changes against the base snapshot, in path order: a removed file has null content, and a changed
    /// or added file holds its content as UTF-8 text, or as base64 when it holds a NUL byte or is not valid UTF-8, with
    /// its execute bit. A round that leaves a path the snapshot could not materialize, or a changed file over
    /// [`CHANGE_CONTENT_MAX`] bytes, is invalid input.
    pub fn changes(&self) -> Result<Vec<Change>> {
        self.changes_to(&self.tree()?)
    }

    /// The [`changes`](Workspace::changes) and the [`tree`](Workspace::tree) they were taken from, read in one walk of
    /// the workspace.
    pub fn changes_and_tree(&self) -> Result<(Vec<Change>, Tree)> {
        let current = self.tree()?;
        Ok((self.changes_to(&current)?, current))
    }

    fn changes_to(&self, current: &Tree) -> Result<Vec<Change>> {
        let paths: BTreeSet<&String> = self.original.keys().chain(current.keys()).collect();
        let mut paths: Vec<&String> = paths.into_iter().collect();
        paths.sort_by(|a, b| compare_utf16(a, b));
        let mut changes = Vec::new();
        for path in paths {
            if self.unavailable.contains(path) {
                return Err(invalid_input());
            }
            let after = current.get(path);
            if after != self.original.get(path) {
                changes.push(after.map_or_else(|| Ok(removed(path)), |after| changed(path, after))?);
            }
        }
        Ok(changes)
    }
}

/// Whether the entry is a regular file with the file's bytes and mode.
fn is_file(root: &Dir, path: &str, stamp: &Stamp, file: &File) -> Result<bool> {
    let same = stamp.is_only_file()
        && stamp.is_executable() == file.executable
        && stamp.size == file.bytes.len() as u64
        && root.read(path).context("read workspace file")? == file.bytes;
    Ok(same)
}

fn candidate_view(root: &Path, baseline: &Baseline) -> Result<Tree> {
    let root = open_root(root)?;
    let mut reader = Reader::default();
    let mut present = HashSet::new();
    walk(&root, |path, stamp| {
        if stamp.kind == Kind::Directory {
            return Ok(());
        }
        present.insert(path.to_owned());
        if present.len() > ENTRIES_MAX {
            return Err(invalid_input());
        }
        if baseline.unchanged(&root, path, stamp) {
            if let Some(kept) = baseline.view.get(path) {
                reader.keep(path, kept);
            }
            return Ok(());
        }
        check_repository_path(path)?;
        reader.read(&root, path, stamp)
    })?;
    // A view entry that was absent at the baseline (a hook removed it) and is still absent keeps its value.
    for (path, file) in &baseline.view {
        if !present.contains(path) && !baseline.has(path) {
            reader.keep(path, file);
        }
    }
    reader.check_total()?;
    Ok(reader.files)
}

fn removed(path: &str) -> Change {
    Change { path: path.to_owned(), ..Change::new(EEncoding::Utf8) }
}

fn changed(path: &str, after: &File) -> Result<Change> {
    if after.bytes.len() > CHANGE_CONTENT_MAX {
        return Err(invalid_input());
    }
    let text = std::str::from_utf8(&after.bytes).ok().filter(|text| !text.contains('\0'));
    let (content, encoding) = match text {
        Some(text) => (text.to_owned(), EEncoding::Utf8),
        None => (STANDARD.encode(&after.bytes), EEncoding::Base64),
    };
    Ok(Change { path: path.to_owned(), content: Some(content), executable: Some(after.executable), encoding })
}
