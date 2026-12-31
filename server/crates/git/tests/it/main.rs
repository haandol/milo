//! Tests of what the crate offers the source adapters, over repositories git serves on loopback.

testmods::dir!("tests/it");

use connectors::source::{Authority, Credential, PublishInput};
use cruntime::RuntimeSnapshot;
use cstore::{EChangeEncoding, FileChange, Provider, SourceConnection};
use ctx::Ctx;
use git::Repository;
use git::gittest::{self, Remote};

/// A remote with two files, and what reads and publishes it: only the address is another than in production.
struct Fixture {
    remote: Remote,
    repository: Repository,
    connection: SourceConnection,
}

impl Fixture {
    fn new() -> Fixture {
        Fixture::prepared(|_| {})
    }

    fn prepared(prepare: impl FnOnce(&std::path::Path)) -> Fixture {
        let remote = Remote::prepared(&[("a.txt", "original A\n"), ("b.txt", "original B\n")], prepare);
        let repository = Repository::at(&remote.url);
        Fixture { remote, repository, connection: connection() }
    }

    async fn snapshot(&self, sha: &str) -> base::Result<RuntimeSnapshot> {
        self.repository.snapshot(&Ctx::background(), &self.connection, &credential(), sha).await
    }

    /// Publishes the changes over `base` onto `milo/test`.
    async fn publish(&self, base: &str, head: Option<&str>, changes: Vec<FileChange>) -> base::Result<String> {
        self.publish_as(base, head, changes, &|_: Ctx| async { Ok(()) }).await
    }

    async fn publish_as(
        &self,
        base: &str,
        head: Option<&str>,
        changes: Vec<FileChange>,
        authority: &dyn Authority,
    ) -> base::Result<String> {
        let input = PublishInput {
            task_id: "fixture".into(),
            branch: "milo/test".into(),
            base_sha: base.into(),
            expected_head: head.map(Into::into),
            changes,
            ..PublishInput::default()
        };
        self.repository.publish(&Ctx::background(), &self.connection, &credential(), &input, authority).await
    }

    /// What git says of the remote.
    fn git(&self, args: &[&str]) -> String {
        gittest::git(&self.remote.path, args)
    }

    /// The commit and its parents.
    fn with_parents(&self, commit: &str) -> String {
        self.git(&["rev-list", "--parents", "-n", "1", commit])
    }
}

fn connection() -> SourceConnection {
    SourceConnection {
        origin: "https://api.github.com".into(),
        repository: "fixture/repo".into(),
        repository_id: "fixture".into(),
        clone_url: "https://fixture.invalid/repo.git".into(),
        branch: "main".into(),
        credential_id: "fixture".into(),
        ..SourceConnection::new(Provider::Github)
    }
}

fn credential() -> Credential {
    Credential { token: "fixture-only".into(), username: None }
}

fn change(path: &str, content: &str) -> FileChange {
    let content = Some(content.into());
    FileChange { path: path.into(), content, ..FileChange::new(EChangeEncoding::Utf8) }
}
