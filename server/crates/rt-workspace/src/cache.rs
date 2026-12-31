//! One request's workspace in session storage, reused across that request's rounds.

use std::io;
use std::path::{Path, PathBuf};

use base::{Result, ResultExt};
use cruntime::{
    Change, HookResult, HookResultHook, HookResultStatus, RuntimeError, RuntimeSnapshot,
    RuntimeWorkResultWorkspace, RuntimeWorkResultWorkspaceReason as Reason,
    RuntimeWorkResultWorkspaceState as State,
};
use ctx::Ctx;
use futures::future::BoxFuture;
use js::compare_utf16;
use jsjson::Value;
use rt_process::RuntimeFailure;
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::workspace::{Workspace, prepare, reuse};

/// The file in session storage that names the request and base commit the cached workspace was made for.
const MANIFEST: &str = "milo-workspace.json";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    key: String,
    source_sha: String,
    /// The workspace passed its preparation: after_create succeeded, or the profile has none.
    prepared: bool,
    /// The digest of the changes the workspace held when its last round ended; None while a round runs in it.
    ended: Option<String>,
}

/// One value for a set of file changes, whatever their order: what a workspace held at a round's end.
pub fn changes_digest(changes: &[Change]) -> Result<String> {
    let mut sorted: Vec<&Change> = changes.iter().collect();
    sorted.sort_by(|a, b| compare_utf16(&a.path, &b.path));
    let rows = sorted.into_iter().map(|change| {
        Value::from([
            Value::from(&change.path),
            change.encoding.as_str().into(),
            Value::or_null(change.content.as_ref()),
            (change.executable == Some(true)).into(),
        ])
    });
    Ok(hex::encode(Sha256::digest(jsjson::stringify(&rows.collect())?)))
}

/// What runs on a cached workspace before it is removed, given its path: the profile's before_remove hook.
pub type BeforeRemoval<'a, T> = Box<dyn FnOnce(Ctx, PathBuf) -> BoxFuture<'a, Result<T>> + Send + 'a>;

/// What a modifying round opens its workspace with.
pub struct RoundOptions<'a> {
    /// The task root, where a workspace outside session storage is made.
    pub root: &'a Path,
    /// Session storage; None when the runtime has none.
    pub cache_root: Option<&'a Path>,
    /// Names the request the cache belongs to.
    pub key: &'a str,
    /// The round's fixed start point, with `changes`.
    pub snapshot: &'a RuntimeSnapshot,
    pub changes: &'a [Change],
    /// An earlier round of the same request ran, so a missing cache means the platform removed it.
    pub continuing: bool,
    /// Runs on a cached workspace before it is removed for a rebuild. A failure of the runtime, such as a hook whose end is
    /// unknown, ends the round and leaves the workspace; after any other the round goes on outside session storage.
    pub discard: Option<BeforeRemoval<'a, ()>>,
}

/// The workspace a modifying round got, and how it got it.
pub struct Round {
    pub workspace: Workspace,
    /// The workspace was made for this round rather than reused.
    pub created: bool,
    pub cache: RuntimeWorkResultWorkspace,
}

impl Round {
    fn new(workspace: Workspace, state: State, reason: Option<Reason>) -> Round {
        Round { workspace, created: true, cache: RuntimeWorkResultWorkspace { reason, state } }
    }
}

/// Gives one modifying round its workspace. Without session storage it is new in the task root. With it, the rounds of
/// one request keep a single workspace there as a cache: a round reuses it only when it is exactly the fixed start
/// point, and otherwise removes it (after `discard`) and makes it again from that start point. A manifest names the
/// request and base commit it was made for; it is removed before a rebuild, so an interrupted rebuild is never reused.
/// The cache is reused only after a round ended in it ([`close_round`]) with its preparation passed and with exactly the
/// changes the new start point holds: a round whose result did not become the start point, or that did not end, may have
/// left files the comparison of tracked files cannot see. Session storage that fails while the workspace is made leaves
/// the round on a new workspace outside it; a runtime failure (an invalid start point, Git, cancellation) is returned.
pub async fn open_round(ctx: &Ctx, options: RoundOptions<'_>) -> Result<Round> {
    let RoundOptions { root, cache_root, key, snapshot, changes, continuing, discard } = options;
    let Some(cache_root) = cache_root else {
        return Ok(Round::new(prepare(ctx, root, snapshot, changes).await?, State::Off, None));
    };
    let cache = Cache::new(cache_root);
    let exists = cache.path.is_dir();
    let current = cache.manifest().filter(|current| exists && current.key == key);
    let reason = match current {
        Some(current) if current.source_sha == snapshot.sha => {
            if current.prepared
                && current.ended == Some(changes_digest(changes)?)
                && let Some(workspace) = reuse(ctx, &cache.path, snapshot, changes).await?
            {
                // Until this round ends in it, the workspace may hold anything this round writes.
                cache.record(&Manifest { ended: None, ..current })?;
                let cache = RuntimeWorkResultWorkspace { reason: None, state: State::Reused };
                return Ok(Round { workspace, created: false, cache });
            }
            Some(Reason::Mismatch)
        }
        Some(_) => Some(Reason::BaseChanged),
        None if continuing => Some(Reason::Missing),
        None => None,
    };
    let made = Manifest { key: key.into(), source_sha: snapshot.sha.clone(), prepared: false, ended: None };
    match cache.rebuild(ctx, &made, snapshot, changes, discard).await {
        Ok(workspace) => {
            let state = if reason.is_some() { State::Rebuilt } else { State::Created };
            Ok(Round::new(workspace, state, reason))
        }
        Err(error) if RuntimeFailure::code_of(&error).is_some() => Err(error),
        Err(_) => {
            let _ = remove_all(&cache.path);
            let workspace = prepare(ctx, root, snapshot, changes).await?;
            Ok(Round::new(workspace, State::Off, Some(Reason::Unavailable)))
        }
    }
}

