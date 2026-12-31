use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use cstore::{EChangeEncoding, FileChange};
use ctx::Ctx;
use domain::{Code, code_of};
use git::Repository;
use git::gittest::{git, write};

use crate::{Fixture, change, connection, credential};

#[tokio::test]
async fn an_unchanged_head_is_answered_without_an_empty_commit() {
    let f = Fixture::new();
    let changes = vec![change("a.txt", "checked result\n")];
    let first = f.publish(&f.remote.base, None, changes.clone()).await.unwrap();
    let again = f.publish(&f.remote.base, Some(&first), changes).await.unwrap();
    assert_eq!(again, first);
    let range = format!("{}..refs/heads/milo/test", f.remote.base);
    assert_eq!(f.git(&["rev-list", "--count", &range]), "1");
    assert_eq!(f.remote.head("milo/test"), Some(first));
}

#[tokio::test]
async fn changes_that_leave_the_base_as_it_is_open_no_branch() {
    let f = Fixture::new();
    let asked = AtomicUsize::new(0);
    let authority = |_: Ctx| async {
        asked.fetch_add(1, Ordering::SeqCst);
        Ok(())
    };
    let published = f.publish_as(&f.remote.base, None, vec![change("a.txt", "original A\n")], &authority).await;
    assert_eq!(code_of(&published.unwrap_err()), Code::NotReady);
    assert_eq!(asked.into_inner(), 0);
    assert_eq!(f.git(&["for-each-ref", "--format=%(refname)", "refs/heads/milo"]), "");
}

#[tokio::test]
async fn an_update_replaces_what_the_branch_held_with_the_whole_candidate() {
    let f = Fixture::new();
    let first = f.publish(&f.remote.base, None, vec![change("a.txt", "first task A\n")]).await.unwrap();
    let second = f.publish(&f.remote.base, Some(&first), vec![change("b.txt", "second task B\n")]).await.unwrap();
    assert_eq!(f.git(&["show", &format!("{second}:a.txt")]), "original A");
    assert_eq!(f.git(&["show", &format!("{second}:b.txt")]), "second task B");
    assert_eq!(f.with_parents(&second), format!("{second} {first}"));
}

#[tokio::test]
async fn an_update_after_the_base_moved_has_the_tested_base_as_a_parent() {
    let f = Fixture::new();
    let first = f.publish(&f.remote.base, None, vec![change("a.txt", "first task A\n")]).await.unwrap();
    let moved = f.remote.land("upstream.txt", "merged elsewhere\n");
    let second = f.publish(&moved, Some(&first), vec![change("a.txt", "second task A\n")]).await.unwrap();
    assert_eq!(f.with_parents(&second), format!("{second} {first} {moved}"));
    assert_eq!(f.remote.head("milo/test").as_ref(), Some(&second));
    assert_eq!(f.remote.head("main").as_ref(), Some(&moved));
    // So the pull request compares against the base as it is, and shows only the candidate.
    assert_eq!(f.git(&["merge-base", "main", &second]), moved);
    assert_eq!(f.git(&["diff", "--name-only", &format!("main...{second}")]), "a.txt");
    assert_eq!(f.git(&["show", &format!("{second}:upstream.txt")]), "merged elsewhere");
    assert_eq!(f.git(&["show", &format!("{second}:a.txt")]), "second task A");
    assert_eq!(f.git(&["show", &format!("{second}:b.txt")]), "original B");
    let third = f.publish(&moved, Some(&second), vec![change("a.txt", "third task A\n")]).await.unwrap();
    assert_eq!(f.with_parents(&third), format!("{third} {second}"));
}

#[tokio::test]
async fn a_stale_expected_head_is_a_conflict_that_leaves_the_branch() {
    let f = Fixture::new();
    let first = f.publish(&f.remote.base, None, vec![change("a.txt", "first\n")]).await.unwrap();
    for stale in [Some(f.remote.base.as_str()), None] {
        let published = f.publish(&f.remote.base, stale, vec![change("b.txt", "second\n")]).await;
        assert_eq!(code_of(&published.unwrap_err()), Code::Conflict);
        assert_eq!(f.remote.head("milo/test").as_ref(), Some(&first));
    }
}

#[tokio::test]
async fn a_concurrent_human_commit_is_never_overwritten() {
    let f = Fixture::new();
    let first = f.publish(&f.remote.base, None, vec![change("a.txt", "first\n")]).await.unwrap();
    let human = OnceLock::new();
    // It lands after everything was checked, right before the push.
    let authority = |_: Ctx| async {
        let human = human.get_or_init(|| f.remote.human_commit(&first, "Concurrent human commit"));
        f.git(&["update-ref", "refs/heads/milo/test", human, &first]);
        Ok(())
    };
    let published = f.publish_as(&f.remote.base, Some(&first), vec![change("b.txt", "second\n")], &authority).await;
    assert_eq!(code_of(&published.unwrap_err()), Code::OutcomeUnknown);
    let human = human.into_inner().expect("the authority was asked");
    assert_eq!(f.remote.head("milo/test"), Some(human));
}

