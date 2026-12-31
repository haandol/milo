//! Materializing a start point and reading back what a round changed.

use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;

use cruntime::{
    Change, EEncoding, INPUT_MAX_BYTES, RuntimeError, RuntimeSnapshot, RuntimeSnapshotFile, RuntimeSnapshotFileKind,
};
use ctx::Ctx;
use rt_workspace::{
    CHANGE_CONTENT_MAX, File, Tree, Workspace, in_walk_order, materialize, prepare, read_tree, unchanged_source,
};
use tempfile::tempdir;

use crate::fixture::{
    assert_refused, digest, exists, read, remove_change, snapshot, text_file, with_mode, write, write_change,
};

async fn prepared(root: &Path, snapshot: &RuntimeSnapshot, changes: &[Change]) -> Workspace {
    prepare(&Ctx::background(), root, snapshot, changes).await.unwrap()
}

fn refuse(snapshot: &RuntimeSnapshot, changes: &[Change]) {
    let root = tempdir().unwrap();
    assert_refused(materialize(&Ctx::background(), root.path(), snapshot, changes), RuntimeError::InvalidInput);
    assert!(!exists(root.path(), "workspace"), "a refused start point was written");
}

#[tokio::test]
async fn the_complete_candidate_is_prepared_on_the_frozen_source() {
    let root = tempdir().unwrap();
    let source = snapshot(&[("a.txt", "original A\n"), ("b.txt", "original B\n")], "base");
    let workspace = prepared(root.path(), &source, &[write_change("b.txt", "second task B\n")]).await;
    assert_eq!(workspace.path, root.path().join("workspace"));
    assert_eq!(read(&workspace.path, "a.txt"), "original A\n");
    assert_eq!(read(&workspace.path, "b.txt"), "second task B\n");
    // What the task finds is a repository whose one commit is the source.
    let git = std::process::Command::new("/usr/bin/git")
        .arg("-C")
        .arg(&workspace.path)
        .args(["show", "HEAD:b.txt"])
        .output();
    assert_eq!(git.unwrap().stdout, b"original B\n");
}

#[tokio::test]
async fn links_a_round_leaves_are_refused() {
    let root = tempdir().unwrap();
    let workspace = prepared(root.path(), &snapshot(&[("answer.txt", "before")], "revision"), &[]).await;
    symlink("/etc/passwd", workspace.path.join("outside")).unwrap();
    assert_refused(workspace.changes(), RuntimeError::InvalidInput);
    std::fs::remove_file(workspace.path.join("outside")).unwrap();
    assert_eq!(workspace.changes().unwrap(), []);
    std::fs::hard_link(workspace.path.join("answer.txt"), workspace.path.join("again.txt")).unwrap();
    assert_refused(workspace.changes(), RuntimeError::InvalidInput);
}

#[test]
fn a_directory_link_never_leads_a_walk_out_of_the_workspace() {
    let (root, outside) = (tempdir().unwrap(), tempdir().unwrap());
    write(outside.path(), "secret.txt", "secret");
    symlink(outside.path(), root.path().join("linked")).unwrap();
    assert_refused(read_tree(root.path()), RuntimeError::InvalidInput);
}

#[test]
fn a_start_point_that_is_not_the_contracts_is_refused_before_anything_is_written() {
    let source = snapshot(&[("answer.txt", "before")], "revision");
    let long = "p".repeat(2_001);
    let paths = [
        "",
        "/etc/passwd",
        "../outside",
        "a/../b",
        "./a",
        "a//b",
        "a/",
        "a\\b",
        "a\nb",
        ".git/config",
        "a/.GIT/config",
        ".g\u{130}t/config",
        &long,
    ];
    for path in paths {
        refuse(&snapshot(&[(path, "x")], "planted"), &[]);
        refuse(&source, &[write_change(path, "x")]);
        refuse(&source, &[remove_change(path)]);
    }
    // A file or a change named twice, a digest that is not the content's, base64 that is not canonical, too much text.
    refuse(&snapshot(&[("a", "x"), ("a", "x")], "twice"), &[]);
    refuse(&source, &[write_change("a", "x"), remove_change("a")]);
    let forged = RuntimeSnapshotFile { digest: digest("after"), ..text_file("a", "before") };
    refuse(&RuntimeSnapshot { files: vec![forged], ..source.clone() }, &[]);
    for content in ["AAE", "AAF=", "AA E=", "AAE=\n"] {
        refuse(&source, &[Change { encoding: EEncoding::Base64, ..write_change("a", content) }]);
    }
    refuse(&source, &[write_change("a", &"x".repeat(CHANGE_CONTENT_MAX + 1))]);
}

#[test]
fn an_ended_context_stops_the_materialization() {
    let root = tempdir().unwrap();
    let (ctx, cancel) = Ctx::background().with_cancel();
    cancel.cancel();
    let result = materialize(&ctx, root.path(), &snapshot(&[("a", "x")], "base"), &[]);
    assert_refused(result, RuntimeError::Cancelled);
}