/// Records that a round ended in the cached workspace holding `changes`, and whether the workspace passed its
/// preparation. A later round reuses the workspace only on that record. Without a manifest nothing is recorded.
pub fn close_round(cache_root: &Path, changes: &[Change], prepared: bool) -> Result<()> {
    let cache = Cache::new(cache_root);
    let Some(current) = cache.manifest() else { return Ok(()) };
    let ended = Some(changes_digest(changes)?);
    cache.record(&Manifest { prepared: current.prepared || prepared, ended, ..current })
}

/// What removing a request's cached workspace did.
#[derive(Debug, Default, PartialEq)]
pub struct Discarded {
    /// A cached workspace was removed.
    pub discarded: bool,
    /// The before_remove hook's result; None when none ran.
    pub hook: Option<HookResult>,
}

/// Removes a request's cached workspace once the request ended, after `before_remove` (the adopted profile's hook) ran
/// on it; a hook that could not run counts as failed. When the end of the hook is unknown (`outcome_unknown`), something
/// may still run in the workspace and it stays. The manifest goes first, so no later round can reuse a workspace whose
/// removal did not finish. Without session storage, or without a cached workspace, nothing is removed.
pub async fn discard_cache(
    ctx: &Ctx,
    cache_root: Option<&Path>,
    before_remove: Option<BeforeRemoval<'_, HookResult>>,
) -> Result<Discarded> {
    let Some(cache_root) = cache_root else { return Ok(Discarded::default()) };
    let cache = Cache::new(cache_root);
    cache.forget()?;
    if !cache.path.is_dir() {
        return Ok(Discarded::default());
    }
    let hook = match before_remove {
        None => None,
        Some(run) => Some(match run(ctx.clone(), cache.path.clone()).await {
            Err(error) if RuntimeFailure::code_of(&error) == Some(RuntimeError::OutcomeUnknown) => {
                return Err(error);
            }
            ran => ran.unwrap_or_else(|_| HookResult::new(HookResultHook::BeforeRemove, HookResultStatus::Failed)),
        }),
    };
    remove_all(&cache.path).context("remove cached workspace")?;
    Ok(Discarded { discarded: true, hook })
}

/// A request's workspace in session storage and its manifest.
struct Cache<'a> {
    root: &'a Path,
    path: PathBuf,
    manifest: PathBuf,
}

impl Cache<'_> {
    fn new(root: &Path) -> Cache<'_> {
        Cache { root, path: root.join("workspace"), manifest: root.join(MANIFEST) }
    }

    /// Removes the manifest and any cached workspace, makes the workspace again in session storage, and records the
    /// manifest for it: no round ended in it yet.
    async fn rebuild(
        &self,
        ctx: &Ctx,
        made: &Manifest,
        snapshot: &RuntimeSnapshot,
        changes: &[Change],
        discard: Option<BeforeRemoval<'_, ()>>,
    ) -> Result<Workspace> {
        self.forget()?;
        if self.path.is_dir() {
            if let Some(discard) = discard {
                discard(ctx.clone(), self.path.clone()).await.context("discard")?;
            }
            remove_all(&self.path).context("remove cached workspace")?;
        }
        let workspace = prepare(ctx, self.root, snapshot, changes).await?;
        self.record(made)?;
        Ok(workspace)
    }

    /// The manifest; a missing, unreadable or malformed one means there is no reusable workspace.
    fn manifest(&self) -> Option<Manifest> {
        let value = jsjson::parse_bytes(&std::fs::read(&self.manifest).ok()?).ok()?;
        let fields = value.as_object()?;
        let ended = fields.get("ended")?;
        Some(Manifest {
            key: fields.string("key")?.well_formed().into(),
            source_sha: fields.string("sourceSha")?.well_formed().into(),
            prepared: fields.bool("prepared")?,
            ended: if ended.is_null() { None } else { Some(ended.as_js()?.well_formed().into()) },
        })
    }

    fn record(&self, manifest: &Manifest) -> Result<()> {
        std::fs::write(&self.manifest, jsjson::encode(manifest)?).context("write workspace manifest")
    }

    fn forget(&self) -> Result<()> {
        match std::fs::remove_file(&self.manifest) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                Err(error).context("remove workspace manifest")
            }
            _ => Ok(()),
        }
    }
}

/// Removes what is at the path, if anything, without following a symbolic link.
fn remove_all(path: &Path) -> io::Result<()> {
    let removed = match path.symlink_metadata() {
        Ok(metadata) if metadata.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(error) => Err(error),
    };
    match removed {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}
