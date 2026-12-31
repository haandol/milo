use std::collections::BTreeMap;
use std::path::Path;

use connectors::source::{FILE_TOO_LARGE_REASON, SNAPSHOT_MAX_BYTES, SNAPSHOT_TOO_LARGE_REASON, snapshot_file};
use cruntime::{EEncoding, RuntimeSnapshotFile, RuntimeSnapshotFileKind, RuntimeSnapshotFileMode};
use domain::{Code, SnapshotTooLarge, code_of};
use git::MAX_FILE_BYTES;
use git::gittest::{git, write};
use sha2::{Digest, Sha256};

use crate::{Fixture, change};

fn by_path(files: &[RuntimeSnapshotFile]) -> BTreeMap<&str, &RuntimeSnapshotFile> {
    files.iter().map(|file| (file.path.as_str(), file)).collect()
}

#[tokio::test]
async fn a_snapshot_lists_every_tracked_entry_with_its_reason() {
    use RuntimeSnapshotFileKind::{Binary, Submodule, Symlink, Text};
    use RuntimeSnapshotFileMode::{The100644, The100755};
    let f = Fixture::prepared(|seed| {
        write(seed, "blob.bin", &[0, 1, 2, 3, 0]);
        std::os::unix::fs::symlink("a.txt", seed.join("link")).unwrap();
        write(seed, "big.txt", &vec![b'x'; MAX_FILE_BYTES + 1]);
        write(seed, ".env", b"NOT_A_SECRET=fixture\n");
        write(seed, "dist/bundle.js", b"generated()\n");
        write(seed, "run.sh", b"#!/bin/sh\n");
        git(seed, &["add", "--all"]);
        git(seed, &["update-index", "--chmod=+x", "run.sh"]);
        let submodule = format!("160000,{},vendor/sub", "1".repeat(40));
        git(seed, &["update-index", "--add", "--cacheinfo", &submodule]);
    });
    let listed = f.snapshot(&f.remote.base).await.unwrap();
    assert!(listed.complete);
    let paths: Vec<_> = listed.files.iter().map(|file| file.path.as_str()).collect();
    let tracked = f.git(&["ls-tree", "-r", "--name-only", "--full-tree", &f.remote.base]);
    assert_eq!(paths, tracked.lines().collect::<Vec<_>>());

    let files = by_path(&listed.files);
    let blob = files["blob.bin"];
    assert_eq!((blob.kind, blob.encoding, blob.content.as_deref()), (Binary, EEncoding::Base64, Some("AAECAwA=")));
    for (path, kind) in [("link", Symlink), ("vendor/sub", Submodule), ("big.txt", Text), (".env", Text)] {
        let file = files[path];
        assert_eq!((file.kind, file.content.as_deref(), file.mode), (kind, None, None), "{path}");
        // The object git has stands for the content.
        assert_eq!(file.digest, f.git(&["rev-parse", &format!("{}:{path}", f.remote.base)]), "{path}");
    }
    for path in ["blob.bin", "link", "vendor/sub", "big.txt", ".env"] {
        assert!(files[path].reason.as_ref().is_some_and(|reason| !reason.is_empty()), "{path}");
    }
    for (path, mode) in [("dist/bundle.js", The100644), ("run.sh", The100755)] {
        let file = files[path];
        assert_eq!((file.kind, file.reason.as_deref(), file.mode), (Text, None, Some(mode)), "{path}");
    }
}

/// U+2028 ends a line for some readers of a name, but not the name.
#[tokio::test]
async fn a_line_separator_in_a_name_shows_no_credentials() {
    let names = ["a\u{2028}b.key", ".env.a\u{2029}b"];
    let f = Fixture::prepared(|seed| {
        for name in names {
            write(seed, name, b"NOT_A_SECRET=fixture\n");
        }
        git(seed, &["add", "--all"]);
    });
    let listed = f.snapshot(&f.remote.base).await.unwrap();
    let files = by_path(&listed.files);
    for name in names {
        assert_eq!(files[name].content, None, "{name:?}");
        assert!(files[name].reason.is_some(), "{name:?}");
    }
}

