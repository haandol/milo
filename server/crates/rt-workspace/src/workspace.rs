use std::collections::BTreeSet;
use std::fs::DirBuilder;
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use base::{Result, ResultExt};
use cap_std::fs::{Dir, OpenOptions, OpenOptionsExt, Permissions, PermissionsExt};
use cruntime::{Change, RuntimeError, RuntimeSnapshot};
use ctx::Ctx;
use rt_process::{Options, RuntimeFailure, run};

use crate::stamps::{Baseline, Stamp};
use crate::start::{Start, content_bytes};
use crate::tree::{File, Tree, open_root};

/// Each Git command's deadline.
const GIT_TIMEOUT: Duration = Duration::from_secs(15);

/// The image's Git; the workspace never resolves Git through PATH.
const GIT: &str = "/usr/bin/git";

/// One round's task workspace and the fixed start point it was made from.
pub struct Workspace {
    /// The workspace directory.
    pub path: PathBuf,
    /// The base snapshot's materialized files.
    pub original: Tree,
    /// The base snapshot's paths it cannot materialize (no content, symbolic links, submodules); a round that leaves any
    /// of them is refused.
    pub unavailable: BTreeSet<String>,
    /// Set once something other than Codex changed the tree.
    pub(crate) baseline: Option<Baseline>,
}

impl Workspace {
    /// Makes the current tree the new baseline with `view` as its candidate view: what changed since `view` was taken (by
    /// a hook or a trusted check) stays out of later candidate trees and changes.
    pub fn rebase(&mut self, view: Tree) -> Result<()> {
        self.baseline = Some(Baseline::new(&open_root(&self.path)?, view)?);
        Ok(())
    }
}

/// Materializes the fixed start point in `root/workspace`: the base snapshot committed as one commit, with changes
/// applied on top of it in the working tree. The workspace has no remote, Git hooks, credential helper or inherited Git
/// configuration. The whole start point is validated before anything is written; a start point that does not match the
/// contract is invalid input, and an ended context is cancelled.
pub async fn prepare(ctx: &Ctx, root: &Path, snapshot: &RuntimeSnapshot, changes: &[Change]) -> Result<Workspace> {
    let start = Start::new(snapshot, changes)?;
    let path = write_original(ctx, root, &start.original)?;
    git(ctx, &path, &["init", "--quiet"]).await?;
    // Every supplied materialized file was tracked, even if its own .gitignore now excludes it.
    git(ctx, &path, &["add", "--force", "--all"]).await?;
    git(ctx, &path, &["commit", "--quiet", "--allow-empty", "-m", "Fixed source snapshot"]).await?;
    apply(&path, changes)?;
    Ok(Workspace { path, original: start.original, unavailable: start.unavailable, baseline: None })
}

/// Writes the same working tree as [`prepare`] in `root/workspace`, without the repository: no `.git`, so nothing tells
/// the base from the changes but the files themselves. It validates the start point as [`prepare`] does and answers the
/// workspace's path.
pub fn materialize(ctx: &Ctx, root: &Path, snapshot: &RuntimeSnapshot, changes: &[Change]) -> Result<PathBuf> {
    let start = Start::new(snapshot, changes)?;
    let path = write_original(ctx, root, &start.original)?;
    apply(&path, changes)?;
    Ok(path)
}

/// Reuses the workspace at `path` that an earlier round of the same request left in session storage. None when it is not
/// exactly the fixed start point: every file of the base commit plus changes with the same bytes and mode, nothing the
/// start point removes, and no other file Git would track. What the start point's ignore rules exclude (installed
/// dependencies, build output) stays as the cache. The candidate view is the start point itself, so a cached file enters
/// the candidate only if Codex changes it.
pub(crate) async fn reuse(
    ctx: &Ctx,
    path: &Path,
    snapshot: &RuntimeSnapshot,
    changes: &[Change],
) -> Result<Option<Workspace>> {
    let start = Start::new(snapshot, changes)?;
    let root = open_root(path)?;
    for (path, file) in &start.expected {
        cancelled(ctx)?;
        if !holds(&root, path, file)? {
            return Ok(None);
        }
    }
    let mut removed =
        start.original.keys().chain(&start.unavailable).filter(|path| !start.expected.contains_key(*path));
    if removed.any(|path| root.symlink_metadata(path).is_ok()) {
        return Ok(None);
    }
    let untracked = git(ctx, path, &["ls-files", "--others", "--exclude-standard", "-z"]).await?;
    if untracked.split('\0').any(|path| !path.is_empty() && !start.expected.contains_key(path)) {
        return Ok(None);
    }
    let baseline = Some(Baseline::new(&root, start.expected)?);
    Ok(Some(Workspace { path: path.into(), original: start.original, unavailable: start.unavailable, baseline }))
}

