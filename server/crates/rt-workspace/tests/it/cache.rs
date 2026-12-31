//! One request's cached workspace across its rounds.

use std::path::{Path, PathBuf};

use cruntime::{
    Change, HookResult, HookResultHook, HookResultStatus, RuntimeError, RuntimeSnapshot,
    RuntimeWorkResultWorkspace, RuntimeWorkResultWorkspaceReason as Reason,
    RuntimeWorkResultWorkspaceState as State,
};
use ctx::Ctx;
use rt_process::RuntimeFailure;
use rt_workspace::{
    BeforeRemoval, Discarded, Round, RoundOptions, Workspace, changes_digest, close_round, discard_cache,
    open_round,
};
use tempfile::TempDir;

use crate::fixture::{exists, read, remove_change, snapshot, with_mode, write, write_change};

const MANIFEST: &str = "milo-workspace.json";
const FILES: &[(&str, &str)] = &[(".gitignore", "node_modules/\n"), ("src/app.js", "export const answer = 1\n")];

/// What the first round's accepted result changed.
fn progress() -> Vec<Change> {
    vec![
        with_mode(write_change("src/app.js", "export const answer = 2\n"), false),
        with_mode(write_change("src/new.js", "export const added = true\n"), false),
    ]
}

/// A request's session storage and the rounds that open a workspace in it.
struct Request {
    storage: TempDir,
    source: RuntimeSnapshot,
    /// The workspaces that ran before_remove.
    discarded: Vec<PathBuf>,
}

impl Request {
    fn new() -> Request {
        let storage = tempfile::tempdir().unwrap();
        std::fs::create_dir(storage.path().join("cache")).unwrap();
        Request { storage, source: snapshot(FILES, "cache-base"), discarded: Vec::new() }
    }

    fn cache(&self) -> PathBuf {
        self.storage.path().join("cache")
    }

    /// Opens a round's workspace from the changes earlier rounds left; a request's first round has none before it.
    async fn round(&mut self, changes: &[Change], continuing: bool) -> Round {
        let (cache, task) = (self.cache(), tempfile::tempdir().unwrap());
        let discarded = &mut self.discarded;
        let options = RoundOptions {
            root: task.path(),
            cache_root: Some(&cache),
            key: "request-1",
            snapshot: &self.source,
            changes,
            continuing,
            discard: Some(Box::new(move |_, workspace| {
                Box::pin(async move {
                    discarded.push(workspace);
                    Ok(())
                })
            })),
        };
        open_round(&Ctx::background(), options).await.unwrap()
    }

    async fn first(&mut self) -> Round {
        self.round(&[], false).await
    }

    /// A later round whose start point is the first round's result.
    async fn next(&mut self) -> Round {
        self.round(&progress(), true).await
    }

    /// The first round, which left its progress and a dependency the ignore rules exclude, and ended there.
    async fn finish_first(&mut self) -> PathBuf {
        let path = self.first().await.workspace.path;
        leave_progress(&path);
        self.close(&progress(), true);
        path
    }

    fn close(&self, changes: &[Change], prepared: bool) {
        close_round(&self.cache(), changes, prepared).unwrap();
    }
}

fn leave_progress(workspace: &Path) {
    write(workspace, "src/app.js", "export const answer = 2\n");
    write(workspace, "src/new.js", "export const added = true\n");
    write(workspace, "node_modules/left-pad/index.js", "module.exports = 1\n");
}

fn used(state: State, reason: Option<Reason>) -> RuntimeWorkResultWorkspace {
    RuntimeWorkResultWorkspace { reason, state }
}

fn change_of(workspace: &Workspace, path: &str) -> Option<Change> {
    workspace.changes().unwrap().into_iter().find(|change| change.path == path)
}

#[tokio::test]
async fn every_round_gets_a_new_workspace_without_session_storage() {
    let task = tempfile::tempdir().unwrap();
    let source = snapshot(FILES, "cache-base");
    let options = RoundOptions {
        root: task.path(),
        cache_root: None,
        key: "request-1",
        snapshot: &source,
        changes: &[],
        continuing: true,
        discard: None,
    };
    let round = open_round(&Ctx::background(), options).await.unwrap();
    assert!(round.created);
    assert_eq!(round.cache, used(State::Off, None));
    assert_eq!(round.workspace.path, task.path().join("workspace"));
}

