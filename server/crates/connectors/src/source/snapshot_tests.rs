use std::collections::HashSet;

use cruntime::{
    EEncoding, INPUT_MAX_BYTES, Kind, RuntimeInput, RuntimeNStatus, RuntimeReviewEvidenceSessionProfileStage,
    RuntimeSnapshot, RuntimeSnapshotFile, RuntimeSnapshotFileKind, RuntimeSnapshotFileMode, RuntimeWorkInput,
    RuntimeWorkInputProject, RuntimeWorkInputProjectStatus, RuntimeWorkInputRun,
};
use cstore::{EChangeEncoding, FileChange};
use domain::{Code, SnapshotTooLarge, code_of};
use sha2::{Digest, Sha256};
use workscope::baseline::{changes_between, tree_is_source_plus_changes};

use super::snapshot::fit_within;
use super::*;

fn text_file(path: &str, size: usize) -> RuntimeSnapshotFile {
    snapshot_file(path, &vec![b't'; size], false)
}

/// A binary file of `size` bytes whose content differs by path.
fn binary_file(path: &str, size: usize) -> RuntimeSnapshotFile {
    let mut content: Vec<u8> = [0, 1].into_iter().cycle().take(size).collect();
    content[..path.len()].copy_from_slice(path.as_bytes());
    snapshot_file(path, &content, false)
}

fn snapshot(sha: char, files: &[RuntimeSnapshotFile]) -> RuntimeSnapshot {
    RuntimeSnapshot { sha: sha.to_string().repeat(64), complete: true, files: files.to_vec() }
}

/// How many bytes the snapshot of the files takes as JSON, as a work input writes it.
fn encoded(files: &[RuntimeSnapshotFile]) -> usize {
    serde_json::to_string(&snapshot('a', files)).unwrap().len()
}

fn omitted_paths(files: &[RuntimeSnapshotFile]) -> Vec<&str> {
    let is_omitted = |file: &&RuntimeSnapshotFile| {
        file.content.is_none() && file.reason.as_deref() == Some(SNAPSHOT_TOO_LARGE_REASON)
    };
    let mut paths: Vec<&str> = files.iter().filter(is_omitted).map(|file| file.path.as_str()).collect();
    paths.sort();
    paths
}

fn by_path<'a>(files: &'a [RuntimeSnapshotFile], path: &str) -> &'a RuntimeSnapshotFile {
    files.iter().find(|file| file.path == path).unwrap()
}

#[test]
fn a_snapshot_within_the_limit_keeps_every_content() {
    let mut files = vec![text_file("a.txt", 100), binary_file("logo.png", 3000)];
    let before = files.clone();
    fit_within(&mut files, 10_000).unwrap();
    assert_eq!(files, before);
}

#[test]
fn leaves_out_binary_content_largest_first_only_until_the_snapshot_fits() {
    const LIMIT: usize = 30_000;
    let original = vec![
        text_file("src/a.ts", 4_000),
        binary_file("img/small.png", 3_000),
        text_file("src/b.ts", 4_000),
        binary_file("img/large.png", 9_000),
        binary_file("img/medium.png", 6_000),
        binary_file("img/big.png", 8_000),
    ];
    let mut files = original.clone();
    fit_within(&mut files, LIMIT).unwrap();
    // Leaving out the two largest is the least that fits: the third largest stays.
    assert_eq!(omitted_paths(&files), ["img/big.png", "img/large.png"]);
    assert!(encoded(&files) <= LIMIT);
    let mut restored = files.clone();
    *restored.iter_mut().find(|file| file.path == "img/big.png").unwrap() =
        by_path(&original, "img/big.png").clone();
    assert!(encoded(&restored) > LIMIT, "keeping the smaller left out one fits too");
    for path in ["src/a.ts", "src/b.ts", "img/small.png", "img/medium.png"] {
        assert_eq!(by_path(&files, path), by_path(&original, path));
    }
    let paths = |files: &[RuntimeSnapshotFile]| files.iter().map(|file| file.path.clone()).collect::<Vec<_>>();
    assert_eq!(paths(&files), paths(&original));
}