// A binary the snapshot limit left out is never written to the workspace and never becomes a change: a round that leaves
// it alone has no change for it, so the published commit keeps the base's file, and a round or a carried change that
// names its path is refused.
#[tokio::test]
async fn a_snapshot_file_without_content_never_becomes_a_change() {
    let root = tempdir().unwrap();
    let mut source = snapshot(&[("src/app.ts", "export const app = 1\n")], "images");
    source.files.push(RuntimeSnapshotFile {
        path: "site-images/hero.png".into(),
        digest: digest("hero image bytes"),
        reason: Some("스냅샷 전체 분석 한도를 초과합니다.".into()),
        ..RuntimeSnapshotFile::new(EEncoding::Base64, RuntimeSnapshotFileKind::Binary)
    });
    let workspace = prepared(root.path(), &source, &[]).await;
    assert!(!exists(&workspace.path, "site-images/hero.png"));
    write(&workspace.path, "src/app.ts", "export const app = 2\n");
    let changed = with_mode(write_change("src/app.ts", "export const app = 2\n"), false);
    assert_eq!(workspace.changes().unwrap(), [changed]);
    write(&workspace.path, "site-images/hero.png", "a guessed image");
    assert_refused(workspace.changes(), RuntimeError::InvalidInput);
    refuse(&source, &[remove_change("site-images/hero.png")]);
}

#[tokio::test]
async fn a_round_answers_its_changes_in_path_order_with_modes_and_encodings() {
    let root = tempdir().unwrap();
    let source = snapshot(&[("gone.txt", "gone"), ("kept.txt", "kept"), ("mode.sh", "run")], "base");
    let workspace = prepared(root.path(), &source, &[]).await;
    std::fs::remove_file(workspace.path.join("gone.txt")).unwrap();
    std::fs::set_permissions(workspace.path.join("mode.sh"), PermissionsExt::from_mode(0o755)).unwrap();
    // A name outside the basic plane sorts before U+FFFD by UTF-16 code units, and after it by bytes.
    write(&workspace.path, "z\u{FFFD}", "text");
    write(&workspace.path, "z\u{1F600}", "a\0b");
    std::fs::write(workspace.path.join("broken"), b"\xff").unwrap();
    let base64 = |path: &str, content: &str| Change { encoding: EEncoding::Base64, ..write_change(path, content) };
    let want = [
        with_mode(base64("broken", "/w=="), false),
        remove_change("gone.txt"),
        with_mode(write_change("mode.sh", "run"), true),
        with_mode(base64("z\u{1F600}", "YQBi"), false),
        with_mode(write_change("z\u{FFFD}", "text"), false),
    ];
    let (changes, tree) = workspace.changes_and_tree().unwrap();
    assert_eq!(changes, want);
    assert_eq!(tree, read_tree(&workspace.path).unwrap());
    // The answered changes make the same tree again.
    let again = tempdir().unwrap();
    let copy = materialize(&Ctx::background(), again.path(), &source, &changes).unwrap();
    assert_eq!(read_tree(&copy).unwrap(), tree);
    // A changed file past the contract's bound is refused.
    write(&workspace.path, "large.txt", &"x".repeat(CHANGE_CONTENT_MAX + 1));
    assert_refused(workspace.changes(), RuntimeError::InvalidInput);
}

// A probe's copy holds the working tree `prepare` would hold, without the repository metadata.
#[tokio::test]
async fn the_prepared_tree_is_materialized_without_the_repository() {
    let source =
        snapshot(&[("a.txt", "original A\n"), ("b.txt", "original B\n"), ("dir/c.txt", "original C\n")], "base");
    let changes = [
        with_mode(write_change("b.txt", "candidate B\n"), true),
        remove_change("dir/c.txt"),
        write_change("new/d.txt", "candidate D\n"),
    ];
    let (with, without) = (tempdir().unwrap(), tempdir().unwrap());
    let workspace = prepared(with.path(), &source, &changes).await;
    let copy = materialize(&Ctx::background(), without.path(), &source, &changes).unwrap();
    assert!(!exists(&copy, ".git"));
    let tree = read_tree(&copy).unwrap();
    assert_eq!(tree, read_tree(&workspace.path).unwrap());
    let paths: Vec<&String> = tree.keys().collect();
    assert_eq!(paths, ["a.txt", "b.txt", "new/d.txt"]);
    assert!(tree["b.txt"].executable && !tree["a.txt"].executable);
}

// What a workspace hook or a trusted check did stays out of the candidate; what Codex does afterwards is read as it is.
#[tokio::test]
async fn what_changed_before_a_rebase_stays_out_of_the_candidate() {
    let root = tempdir().unwrap();
    let source = snapshot(&[("app.js", "1"), ("lock", "old"), ("dropped", "x")], "base");
    let mut workspace = prepared(root.path(), &source, &[]).await;
    let view = workspace.tree().unwrap();
    // A hook installs a dependency with links, rewrites one file and removes another.
    write(&workspace.path, "node_modules/dep/index.js", "module.exports = 1");
    symlink("dep/index.js", workspace.path.join("node_modules/link")).unwrap();
    write(&workspace.path, "lock", "new");
    std::fs::remove_file(workspace.path.join("dropped")).unwrap();
    workspace.rebase(view.clone()).unwrap();
    assert_eq!(workspace.tree().unwrap(), view);
    assert_eq!(workspace.changes().unwrap(), []);
    write(&workspace.path, "app.js", "2");
    write(&workspace.path, "lock", "newer");
    let want = [with_mode(write_change("app.js", "2"), false), with_mode(write_change("lock", "newer"), false)];
    assert_eq!(workspace.changes().unwrap(), want);
    // A link that was there may stay; a new one is refused.
    symlink("dep", workspace.path.join("node_modules/another")).unwrap();
    assert_refused(workspace.changes(), RuntimeError::InvalidInput);
}

