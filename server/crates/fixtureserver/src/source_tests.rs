use std::slice::from_ref;
use std::sync::atomic::{AtomicUsize, Ordering};

use base::Result;
use connectors::source::{Authority, Credential, Port, PublishInput, TierComment};
use cstore::{
    DiffFile, EChangeEncoding, FileChange, FileKind, Provider, RemotePull, RemotePullState, SourceConnection,
};
use ctx::Ctx;
use domain::{Code, code_of, fail};
use reviewtier::{TIER_COMMENT_MARKER, Tier};

use super::Source;
use crate::repository::{BASE, Files, GUIDE_PATH, commit};

/// Milo's authority for writes, or its loss. It counts how often it is asked.
struct Lease {
    is_held: bool,
    asked: AtomicUsize,
}

impl Lease {
    fn new(is_held: bool) -> Lease {
        Lease { is_held, asked: AtomicUsize::new(0) }
    }

    fn asked(&self) -> usize {
        self.asked.load(Ordering::Relaxed)
    }
}

#[async_trait::async_trait]
impl Authority for Lease {
    async fn check(&self, _: &Ctx) -> Result<()> {
        self.asked.fetch_add(1, Ordering::Relaxed);
        if self.is_held { Ok(()) } else { fail(Code::Conflict) }
    }
}

/// The repository `Team/Order`, which its provider knows as `team/order`, as Milo reaches it.
struct Repository {
    source: Source,
    ctx: Ctx,
    connection: SourceConnection,
    credential: Credential,
}

impl Repository {
    fn new(source: Source) -> Repository {
        let connection = SourceConnection {
            repository: "Team/Order".to_owned(),
            branch: "main".to_owned(),
            ..SourceConnection::new(Provider::Github)
        };
        Repository { source, ctx: Ctx::background(), connection, credential: Credential::default() }
    }

    async fn publish(&self, input: &PublishInput) -> Result<RemotePull> {
        self.source.publish(&self.ctx, &self.connection, &self.credential, input, &Lease::new(true)).await
    }

    async fn merge(&self, pull: &RemotePull) -> Result<()> {
        self.source.merge(&self.ctx, &self.connection, &self.credential, pull, &[], &Lease::new(true)).await
    }

    /// The pull request as the provider has it now.
    async fn now(&self, pull: &RemotePull) -> RemotePull {
        let read = self.source.pull(&self.ctx, (&self.connection).into(), &self.credential, &pull.remote_id);
        read.await.unwrap()
    }

    async fn head(&self) -> String {
        let probe = self.source.probe(&self.ctx, (&self.connection).into(), &self.credential);
        probe.await.unwrap().branch_sha
    }

    /// The content of the file at the commit; None when it is not there.
    async fn content(&self, commit: &str, path: &str) -> Option<String> {
        let read = self.source.snapshot(&self.ctx, &self.connection, &self.credential, commit).await.unwrap();
        assert!(read.complete && read.sha == commit);
        read.files.into_iter().find(|file| file.path == path).map(|file| file.content.unwrap())
    }
}

fn change(path: &str, content: Option<&str>) -> FileChange {
    FileChange {
        path: path.to_owned(),
        content: content.map(str::to_owned),
        ..FileChange::new(EChangeEncoding::Utf8)
    }
}

/// A publication that writes this text to the guide on top of `base`.
fn publication(branch: &str, base: &str, guide: &str) -> PublishInput {
    PublishInput {
        branch: branch.to_owned(),
        base_sha: base.to_owned(),
        changes: vec![change(GUIDE_PATH, Some(guide))],
        ..PublishInput::default()
    }
}

fn code<T>(result: Result<T>) -> Code {
    code_of(&result.err().expect("a refusal"))
}

