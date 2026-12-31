use std::path::Path;

use sha2::{Digest, Sha256};

use super::{Baseline, Content, Moment, Stamp, Stamped, moment};
use crate::tree::{File, Tree, open_root};
use crate::workspace::Workspace;

const FILE: &str = "src/app.js";

fn write(root: &Path, text: &str) {
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join(FILE), text).unwrap();
}

fn stamp(root: &Path) -> Stamp {
    Stamp::of(&open_root(root).unwrap().symlink_metadata(FILE).unwrap())
}

fn file(text: &'static str) -> File {
    File { bytes: text.as_bytes().into(), executable: false }
}

/// A workspace whose baseline holds the file's stamp and what is known of its content, with `view` as the file's
/// candidate view.
fn stamped(root: &Path, content: Content, view: &'static str) -> Workspace {
    let entries = [(FILE.to_owned(), Stamped { stamp: stamp(root), content })].into();
    let view = Tree::from([(FILE.to_owned(), file(view))]);
    let baseline = Some(Baseline { entries, view });
    Workspace { path: root.into(), original: Tree::new(), unavailable: Default::default(), baseline }
}

// A file rewritten with the same size in the tick its baseline was stamped keeps its stamp, since file times advance in
// kernel ticks.
#[test]
fn a_rewrite_that_kept_its_stamp_in_the_baselines_tick_is_read_from_its_content() {
    let root = tempfile::tempdir().unwrap();
    write(root.path(), "answer = 3");
    let earlier = Content::Racy(Sha256::digest("answer = 2").into());
    let rewritten = stamped(root.path(), earlier, "the view");
    assert_eq!(rewritten.tree().unwrap()[FILE], file("answer = 3"));

    let same = Content::Racy(Sha256::digest("answer = 3").into());
    assert_eq!(stamped(root.path(), same, "the view").tree().unwrap()[FILE], file("the view"));
}

#[test]
fn an_entry_whose_racy_content_was_not_read_counts_as_changed() {
    let root = tempfile::tempdir().unwrap();
    write(root.path(), "answer = 3");
    assert_eq!(stamped(root.path(), Content::Unread, "the view").tree().unwrap()[FILE], file("answer = 3"));
    assert_eq!(stamped(root.path(), Content::Settled, "the view").tree().unwrap()[FILE], file("the view"));
}

#[test]
fn a_baseline_reads_only_the_files_that_changed_just_before_it() {
    let root = tempfile::tempdir().unwrap();
    write(root.path(), "answer = 3");
    let known = |racy: Moment| {
        let baseline = Baseline::since(racy, &open_root(root.path()).unwrap(), Tree::new()).unwrap();
        matches!(baseline.entries[FILE].content, Content::Racy(_))
    };
    let changed = stamp(root.path()).changed;
    assert!(known(changed));
    assert!(!known((changed.0 + 1, 0)));
    #[expect(clippy::disallowed_methods, reason = "compared with a file's time")]
    let now = moment(std::time::SystemTime::now());
    assert!(changed <= now);
}
