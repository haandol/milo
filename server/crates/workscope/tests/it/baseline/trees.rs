//! The one comparison of a source tree plus changes with another tree that baseline renewal, CI repair and the
//! read-back of a lost publication share.

use std::collections::HashSet;

use cruntime::{EEncoding, RuntimeSnapshot, RuntimeSnapshotFile, RuntimeSnapshotFileKind, RuntimeSnapshotFileMode};
use cstore::{EChangeEncoding, FileChange};
use workscope::baseline::{changed_paths, changes_between, same_source_file, tree_is_source_plus_changes};

use super::RECORDING;

fn file(path: &str, content: &str) -> RuntimeSnapshotFile {
    RuntimeSnapshotFile {
        path: path.into(),
        content: Some(content.into()),
        digest: format!("digest:{content}"),
        encoding: EEncoding::Utf8,
        kind: RuntimeSnapshotFileKind::Text,
        mode: None,
        reason: None,
    }
}

fn unreadable(path: &str, digest: &str) -> RuntimeSnapshotFile {
    RuntimeSnapshotFile { content: None, digest: digest.into(), ..file(path, "") }
}

fn moded(mode: RuntimeSnapshotFileMode, file: RuntimeSnapshotFile) -> RuntimeSnapshotFile {
    RuntimeSnapshotFile { mode: Some(mode), ..file }
}

fn executable(path: &str, content: &str) -> RuntimeSnapshotFile {
    moded(RuntimeSnapshotFileMode::The100755, file(path, content))
}

fn tree(files: impl Into<Vec<RuntimeSnapshotFile>>) -> RuntimeSnapshot {
    RuntimeSnapshot { sha: "sha".into(), files: files.into(), complete: true }
}

fn incomplete(tree: RuntimeSnapshot) -> RuntimeSnapshot {
    RuntimeSnapshot { complete: false, ..tree }
}

fn change(path: &str, content: Option<&str>) -> FileChange {
    FileChange {
        path: path.into(),
        content: content.map(str::to_owned),
        encoding: EChangeEncoding::Utf8,
        executable: None,
    }
}

fn differences(base: &RuntimeSnapshot, head: &RuntimeSnapshot) -> Option<Vec<FileChange>> {
    changes_between(base, head, &HashSet::new())
}

#[test]
fn a_file_without_a_mode_is_a_regular_one_everywhere() {
    let unmoded = file("a.md", "A\n");
    let regular = moded(RuntimeSnapshotFileMode::The100644, unmoded.clone());
    assert!(same_source_file(Some(&unmoded), Some(&regular)));
    assert!(!same_source_file(Some(&unmoded), Some(&executable("a.md", "A\n"))));
    let (unmoded, regular) = (tree([unmoded]), tree([regular]));
    assert_eq!(differences(&unmoded, &regular), Some(vec![]));
    assert!(tree_is_source_plus_changes(&unmoded, &[], &regular));
}

#[test]
fn a_change_without_the_executable_bit_keeps_the_sources_mode() {
    let base = tree([executable("run.sh", "old\n")]);
    let edit = [change("run.sh", Some("new\n"))];
    let written = tree([executable("run.sh", "new\n")]);
    assert!(tree_is_source_plus_changes(&base, &edit, &written));
    assert!(!tree_is_source_plus_changes(&base, &edit, &tree([file("run.sh", "new\n")])));
    let stated = FileChange { executable: Some(true), ..change("run.sh", Some("new\n")) };
    assert_eq!(differences(&base, &written), Some(vec![stated]));
}

#[test]
fn only_the_exact_tree_matches() {
    let base = tree([file("a.md", "A\n"), file("b.md", "B\n")]);
    // The last change deletes an absent file, so it changes nothing.
    let changes = [change("a.md", Some("A2\n")), change("b.md", None), change("c.md", None)];
    let edited = || file("a.md", "A2\n");
    for (name, tree, matches) in [
        ("exact", tree([edited()]), true),
        ("extra file", tree([edited(), file("x.md", "X\n")]), false),
        ("kept deleted file", tree([edited(), file("b.md", "B\n")]), false),
        ("other bytes", tree([file("a.md", "A3\n")]), false),
        ("incomplete", incomplete(tree([edited()])), false),
    ] {
        assert_eq!(tree_is_source_plus_changes(&base, &changes, &tree), matches, "{name}");
    }
}

#[test]
fn no_difference_is_stated_that_cannot_be_read() {
    let readable = || file("a.md", "A\n");
    let base = tree([readable(), unreadable("big.bin", "old")]);
    let head = tree([readable(), unreadable("big.bin", "new")]);
    assert_eq!(differences(&base, &head), None);
    assert_eq!(changes_between(&base, &head, &HashSet::from(["big.bin".into()])), Some(vec![]));
    assert_eq!(differences(&base, &tree([readable(), readable()])), None);
    assert_eq!(differences(&base, &incomplete(tree([readable()]))), None);
    let removed = tree([unreadable("big.bin", "old")]);
    assert_eq!(differences(&base, &removed), Some(vec![change("a.md", None)]));
}

#[test]
fn changed_paths_are_the_added_removed_and_changed_files_in_order() {
    let base = tree([file("b.md", "B\n"), file("a.md", "A\n"), file("gone.md", "G\n"), file("same.md", "S\n")]);
    let head =
        tree([file("same.md", "S\n"), executable("a.md", "A\n"), file("b.md", "B2\n"), file("new.md", "N\n")]);
    assert_eq!(changed_paths(&base, &head).unwrap(), ["a.md", "b.md", "gone.md", "new.md"]);
    assert_eq!(changed_paths(&base, &base), Some(vec![]));
}

#[test]
fn changed_paths_are_not_stated_for_an_unclear_tree() {
    let base = || tree([file("a.md", "A\n")]);
    assert_eq!(changed_paths(&incomplete(base()), &base()), None);
    assert_eq!(changed_paths(&base(), &tree([file("a.md", "A\n"), file("a.md", "B\n")])), None);
}

#[test]
fn paths_sort_by_code_units_and_only_regular_files_are_written() {
    let changes = |name: &str| -> Option<Vec<FileChange>> { RECORDING.answer("changesBetween", name) };
    let paths: Vec<String> =
        changes("tree/code unit order").unwrap().into_iter().map(|change| change.path).collect();
    assert_eq!(paths, ["B", "_", "a", "𝒳", "ｂ"]);
    assert_eq!(changes("tree/symlink change"), None);
    assert!(!RECORDING.answer::<bool>("treeIsSourcePlusChanges", "tree/repeated change"));
    assert!(RECORDING.answer::<bool>("changeKeepsSource", "keeps/absent deletion"));
    assert!(!RECORDING.answer::<bool>("changeKeepsSource", "keeps/symlink"));
}

#[test]
fn the_text_of_a_path_after_changes_is_decoded_leniently() {
    for (name, text) in [
        ("text/plain.md", Some("changed")),
        ("text/gone.md", None),
        ("text/new.md", Some("new ✓")),
        ("text/bom.md", Some("bom")),
        ("text/invalid.md", Some("a\u{FFFD}\u{FFFD}b")),
        ("text/loose.md", Some("hi")),
        ("text/bad.md", Some("")),
        ("text/big.bin", None),
    ] {
        assert_eq!(RECORDING.answer::<Option<String>>("resultingText", name).as_deref(), text, "{name}");
    }
}