#[tokio::test]
async fn a_publication_opens_a_pull_request_and_updates_it_at_the_head_it_names() {
    let repository = Repository::new(Source::default());
    let opened = repository.publish(&publication("milo/a", &BASE, "First.\n")).await.unwrap();
    assert_eq!((opened.state, &*opened.base_branch), (RemotePullState::Open, "main"));
    assert_eq!(opened.base_sha, *BASE);
    assert_eq!(repository.content(&opened.head_sha, GUIDE_PATH).await.unwrap(), "First.\n");

    let again = publication("milo/a", &BASE, "Second.\n");
    let stale = PublishInput { expected_head: Some(commit("another")), ..again.clone() };
    let update = PublishInput { expected_head: Some(opened.head_sha.clone()), ..again.clone() };
    let other = PublishInput { expected_pull: Some("9".to_owned()), ..update.clone() };
    for refused in [&again, &stale, &other] {
        assert_eq!(code(repository.publish(refused).await), Code::Conflict);
    }
    let update = PublishInput { expected_pull: Some(opened.remote_id.clone()), ..update };
    let updated = repository.publish(&update).await.unwrap();
    assert_eq!(updated.remote_id, opened.remote_id);
    let written = repository.source.written();
    assert_eq!((written.publications, written.merges), (2, 0));
    assert_eq!(written.last_publication.unwrap().changes, update.changes);

    let Repository { source, ctx, connection, credential } = &repository;
    let contains = async |version: &str, commit: &str| {
        source.contains_commit(ctx, connection, credential, version, commit).await.unwrap()
    };
    assert_eq!(contains(&updated.head_sha, &opened.head_sha).await, Some(true), "the branch goes on");
    assert_eq!(contains(&opened.head_sha, &updated.head_sha).await, Some(false));
    assert_eq!(contains(&commit("another"), &BASE).await, None, "nobody knows that history");
}

#[tokio::test]
async fn a_later_pull_request_holds_what_was_merged_before() {
    let repository = Repository::new(Source::moving_targets());
    let mut first = publication("milo/a", &BASE, "Merged.\n");
    first.changes.extend([change("notes.md", Some("Kept.\n")), change("DESIGN.md", None)]);
    let first = repository.publish(&first).await.unwrap();
    repository.merge(&first).await.unwrap();
    assert_eq!(repository.head().await, first.head_sha);
    assert_eq!(repository.source.file("team/order", GUIDE_PATH).unwrap(), "Merged.\n");

    let late = repository.publish(&publication("milo/b", &BASE, "Late.\n")).await;
    assert_eq!(code(late), Code::Conflict, "the target moved");
    let second = PublishInput {
        changes: vec![change("more.md", Some("More.\n"))],
        ..publication("milo/b", &first.head_sha, "")
    };
    let second = repository.publish(&second).await.unwrap();
    assert_eq!((&second.base_sha, &*second.remote_id), (&first.head_sha, "2"));
    assert_eq!(second.checks[0].base_sha.as_ref(), Some(&first.head_sha));
    for (path, content) in [
        (GUIDE_PATH, Some("Merged.\n")),
        ("notes.md", Some("Kept.\n")),
        ("more.md", Some("More.\n")),
        ("DESIGN.md", None),
    ] {
        assert_eq!(repository.content(&second.head_sha, path).await.as_deref(), content, "{path}");
    }
    repository.merge(&second).await.unwrap();
    assert_eq!(repository.head().await, second.head_sha);
}

#[tokio::test]
async fn a_merge_by_hand_moves_the_head_in_whatever_case_the_repository_is_named() {
    let repository = Repository::new(Source::default());
    let pull = repository.publish(&publication("milo/a", &BASE, "Merged.\n")).await.unwrap();
    assert!(!repository.source.merge_by_hand("Team/Order", "9"), "there is no such pull request");
    assert_eq!(repository.head().await, *BASE);
    repository.source.allow_merges(false);
    assert!(repository.source.merge_by_hand("TEAM/Order", &pull.remote_id), "a person may merge when Milo may not");
    assert_eq!(repository.head().await, pull.head_sha);
    assert_eq!(repository.now(&pull).await.state, RemotePullState::Merged);
    assert_eq!(repository.source.written().merges, 0, "Milo merged nothing");
}

#[tokio::test]
async fn a_merge_needs_the_seen_head_an_unmoved_target_and_the_conditional_merge() {
    let repository = Repository::new(Source::moving_targets());
    let first = repository.publish(&publication("milo/a", &BASE, "First.\n")).await.unwrap();
    let second = repository.publish(&publication("milo/b", &BASE, "Second.\n")).await.unwrap();

    let stale = RemotePull { head_sha: commit("stale"), ..first.clone() };
    assert_eq!(code(repository.merge(&stale).await), Code::Conflict);
    repository.source.allow_merges(false);
    assert_eq!(code(repository.merge(&first).await), Code::Conflict);
    assert_eq!(repository.now(&first).await, first);
    repository.source.allow_merges(true);
    repository.merge(&first).await.unwrap();
    assert_eq!(repository.now(&first).await.state, RemotePullState::Merged);
    assert_eq!(code(repository.merge(&second).await), Code::Conflict, "the target moved");
    assert_eq!(repository.now(&second).await, second);
    assert_eq!(repository.source.written().merges, 1);
}