/// Image `i`: binary, 2 MiB less 4 KiB for each one before it, and like no other.
fn image(i: usize) -> Vec<u8> {
    let mut content = [0, i as u8 + 1].repeat(MAX_FILE_BYTES / 2);
    content.truncate(MAX_FILE_BYTES - i * 4096);
    let name = format!("image {i:02}");
    content[..name.len()].copy_from_slice(name.as_bytes());
    content
}

fn image_path(i: usize) -> String {
    format!("site-images/{i:02}.png")
}

fn write_all(seed: &Path, files: impl IntoIterator<Item = (String, Vec<u8>)>) {
    for (path, content) in files {
        write(seed, &path, &content);
    }
    git(seed, &["add", "--all"]);
}

#[tokio::test]
async fn the_largest_images_are_left_out_to_fit_the_limit_and_a_publication_keeps_them() {
    // About 53 MiB as base64.
    const IMAGES: usize = 20;
    let f = Fixture::prepared(|seed| {
        write(seed, "src/app.ts", b"export const app = 1\n");
        write(seed, "big.txt", &vec![b'x'; MAX_FILE_BYTES + 1]);
        write_all(seed, (0..IMAGES).map(|i| (image_path(i), image(i))));
    });
    let mut listed = f.snapshot(&f.remote.base).await.unwrap();
    assert!(listed.complete);
    assert!(serde_json::to_vec(&listed).unwrap().len() <= SNAPSHOT_MAX_BYTES);
    assert!(f.snapshot(&f.remote.base).await.unwrap() == listed, "the same commit read differently");

    let files = by_path(&listed.files);
    assert_eq!(files.len(), IMAGES + 4);
    // The images left out are the largest ones, and keep what they are.
    let left_out = (0..IMAGES).take_while(|i| files[image_path(*i).as_str()].content.is_none()).count();
    assert!((1..IMAGES).contains(&left_out), "{left_out} images left out");
    for i in 0..IMAGES {
        let mut whole = snapshot_file(image_path(i), &image(i), false);
        assert_eq!(whole.digest, hex::encode(Sha256::digest(image(i))));
        if i < left_out {
            whole.content = None;
            whole.reason = Some(SNAPSHOT_TOO_LARGE_REASON.into());
        }
        assert!(*files[image_path(i).as_str()] == whole, "{}", image_path(i));
    }
    assert_eq!(files["src/app.ts"].content.as_deref(), Some("export const app = 1\n"));
    let big = files["big.txt"];
    assert_eq!((big.content.as_deref(), big.reason.as_deref()), (None, Some(FILE_TOO_LARGE_REASON)));

    // A candidate never names a file the snapshot left out; publishing its changes keeps every one.
    let changes = vec![change("src/app.ts", "export const app = 2\n")];
    let head = f.publish(&f.remote.base, None, changes).await.unwrap();
    let changed = f.git(&["diff", "--name-only", &f.remote.base, &head]);
    assert_eq!(changed, "src/app.ts");

    // They are the fewest that fit: with the smallest of them kept, the snapshot does not.
    let smallest = listed.files.iter_mut().find(|file| file.path == image_path(left_out - 1)).unwrap();
    smallest.content = snapshot_file("", &image(left_out - 1), false).content;
    assert!(serde_json::to_vec(&listed).unwrap().len() > SNAPSHOT_MAX_BYTES);
}

#[tokio::test]
async fn a_commit_whose_text_alone_is_past_the_limit_is_refused() {
    let f = Fixture::prepared(|seed| {
        write(seed, "logo.png", &image(0));
        write_all(seed, (0..25).map(|i| (format!("generated/{i:02}.txt"), vec![b'a' + i as u8; MAX_FILE_BYTES])));
    });
    let refused = f.snapshot(&f.remote.base).await.unwrap_err();
    assert!(refused.has::<SnapshotTooLarge>());
    assert_eq!(code_of(&refused), Code::InvalidInput);
}

#[tokio::test]
async fn a_commit_is_asked_for_by_its_whole_id() {
    let f = Fixture::new();
    for sha in ["main", "", "--all", &f.remote.base[..12]] {
        assert_eq!(code_of(&f.snapshot(sha).await.unwrap_err()), Code::InvalidInput, "{sha}");
    }
}