#[test]
fn a_left_out_binary_keeps_its_identity_and_compares_unchanged() {
    let content = [0, 7, 9].repeat(4_000);
    let kept = [text_file("README.md", 10), snapshot_file("bin/tool", &content, true)];
    let mut files = kept.to_vec();
    fit_within(&mut files, 1_000).unwrap();
    let expected = RuntimeSnapshotFile {
        path: "bin/tool".into(),
        content: None,
        digest: hex::encode(Sha256::digest(&content)),
        encoding: EEncoding::Base64,
        kind: RuntimeSnapshotFileKind::Binary,
        mode: Some(RuntimeSnapshotFileMode::The100755),
        reason: Some(SNAPSHOT_TOO_LARGE_REASON.into()),
    };
    assert_eq!(files[1], expected);

    // The same file compares as unchanged whether a snapshot kept its content or left it out, either way.
    let (before, after) = (snapshot('1', &kept), snapshot('2', &files));
    for (base, head) in [(&before, &after), (&after, &before)] {
        assert_eq!(changes_between(base, head, &HashSet::new()), Some(Vec::new()));
    }
    // A tree published from a snapshot that left the file out is that snapshot plus the candidate's changes.
    let change = FileChange {
        path: "README.md".into(),
        content: Some("changed\n".into()),
        encoding: EChangeEncoding::Utf8,
        executable: None,
    };
    let published = [snapshot_file("README.md", b"changed\n", false), kept[1].clone()];
    assert!(tree_is_source_plus_changes(&after, &[change], &snapshot('3', &published)));
}

#[test]
fn binaries_of_equal_size_are_left_out_in_path_order_whatever_the_listing_order() {
    let listed = [
        text_file("z.txt", 1_000),
        binary_file("b/second.bin", 5_000),
        binary_file("a/first.bin", 5_000),
        binary_file("c/third.bin", 5_000),
        binary_file("d/small.bin", 1_000),
    ];
    let fitted = [[0, 1, 2, 3, 4], [4, 3, 2, 1, 0], [2, 0, 4, 1, 3], [3, 1, 0, 4, 2]].map(|order| {
        let mut files: Vec<RuntimeSnapshotFile> = order.iter().map(|at| listed[*at].clone()).collect();
        fit_within(&mut files, 16_000).unwrap();
        assert_eq!(omitted_paths(&files), ["a/first.bin", "b/second.bin"], "{order:?}");
        files.sort_by(|a, b| a.path.cmp(&b.path));
        files
    });
    assert!(fitted.iter().all(|files| *files == fitted[0]));
}

#[test]
fn text_past_the_limit_refuses_the_snapshot_without_changing_it() {
    let mut files = vec![text_file("a.txt", 6_000), text_file("b.txt", 6_000), binary_file("c.png", 9_000)];
    let before = files.clone();
    assert_eq!(fit_within(&mut files, 10_000), Err(SnapshotTooLarge));
    assert_eq!(code_of(&SnapshotTooLarge.into()), Code::InvalidInput);
    assert_eq!(files, before);
}

#[test]
fn the_snapshot_limit_is_forty_eight_mebibytes_of_encoded_json() {
    const MIB: usize = 1024 * 1024;
    assert_eq!(SNAPSHOT_MAX_BYTES, 48 * MIB);
    let mut files = vec![text_file("docs/all.txt", 40 * MIB)];
    files.extend((0..6).map(|i| binary_file(&format!("img/{i}.png"), 2 * MIB - i * 1024)));
    fit_snapshot(&mut files).unwrap();
    assert!(encoded(&files) <= SNAPSHOT_MAX_BYTES);
    assert_eq!(omitted_paths(&files), ["img/0.png", "img/1.png", "img/2.png"]);
    assert!(by_path(&files, "docs/all.txt").content.is_some());

    // 23 files of 2 MiB fit; the 24th, with every file's metadata, is past the limit.
    let mut size = SnapshotSize::default();
    let mut texts = (0..).map(|i| text_file(&format!("text/{i:02}.txt"), 2 * MIB));
    assert!(texts.by_ref().take(23).all(|file| size.add(&file).is_ok()));
    assert_eq!(size.add(&texts.next().unwrap()), Err(SnapshotTooLarge));
}

#[test]
fn work_that_carries_the_largest_snapshot_fits_in_what_the_runtime_accepts() {
    const MIB: usize = 1024 * 1024;
    // JSON writes a line break in two bytes, so this text takes 48 MiB in the work input.
    let lines = |count: usize| [snapshot_file("docs/all.txt", &vec![b'\n'; count], false)];
    let mut largest = lines(24 * MIB - 512);
    fit_snapshot(&mut largest).unwrap();
    assert_eq!(fit_snapshot(&mut lines(24 * MIB)), Err(SnapshotTooLarge));

    let project = RuntimeWorkInputProject::new(RuntimeWorkInputProjectStatus::Active);
    let run = RuntimeWorkInputRun::new(RuntimeReviewEvidenceSessionProfileStage::Change, RuntimeNStatus::Running);
    let work = RuntimeWorkInput { snapshot: snapshot('a', &largest), ..RuntimeWorkInput::new(project, run) };
    let input = RuntimeInput { work: Some(work), ..RuntimeInput::new(Kind::Perform) };
    let bytes = jsjson::encode(&input).unwrap().len();
    assert!(bytes > 48 * MIB - 2048, "{bytes}: the snapshot is no largest one");
    assert!(bytes + 15 * MIB <= INPUT_MAX_BYTES, "{bytes}: the rest of the work has no room");
}