/// What a write depends on is checked before Milo's authority, and nothing is written without it.
#[tokio::test]
async fn a_write_without_authority_changes_nothing() {
    let repository = Repository::new(Source::default());
    let pull = repository.publish(&publication("milo/a", &BASE, "First.\n")).await.unwrap();
    let Repository { source, ctx, connection, credential } = &repository;
    let marked = format!("{TIER_COMMENT_MARKER} low");

    let lost = Lease::new(false);
    let next = publication("milo/b", &BASE, "Second.\n");
    let checks = ["test".to_owned()];
    let refused = [
        source.publish(ctx, connection, credential, &next, &lost).await.map(drop),
        source.set_tier_label(ctx, connection, credential, &pull, Some(Tier::Low), &lost).await,
        source.upsert_tier_comment(ctx, connection, credential, &pull, None, &marked, &lost).await.map(drop),
        source.withdraw_review(ctx, connection, credential, &pull, &[], &lost).await,
        source.merge(ctx, connection, credential, &pull, &[], &lost).await,
        source.cancel_merge(ctx, connection, credential, &pull, &lost).await,
        source.rerun_checks(ctx, connection, credential, &pull, &checks, &lost).await.map(drop),
    ];
    assert_eq!(lost.asked(), refused.len());
    assert!(refused.into_iter().all(|refused| code(refused) == Code::Conflict));
    assert_eq!(repository.now(&pull).await, pull);
    assert_eq!(source.tier_comment(ctx, connection, credential, &pull).await.unwrap(), None);
    assert_eq!((source.written().publications, source.written().merges), (1, 0));

    let held = Lease::new(true);
    let stale = RemotePull { head_sha: commit("stale"), ..pull.clone() };
    let moved = publication("milo/b", &commit("moved"), "Second.\n");
    let refused = [
        source.publish(ctx, connection, credential, &moved, &held).await.map(drop),
        source.set_tier_label(ctx, connection, credential, &stale, Some(Tier::Low), &held).await,
        source.withdraw_review(ctx, connection, credential, &stale, &[], &held).await,
    ];
    assert!(refused.into_iter().all(|refused| code(refused) == Code::Conflict));
    let unmarked = source.upsert_tier_comment(ctx, connection, credential, &pull, None, "low", &held).await;
    assert_eq!(code(unmarked), Code::InvalidInput);
    assert_eq!(held.asked(), 0, "a write that cannot be made asks for no authority");

    for tier in [Tier::Low, Tier::High] {
        source.set_tier_label(ctx, connection, credential, &pull, Some(tier), &held).await.unwrap();
    }
    assert_eq!(repository.now(&pull).await.labels.len(), 1, "a pull request has one tier");
    let id = source.upsert_tier_comment(ctx, connection, credential, &pull, None, &marked, &held).await.unwrap();
    let comment = source.tier_comment(ctx, connection, credential, &pull).await.unwrap();
    assert_eq!(comment, Some(TierComment { id, body: marked }));
}

#[tokio::test]
async fn a_pull_request_shows_what_people_do_on_it() {
    let repository = Repository::new(Source::default());
    let pull = repository.publish(&publication("milo/a", &BASE, "First.\n")).await.unwrap();
    let Repository { source, ctx, connection, credential } = &repository;
    let person = "user:colleague".to_owned();
    source.approve(&pull.remote_id, &pull.head_sha, from_ref(&person));
    let edit = |files: &mut Files| {
        files.insert(GUIDE_PATH.to_owned(), "Pushed.\n".to_owned());
        DiffFile { path: "pushed.md".to_owned(), ..DiffFile::new(FileKind::Text) }
    };
    assert_eq!(source.push("9", &person, edit), None, "there is no such pull request");
    let pushed = source.push(&pull.remote_id, &person, edit).unwrap();

    let state = source.review_state(ctx, connection, credential, &pull, from_ref(&pull.head_sha)).await.unwrap();
    assert_eq!(state.head_sha, pushed);
    let commits: Vec<_> = state.commits.iter().map(|commit| (&commit.sha, &commit.author_identity)).collect();
    assert_eq!(commits, [(&pushed, &Some(person.clone()))], "Milo's own commit is not a person's");
    let reviews: Vec<_> = state.reviews.iter().map(|review| (&review.identity, review.sha.as_ref())).collect();
    assert_eq!(reviews, [(&person, Some(&pull.head_sha))], "the approval is of the head it was given on");

    let read = repository.now(&pull).await;
    assert_eq!((&read.head_sha, &read.checks[0].head_sha), (&pushed, &pushed));
    assert_eq!(read.files.last().unwrap().path, "pushed.md");
    assert_eq!(repository.content(&pushed, GUIDE_PATH).await.unwrap(), "Pushed.\n");
}