/// A workspace in which a hook rewrote one file and removed another before Codex changed a third, and its tree.
async fn hooked(root: &Path) -> (Workspace, Tree) {
    let source = snapshot(&[("src/app.js", "1"), ("lock", "old"), ("dropped", "x"), ("kept", "y")], "base");
    let mut workspace = prepared(root, &source, &[]).await;
    let view = workspace.tree().unwrap();
    write(&workspace.path, "lock", "new");
    std::fs::remove_file(workspace.path.join("dropped")).unwrap();
    workspace.rebase(view).unwrap();
    write(&workspace.path, "src/app.js", "2");
    let tree = workspace.tree().unwrap();
    (workspace, tree)
}

// A production build may leave links and bundles that no candidate can hold. They are not the round's change, so they
// neither end the round nor enter what it answers.
#[tokio::test]
async fn a_check_may_add_what_a_candidate_cannot_hold() {
    let root = tempdir().unwrap();
    let (mut workspace, tree) = hooked(root.path()).await;
    assert!(workspace.keeps(&tree).unwrap());
    write(&workspace.path, ".output/server/index.js", "built");
    symlink("server", workspace.path.join(".output/linked")).unwrap();
    symlink("/etc/hosts", workspace.path.join(".output/outside")).unwrap();
    let bundle = std::fs::File::create(workspace.path.join(".output/bundle")).unwrap();
    bundle.set_len(INPUT_MAX_BYTES as u64 + 1).unwrap();
    assert_refused(workspace.tree(), RuntimeError::InvalidInput);

    assert!(workspace.keeps(&tree).unwrap());
    workspace.rebase(tree.clone()).unwrap();
    assert_eq!(workspace.tree().unwrap(), tree);
    assert_eq!(workspace.changes().unwrap(), [with_mode(write_change("src/app.js", "2"), false)]);
}

#[tokio::test]
async fn a_check_may_not_touch_a_file_of_the_source() {
    let touches: [fn(&Path); 8] = [
        |path| write(path, "src/app.js", "3"),
        |path| write(path, "src/app.js", "2 and more"),
        |path| std::fs::set_permissions(path.join("src/app.js"), PermissionsExt::from_mode(0o755)).unwrap(),
        |path| std::fs::remove_file(path.join("kept")).unwrap(),
        |path| write(path, "lock", "newer"),
        // The hook had removed this one.
        |path| write(path, "dropped", "again"),
        // The bytes can still be read through these, but the source is no longer there.
        |path| {
            std::fs::rename(path.join("kept"), path.join("moved")).unwrap();
            symlink("moved", path.join("kept")).unwrap();
        },
        |path| {
            std::fs::rename(path.join("src"), path.join("moved")).unwrap();
            symlink("moved", path.join("src")).unwrap();
        },
    ];
    for (number, touch) in touches.into_iter().enumerate() {
        let root = tempdir().unwrap();
        let (workspace, tree) = hooked(root.path()).await;
        touch(&workspace.path);
        assert!(!workspace.keeps(&tree).unwrap(), "touch {number}");
    }
}

#[test]
fn trees_are_listed_as_a_sorted_walk_reads_them() {
    let paths = ["b", "a.txt", "a/z", "a/b/c", "a-1", "a/b.txt", "\u{FFFD}", "\u{1F600}"];
    let tree: Tree = paths.iter().map(|path| (path.to_string(), File::default())).collect();
    let listed: Vec<&str> = in_walk_order(&tree).into_iter().map(|(path, _)| path).collect();
    assert_eq!(listed, ["a/b/c", "a/b.txt", "a/z", "a-1", "a.txt", "b", "\u{1F600}", "\u{FFFD}"]);
}

#[test]
fn added_files_leave_the_source_unchanged_and_rewritten_removed_or_remoded_ones_do_not() {
    let file = |text: &'static str, executable: bool| File { bytes: text.as_bytes().into(), executable };
    let before = Tree::from([("a".to_owned(), file("1", false)), ("b".to_owned(), file("2", false))]);
    let with = |path: &str, file: File| {
        let mut after = before.clone();
        after.insert(path.into(), file);
        after
    };
    assert!(unchanged_source(&before, &with("built.js", file("out", false))));
    assert!(!unchanged_source(&before, &with("a", file("3", false))));
    assert!(!unchanged_source(&before, &with("a", file("1", true))));
    assert!(!unchanged_source(&before, &Tree::from([("a".to_owned(), file("1", false))])));
}