#[tokio::test]
async fn a_refused_authority_pushes_nothing() {
    let f = Fixture::new();
    let authority = |_: Ctx| async { Err(Code::Forbidden.error()) };
    let published = f.publish_as(&f.remote.base, None, vec![change("a.txt", "A\n")], &authority).await;
    assert_eq!(code_of(&published.unwrap_err()), Code::Forbidden);
    assert_eq!(f.remote.head("milo/test"), None);
}

#[tokio::test]
async fn a_deleted_file_is_gone_and_its_path_can_become_a_directory_or_a_file() {
    let f = Fixture::prepared(|seed| {
        write(seed, "docs/one.md", b"one\n");
        write(seed, "odd \"name\".txt", b"odd\n");
        git(seed, &["add", "--all"]);
    });
    let deleted = |path: &str| FileChange { content: None, ..change(path, "") };
    let changes = vec![
        change("a.txt/inner.txt", "a directory now\n"),
        deleted("a.txt"),
        change("docs", "a file now\n"),
        deleted("docs/one.md"),
        deleted("odd \"name\".txt"),
        deleted("never-there.txt"),
    ];
    let head = f.publish(&f.remote.base, None, changes).await.unwrap();
    let tree = f.git(&["ls-tree", "-r", "--name-only", &head]);
    assert_eq!(tree.lines().collect::<Vec<_>>(), ["a.txt/inner.txt", "b.txt", "docs"]);
}

#[tokio::test]
async fn a_change_keeps_the_mode_of_the_base_unless_it_states_one() {
    let f = Fixture::prepared(|seed| {
        for path in ["kept.sh", "cleared.sh"] {
            write(seed, path, b"#!/bin/sh\n");
        }
        git(seed, &["add", "--all"]);
        git(seed, &["update-index", "--chmod=+x", "kept.sh", "cleared.sh"]);
    });
    let stated = |path: &str, executable| FileChange { executable: Some(executable), ..change(path, "new\n") };
    let binary = FileChange {
        path: "dir/blob.bin".into(),
        content: Some("AAEC".into()),
        ..FileChange::new(EChangeEncoding::Base64)
    };
    let changes = vec![
        change("kept.sh", "new\n"),
        stated("cleared.sh", false),
        stated("a.txt", true),
        change("b.txt", "new\n"),
        binary,
    ];
    let head = f.publish(&f.remote.base, None, changes).await.unwrap();
    let tree = f.git(&["ls-tree", "-r", "--format=%(objectmode) %(objectsize) %(path)", &head]);
    let tree: Vec<_> = tree.lines().collect();
    assert_eq!(
        tree,
        ["100755 4 a.txt", "100644 4 b.txt", "100644 4 cleared.sh", "100644 3 dir/blob.bin", "100755 4 kept.sh"]
    );
}

#[tokio::test]
async fn a_publication_that_is_not_milos_to_make_is_refused_before_anything_is_fetched() {
    let f = Fixture::new();
    let hosts = Repository::new(vec!["fixture.invalid".into()]);
    let authority = |_: Ctx| async { Ok(()) };
    let input = |branch: &str, base: &str| connectors::source::PublishInput {
        branch: branch.into(),
        base_sha: base.into(),
        ..Default::default()
    };
    for input in [input("main", &f.remote.base), input("milo/../main", &f.remote.base), input("milo/test", "main")]
    {
        let published =
            f.repository.publish(&Ctx::background(), &connection(), &credential(), &input, &authority).await;
        assert_eq!(code_of(&published.unwrap_err()), Code::InvalidInput, "{input:?}");
    }
    for clone_url in [
        "http://fixture.invalid/repo.git",
        "https://user@fixture.invalid/repo.git",
        "https://elsewhere.invalid/repo.git",
        "ssh://fixture.invalid/repo.git",
    ] {
        let connection = cstore::SourceConnection { clone_url: clone_url.into(), ..connection() };
        let input = input("milo/test", &f.remote.base);
        let published = hosts.publish(&Ctx::background(), &connection, &credential(), &input, &authority).await;
        assert_eq!(code_of(&published.unwrap_err()), Code::InvalidInput, "{clone_url}");
    }
}

#[tokio::test]
async fn a_change_outside_the_repository_is_refused() {
    let f = Fixture::new();
    let written = f.publish(&f.remote.base, None, vec![change(".git/config", "[core]\n")]).await;
    assert_eq!(code_of(&written.unwrap_err()), Code::InvalidInput);
    for path in ["../a.txt", "/etc/passwd"] {
        assert!(f.publish(&f.remote.base, None, vec![change(path, "A\n")]).await.is_err(), "{path}");
    }
    assert_eq!(f.remote.head("milo/test"), None);
}