/// Whether the workspace has the file with the same bytes and mode.
fn holds(root: &Dir, path: &str, file: &File) -> Result<bool> {
    let Ok(metadata) = root.symlink_metadata(path) else { return Ok(false) };
    let stamp = Stamp::of(&metadata);
    if !stamp.is_only_file() || stamp.size != file.bytes.len() as u64 || stamp.is_executable() != file.executable {
        return Ok(false);
    }
    Ok(root.read(path).context("read cached file")? == file.bytes)
}

fn cancelled(ctx: &Ctx) -> Result<()> {
    ctx.check().map_err(|ended| RuntimeFailure(RuntimeError::Cancelled).caused_by(ended))
}

/// Creates `root/workspace` and writes the start point's original files in it.
fn write_original(ctx: &Ctx, root: &Path, original: &Tree) -> Result<PathBuf> {
    let path = root.join("workspace");
    DirBuilder::new().mode(0o700).create(&path).context("create workspace")?;
    let root = open_root(&path)?;
    for (path, file) in original {
        cancelled(ctx)?;
        write_new(&root, path, file)?;
    }
    Ok(path)
}

/// Writes a file that must not exist yet, creating its directories.
fn write_new(root: &Dir, path: &str, file: &File) -> Result<()> {
    create_parents(root, path).context("create snapshot directory")?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true).mode(mode(file.executable));
    let mut target = root.open_with(path, &options).context("create snapshot file")?;
    io::Write::write_all(&mut target, &file.bytes).context("write snapshot file")
}

/// Writes the changes over the start point's files in the working tree at `path`.
fn apply(path: &Path, changes: &[Change]) -> Result<()> {
    let root = open_root(path)?;
    for change in changes {
        let Some(content) = &change.content else {
            remove_file(&root, &change.path).context("remove change")?;
            continue;
        };
        create_parents(&root, &change.path).context("create change directory")?;
        root.write(&change.path, content_bytes(content, change.encoding)?).context("write change")?;
        if let Some(executable) = change.executable {
            root.set_permissions(&change.path, Permissions::from_mode(mode(executable)))
                .context("set change mode")?;
        }
    }
    Ok(())
}

fn mode(executable: bool) -> u32 {
    if executable { 0o755 } else { 0o644 }
}

fn create_parents(root: &Dir, path: &str) -> io::Result<()> {
    path.rsplit_once('/').map_or(Ok(()), |(directory, _)| root.create_dir_all(directory))
}

/// Removes a file if it is there; a directory in its place is an error.
fn remove_file(root: &Dir, path: &str) -> io::Result<()> {
    match root.remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// Runs Git in a task workspace without hooks, filters, inherited configuration or global ignore rules, and answers its
/// standard output. A Git that never confirmed its end is an unknown outcome, one that ended with the context is
/// cancelled, and one that failed is an unavailable tool.
async fn git(ctx: &Ctx, directory: &Path, arguments: &[&str]) -> Result<String> {
    let settings = [
        "init.templateDir=",
        "core.hooksPath=/dev/null",
        "core.fsmonitor=false",
        "core.attributesFile=/dev/null",
        "core.excludesFile=/dev/null",
        "core.autocrlf=false",
        "commit.gpgSign=false",
        "user.name=Milo",
        "user.email=milo@localhost",
    ];
    let settings = settings.iter().flat_map(|setting| ["-c", setting]);
    let command: Vec<String> = settings.chain(arguments.iter().copied()).map(String::from).collect();
    let env = [("GIT_CONFIG_NOSYSTEM", "1"), ("GIT_CONFIG_GLOBAL", "/dev/null"), ("GIT_TERMINAL_PROMPT", "0")];
    let options = Options {
        dir: Some(directory.into()),
        timeout: GIT_TIMEOUT,
        env: env.map(|(name, value)| (name.into(), value.into())).into(),
        ..Options::default()
    };
    let result = run(ctx, GIT, &command, options).await.context("run git")?;
    if !result.terminated {
        return Err(RuntimeFailure(RuntimeError::OutcomeUnknown).into());
    }
    if result.aborted {
        return Err(RuntimeFailure(RuntimeError::Cancelled).into());
    }
    if result.code != Some(0) {
        return Err(RuntimeFailure(RuntimeError::ToolUnavailable).into());
    }
    Ok(result.stdout)
}

#[cfg(test)]
#[path = "workspace_tests.rs"]
mod workspace_tests;