#[tokio::test]
async fn a_matching_workspace_is_reused_and_its_ignored_files_stay_out_of_the_candidate() {
    let mut request = Request::new();
    let first = request.first().await;
    assert_eq!((first.created, first.cache), (true, used(State::Created, None)));
    leave_progress(&first.workspace.path);
    request.close(&progress(), true);
    let second = request.next().await;
    assert_eq!((second.created, second.cache), (false, used(State::Reused, None)));
    assert_eq!(second.workspace.path, first.workspace.path);
    assert_eq!(request.discarded, Vec::<PathBuf>::new());
    // The installed dependency stays as the cache, yet the candidate is still the start point itself.
    assert_eq!(read(&second.workspace.path, "node_modules/left-pad/index.js"), "module.exports = 1\n");
    assert_eq!(second.workspace.changes().unwrap(), progress());
    // What Codex then changes is read as it is, on top of the start point.
    write(&second.workspace.path, "src/app.js", "export const answer = 3\n");
    let changed = with_mode(write_change("src/app.js", "export const answer = 3\n"), false);
    assert_eq!(change_of(&second.workspace, "src/app.js"), Some(changed));
}

#[tokio::test]
async fn a_workspace_whose_tracked_file_differs_is_made_again_after_its_hook() {
    let mut request = Request::new();
    let path = request.finish_first().await;
    write(&path, "src/app.js", "export const answer = 666\n");
    let second = request.next().await;
    assert_eq!((second.created, second.cache), (true, used(State::Rebuilt, Some(Reason::Mismatch))));
    assert_eq!(request.discarded, [path]);
    assert_eq!(read(&second.workspace.path, "src/app.js"), "export const answer = 2\n");
    assert!(!exists(&second.workspace.path, "node_modules"));
    assert_eq!(second.workspace.changes().unwrap(), progress());
}

// A file from a round whose result was not accepted must not influence the next round's checks.
#[tokio::test]
async fn a_workspace_with_a_file_git_would_track_beyond_the_start_point_is_made_again() {
    let mut request = Request::new();
    let path = request.finish_first().await;
    write(&path, "src/unaccepted.js", "export const leaked = true\n");
    let second = request.next().await;
    assert_eq!(second.cache, used(State::Rebuilt, Some(Reason::Mismatch)));
    assert!(!exists(&second.workspace.path, "src/unaccepted.js"));
}

#[tokio::test]
async fn a_workspace_with_another_file_mode_or_a_file_the_start_point_removes_is_made_again() {
    let mut request = Request::new();
    let path = request.finish_first().await;
    let executable = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(path.join("src/app.js"), executable).unwrap();
    assert_eq!(request.next().await.cache, used(State::Rebuilt, Some(Reason::Mismatch)));
    // The rebuilt workspace is the start point again once its round ended there unchanged.
    request.close(&progress(), true);
    assert_eq!(request.next().await.cache, used(State::Reused, None));
    // A start point that removes a file the workspace has is not, even when the round ended with those changes.
    let removing = [with_mode(remove_change("src/app.js"), false), progress().remove(1)];
    request.close(&removing, true);
    assert_eq!(request.round(&removing, true).await.cache, used(State::Rebuilt, Some(Reason::Mismatch)));
}

#[tokio::test]
async fn a_round_whose_result_did_not_become_the_start_point_leaves_no_files_to_a_later_one() {
    // A self-ignoring nested .gitignore, and a path the base .gitignore already ignores.
    let left = [(Some(("src/.gitignore", "*\n")), "src/planted.test.js"), (None, "node_modules/dep/index.js")];
    for (ignore, planted) in left {
        let mut request = Request::new();
        request.finish_first().await;
        // Round 2 starts from round 1's accepted result and leaves files the control service does not accept.
        let second = request.next().await;
        assert_eq!(second.cache, used(State::Reused, None));
        if let Some((path, text)) = ignore {
            write(&second.workspace.path, path, text);
        }
        write(&second.workspace.path, planted, "module.exports = \"unaccepted\"\n");
        assert!(change_of(&second.workspace, planted).is_some());
        request.close(&second.workspace.changes().unwrap(), true);
        // Round 3 starts from round 1's result again: the workspace is made again, without the files.
        let third = request.next().await;
        assert_eq!(third.cache, used(State::Rebuilt, Some(Reason::Mismatch)));
        assert!(!exists(&third.workspace.path, planted));
        // After an accepted round the next round still reuses the workspace.
        request.close(&progress(), true);
        assert_eq!(request.next().await.cache, used(State::Reused, None));
    }
}

