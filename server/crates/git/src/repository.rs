//! Whose repository is fetched, from where and into what.

use base::Result;
use connectors::source::{Authority, Credential, PublishInput, is_milo_branch, is_sha};
use connectors::values::{href, parse_web_url};
use cruntime::RuntimeSnapshot;
use cstore::{Provider, SourceConnection};
use ctx::Ctx;
use domain::{Code, ensure};

use crate::command::{Git, Login};
use crate::session::{Deepening, Session, Wanted};

/// Fetches repositories from allowed hosts into temporary bare repositories, only as much history as each operation
/// needs.
pub struct Repository {
    allowed_hosts: Vec<String>,
    pub(crate) git: Git,
    pub(crate) deepening: Deepening,
    /// The address every repository is at instead of its own.
    remote: Option<String>,
}

impl Repository {
    /// A reader and publisher of the repositories whose clone URL is on one of the hosts.
    pub fn new(allowed_hosts: Vec<String>) -> Repository {
        Repository { allowed_hosts, git: Git::default(), deepening: Deepening::default(), remote: None }
    }

    /// Reads and publishes at the address of a local remote whatever clone URL a connection has.
    #[doc(hidden)]
    pub fn at(remote: impl Into<String>) -> Repository {
        Repository { remote: Some(remote.into()), ..Repository::new(Vec::new()) }
    }

    /// Lists every file of the commit `sha` with its content: sensitive files, symbolic links and submodules without
    /// content and with the reason, a file over [`MAX_FILE_BYTES`](crate::MAX_FILE_BYTES) without content, a binary file
    /// base64 encoded. Text and binary files carry their SHA-256 digest and mode.
    ///
    /// The snapshot fits [`SNAPSHOT_MAX_BYTES`](connectors::source::SNAPSHOT_MAX_BYTES) as
    /// [`fit_snapshot`](connectors::source::fit_snapshot) leaves binary content out; a commit whose text alone does not
    /// fit is [`SnapshotTooLarge`](domain::SnapshotTooLarge).
    pub async fn snapshot(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        sha: &str,
    ) -> Result<RuntimeSnapshot> {
        ensure(is_sha(sha), Code::InvalidInput)?;
        let session = self.open(ctx, connection, credential, Wanted::Commit(sha)).await?;
        let snapshot = session.snapshot(sha).await;
        session.close().await;
        snapshot
    }

    /// Pushes the tree of the tested base plus the candidate's changes to the branch and answers the pushed commit. Of the
    /// input it reads the task, the branch, the base, the expected head (None for a new branch) and the changes.
    ///
    /// A normal push rejects a concurrent human commit; a forced one is never made. When the base branch moved after the
    /// branch was last published, the commit also names the tested base as a parent, so the pull request compares against
    /// the current base and shows only the candidate's changes.
    ///
    /// Fetching and building the tree send nothing; the authority is checked right before the push, whose failure is
    /// `outcome_unknown`. A branch that is not at the expected head is a `conflict`; changes that leave the branch's tree
    /// as it is answer the branch's head, or `not_ready` for a new branch.
    pub async fn publish(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        input: &PublishInput,
        authority: &dyn Authority,
    ) -> Result<String> {
        ensure(is_milo_branch(&input.branch) && is_sha(&input.base_sha), Code::InvalidInput)?;
        let wanted = Wanted::Publication { branch: &input.branch, base: &input.base_sha };
        let mut session = self.open(ctx, connection, credential, wanted).await?;
        let head = session.publish(input, authority).await;
        session.close().await;
        head
    }

    /// A temporary repository that holds what is wanted of the connection's one.
    pub(crate) async fn open<'a>(
        &'a self,
        ctx: &'a Ctx,
        connection: &SourceConnection,
        credential: &'a Credential,
        wanted: Wanted<'_>,
    ) -> Result<Session<'a>> {
        let remote = self.address(connection)?;
        let username = if connection.provider == Provider::Github { "x-access-token" } else { "oauth2" };
        let login = Login { username, token: &credential.token };
        let mut session = Session::new(&self.git, &self.deepening, ctx, login)?;
        match session.fill(&remote, wanted).await {
            Ok(()) => Ok(session),
            Err(error) => {
                session.close().await;
                Err(error)
            }
        }
    }

    /// Where the connection's repository is fetched from and pushed to: its clone URL, which is https without credentials
    /// on an allowed host.
    fn address(&self, connection: &SourceConnection) -> Result<String> {
        if let Some(remote) = &self.remote {
            return Ok(remote.clone());
        }
        let url = parse_web_url(&connection.clone_url)?;
        let allowed = url.scheme() == "https"
            && url.user().is_none()
            && self.allowed_hosts.iter().any(|host| *host == url.hostname());
        ensure(allowed, Code::InvalidInput)?;
        Ok(href(&url))
    }
}