#[tokio::test]
async fn a_workspace_whose_preparation_failed_or_whose_round_did_not_end_is_never_reused() {
    let mut request = Request::new();
    // The round made the workspace, but its after_create hook failed.
    leave_progress(&request.first().await.workspace.path);
    request.close(&progress(), false);
    let second = request.next().await;
    assert_eq!((second.created, second.cache), (true, used(State::Rebuilt, Some(Reason::Mismatch))));
    // That round prepared it and ended; the next one reuses it, but stops without ending in it.
    leave_progress(&second.workspace.path);
    request.close(&progress(), true);
    assert_eq!(request.next().await.cache, used(State::Reused, None));
    assert_eq!(request.next().await.cache, used(State::Rebuilt, Some(Reason::Mismatch)));
}

#[tokio::test]
async fn a_workspace_of_another_base_commit_and_a_cache_the_platform_removed_are_told_apart() {
    let mut request = Request::new();
    request.first().await;
    request.source = snapshot(FILES, "cache-moved");
    assert_eq!(request.round(&[], true).await.cache, used(State::Rebuilt, Some(Reason::BaseChanged)));
    // Session storage was reset (a runtime version update or 14 days without use).
    std::fs::remove_dir_all(request.cache()).unwrap();
    std::fs::create_dir(request.cache()).unwrap();
    request.discarded.clear();
    let missing = request.round(&[], true).await;
    assert_eq!((missing.created, missing.cache), (true, used(State::Rebuilt, Some(Reason::Missing))));
    assert_eq!(request.discarded, Vec::<PathBuf>::new());
}

#[tokio::test]
async fn a_workspace_without_a_well_formed_manifest_is_never_reused() {
    let mut request = Request::new();
    let path = request.finish_first().await;
    let whole = std::fs::read_to_string(request.cache().join(MANIFEST)).unwrap();
    let broken = ["", "null", "{}", &whole.replace("true", "\"true\""), &whole.replace("\"ended\"", "\"other\"")];
    for text in broken {
        std::fs::write(request.cache().join(MANIFEST), text).unwrap();
        let round = request.next().await;
        assert_eq!((round.created, round.cache), (true, used(State::Rebuilt, Some(Reason::Missing))), "{text}");
    }
    // A rebuild that was interrupted has none at all.
    std::fs::remove_file(request.cache().join(MANIFEST)).unwrap();
    assert_eq!(request.next().await.cache, used(State::Rebuilt, Some(Reason::Missing)));
    assert_eq!(request.discarded, vec![path; 6]);
}

#[tokio::test]
async fn a_round_falls_back_to_a_workspace_outside_session_storage_that_fails() {
    let task = tempfile::tempdir().unwrap();
    write(task.path(), "not-a-directory", "x");
    let (source, blocked) = (snapshot(FILES, "cache-base"), task.path().join("not-a-directory"));
    let options = RoundOptions {
        root: task.path(),
        cache_root: Some(&blocked),
        key: "request-1",
        snapshot: &source,
        changes: &[],
        continuing: false,
        discard: None,
    };
    let round = open_round(&Ctx::background(), options).await.unwrap();
    assert_eq!((round.created, round.cache), (true, used(State::Off, Some(Reason::Unavailable))));
    assert_eq!(round.workspace.path, task.path().join("workspace"));
}

/// Something of the hook may still run in the workspace.
#[tokio::test]
async fn a_round_ends_and_keeps_the_cached_workspace_when_the_end_of_its_hook_is_unknown() {
    let mut request = Request::new();
    let path = request.finish_first().await;
    let (cache, task) = (request.cache(), tempfile::tempdir().unwrap());
    let options = RoundOptions {
        root: task.path(),
        cache_root: Some(&cache),
        key: "request-1",
        snapshot: &request.source,
        changes: &[],
        continuing: true,
        discard: Some(Box::new(|_, _| {
            Box::pin(async { Err(RuntimeFailure(RuntimeError::OutcomeUnknown).into()) })
        })),
    };
    let round = open_round(&Ctx::background(), options).await;
    assert_eq!(round.err().and_then(|error| RuntimeFailure::code_of(&error)), Some(RuntimeError::OutcomeUnknown));
    assert!(path.exists() && !task.path().join("workspace").exists());
    // No later round reuses it: the next one runs the hook again and makes it anew.
    assert!(!exists(&cache, MANIFEST));
    assert_eq!(request.round(&[], true).await.cache, used(State::Rebuilt, Some(Reason::Missing)));
    assert_eq!(request.discarded, [path]);
}

fn passed() -> HookResult {
    HookResult { duration_ms: 1, ..HookResult::new(HookResultHook::BeforeRemove, HookResultStatus::Passed) }
}

#[tokio::test]
async fn an_ended_requests_workspace_is_removed_after_its_hook_so_no_later_round_reuses_it() {
    let mut request = Request::new();
    let path = request.finish_first().await;
    let mut hooked = Vec::new();
    let seen = &mut hooked;
    let hook: BeforeRemoval<HookResult> = Box::new(|_, workspace| {
        Box::pin(async move {
            // The hook still sees the workspace as the request left it.
            assert!(read(&workspace, "src/new.js").contains("added"));
            seen.push(workspace);
            Ok(passed())
        })
    });
    let result = discard_cache(&Ctx::background(), Some(&request.cache()), Some(hook)).await.unwrap();
    assert_eq!(result, Discarded { discarded: true, hook: Some(passed()) });
    assert_eq!(hooked, std::slice::from_ref(&path));
    assert!(!path.exists() && !exists(&request.cache(), MANIFEST));
    // Even the same request would start again from a new workspace.
    assert_eq!(request.round(&[], true).await.cache, used(State::Rebuilt, Some(Reason::Missing)));
}

#[tokio::test]
async fn a_workspace_is_removed_even_when_its_hook_fails_and_nothing_without_a_cache() {
    let mut request = Request::new();
    let path = request.first().await.workspace.path;
    let hook: BeforeRemoval<HookResult> =
        Box::new(|_, _| Box::pin(async { Err(base::Error::msg("the hook could not run")) }));
    let result = discard_cache(&Ctx::background(), Some(&request.cache()), Some(hook)).await.unwrap();
    let failed = HookResult::new(HookResultHook::BeforeRemove, HookResultStatus::Failed);
    assert_eq!(result, Discarded { discarded: true, hook: Some(failed) });
    assert!(!path.exists());
    for cache in [Some(request.cache()), None] {
        assert_eq!(discard_cache(&Ctx::background(), cache.as_deref(), None).await.unwrap(), Discarded::default());
    }
}

/// Something of the hook may still run in the workspace.
#[tokio::test]
async fn an_ended_requests_workspace_stays_when_the_end_of_its_hook_is_unknown() {
    let mut request = Request::new();
    let path = request.finish_first().await;
    let hook: BeforeRemoval<HookResult> =
        Box::new(|_, _| Box::pin(async { Err(RuntimeFailure(RuntimeError::OutcomeUnknown).into()) }));
    let result = discard_cache(&Ctx::background(), Some(&request.cache()), Some(hook)).await;
    assert_eq!(result.err().and_then(|error| RuntimeFailure::code_of(&error)), Some(RuntimeError::OutcomeUnknown));
    assert!(path.exists() && !exists(&request.cache(), MANIFEST));
}

// The digest recorded for these changes: paths sort by UTF-16 code units and strings are quoted as `JSON.stringify`
// quotes them.
#[test]
fn changes_have_the_recorded_digest_whatever_their_order() {
    let mut changes = [
        with_mode(write_change("z\u{FFFD}.txt", "a b\"\\\n\u{1}<&>"), true),
        Change {
            encoding: cruntime::EEncoding::Base64,
            ..with_mode(write_change("z\u{1F600}.txt", "AAE="), false)
        },
        remove_change("a/b"),
    ];
    let want = "dedf88a0b1566b89072824e5cff2379c2ac313c37fe3df776da74f6d998ce8e2";
    assert_eq!(changes_digest(&changes).unwrap(), want);
    changes.rotate_right(1);
    assert_eq!(changes_digest(&changes).unwrap(), want);
}
