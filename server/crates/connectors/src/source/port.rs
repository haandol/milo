use std::fmt;

use async_trait::async_trait;
use base::Result;
use cruntime::RuntimeSnapshot;
use cstore::{Capabilities, FileChange, RemotePull, SourceConnection};
use ctx::Ctx;
use domain::{Code, PullReviewState, fail};
use reviewtier::Tier;

/// A connection's sealed secret: a provider token, or for CodeCommit the serialized role delegation.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Credential {
    pub token: String,
    pub username: Option<String>,
}

impl fmt::Debug for Credential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Credential { … }")
    }
}

/// A connection together with the external CI names Milo requires, so a provider can read exactly those checks. A probe
/// uses only its provider, origin, repository and branch.
#[derive(Clone, Copy, Debug)]
pub struct Target<'a> {
    pub connection: &'a SourceConnection,
    pub required_ci: &'a [String],
}

/// A connection of which no CI is required.
impl<'a> From<&'a SourceConnection> for Target<'a> {
    fn from(connection: &'a SourceConnection) -> Target<'a> {
        Target { connection, required_ci: &[] }
    }
}

/// What a provider answered about a repository and the connection's capabilities on it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProbeResult {
    pub repository_id: String,
    pub repository: String,
    pub branch_sha: String,
    pub clone_url: String,
    pub capabilities: Capabilities,
    pub enforced_checks: Vec<String>,
}

/// The provider's own answer about a would-be reviewer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReviewerCheck {
    /// The stable provider key approvals are matched against: a GitHub numeric user id, or the canonical IAM ARN the
    /// provider returned. A renamed login keeps its key, so it cannot be reclaimed.
    pub identity: String,
    /// The provider account name for people to read; never used for matching.
    pub display_name: String,
    /// False for a shared or automated identity. None means the provider did not say, which never admits a registration.
    pub person: Option<bool>,
    /// False when the provider says the identity cannot reach the repository; None as for `person`.
    pub access: Option<bool>,
    /// Fixed explanations, never provider text.
    pub reasons: Vec<String>,
}

/// One publication of a candidate onto a Milo branch and its pull request.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PublishInput {
    pub task_id: String,
    pub branch: String,
    pub base_sha: String,
    pub expected_head: Option<String>,
    /// The pull request Milo recorded on `branch` and updates, by its provider id: the adapter reads that one by its id,
    /// whatever other pull requests a person opened from the branch, and refuses the write (`conflict`) before anything is
    /// sent unless it is open on `branch` at `expected_head`. None for a write that makes the branch's first pull request,
    /// which is refused while the branch shows any.
    pub expected_pull: Option<String>,
    pub changes: Vec<FileChange>,
    pub title: String,
    pub body: String,
    pub draft: bool,
}

/// One pull request whose source is a branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchPull {
    pub remote_id: String,
    /// Whether the connection's own identity, the account or role session Milo writes as, opened it.
    pub milo: bool,
}

/// One reviewer a review request names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reviewer {
    pub identity: String,
    pub display_name: String,
}

/// Asks for approvals from exactly these reviewers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewRequest {
    /// How many approvals are asked for.
    pub required: u32,
    pub reviewers: Vec<Reviewer>,
    /// Whether CodeCommit, which tells no reviewer of its rule, names them in a comment too.
    pub announce: bool,
}

/// A failing check's failure text as the provider reports it: unredacted and untrusted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CiFailure {
    pub name: String,
    pub text: String,
}

/// The Milo tier comment of a pull request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TierComment {
    pub id: String,
    pub body: String,
}

/// Milo's authority for a write, which is checked again right before the write is sent; a failure keeps it unsent. A closure
/// is one: `&|ctx: Ctx| async move { self.check(&ctx, run).await }`.
#[async_trait]
pub trait Authority: Send + Sync {
    /// Fails unless Milo may still make the write that runs under `ctx`.
    async fn check(&self, ctx: &Ctx) -> Result<()>;
}

#[async_trait]
impl<F, Fut> Authority for F
where
    F: Fn(Ctx) -> Fut + Send + Sync,
    Fut: Future<Output = Result<()>> + Send,
{
    async fn check(&self, ctx: &Ctx) -> Result<()> {
        self(ctx.clone()).await
    }
}

/// One source provider's adapter.
#[async_trait]
pub trait Port: Send + Sync {
    async fn probe(&self, ctx: &Ctx, target: Target<'_>, credential: &Credential) -> Result<ProbeResult>;

    async fn snapshot(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        sha: &str,
    ) -> Result<RuntimeSnapshot>;

    async fn pull(
        &self,
        ctx: &Ctx,
        target: Target<'_>,
        credential: &Credential,
        remote_id: &str,
    ) -> Result<RemotePull>;

    /// The branch's pull request; None when it has none.
    async fn find_pull(
        &self,
        ctx: &Ctx,
        target: Target<'_>,
        credential: &Credential,
        branch: &str,
    ) -> Result<Option<RemotePull>>;

    /// Every pull request, open or finished, whose source is `branch`. A read that cannot list them all fails.
    async fn branch_pulls(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        branch: &str,
    ) -> Result<Vec<BranchPull>>;

    /// The commit `branch` points to; None when the provider shows no such branch.
    async fn read_branch(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        branch: &str,
    ) -> Result<Option<String>>;

    /// Whether `commit` is `version` itself or in its history; None when the provider cannot say.
    async fn contains_commit(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        version: &str,
        commit: &str,
    ) -> Result<Option<bool>>;

    /// Whether an identity is one person who can reach the repository. It only reads.
    async fn verify_reviewer(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        identity: &str,
    ) -> Result<ReviewerCheck>;

    async fn publish(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        input: &PublishInput,
        authority: &dyn Authority,
    ) -> Result<RemotePull>;

    /// Runs the named required checks that failed on the pull request's head again where the provider supports it, and
    /// answers the names it ran again.
    async fn rerun_checks(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
        names: &[String],
        authority: &dyn Authority,
    ) -> Result<Vec<String>>;

    /// The failure text the provider reports for the named failing checks of the head.
    async fn ci_failures(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
        names: &[String],
    ) -> Result<Vec<CiFailure>>;

    /// Leaves exactly the label of `tier`, or none for None, among the Milo tier labels and keeps every other label. A
    /// provider without labels refuses with `not_ready`.
    async fn set_tier_label(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
        tier: Option<Tier>,
        authority: &dyn Authority,
    ) -> Result<()>;

    /// Creates the one Milo tier comment, or updates the one `comment_id` names, and answers its id.
    async fn upsert_tier_comment(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
        comment_id: Option<&str>,
        body: &str,
        authority: &dyn Authority,
    ) -> Result<String>;

    /// The reviews and commits of the pull request. `milo_heads` are heads Milo published, where a provider that walks the
    /// history stops.
    async fn review_state(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
        milo_heads: &[String],
    ) -> Result<PullReviewState>;

    async fn request_review(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
        request: &ReviewRequest,
        authority: &dyn Authority,
    ) -> Result<()>;

    async fn withdraw_review(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
        identities: &[String],
        authority: &dyn Authority,
    ) -> Result<()>;

    /// The Milo tier comment; None when there is none.
    async fn tier_comment(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
    ) -> Result<Option<TierComment>>;

    async fn merge(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
        required_ci: &[String],
        authority: &dyn Authority,
    ) -> Result<()>;

    async fn cancel_merge(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
        authority: &dyn Authority,
    ) -> Result<()>;

    /// Ends the pull request without merging it, so the factory canary leaves nothing behind: one already closed stays as
    /// it is, and a merged one is refused (`conflict`). Its source branch is then deleted while it still points at the pull
    /// request's head; a branch that moved past the head stays. Answers whether the branch is gone, now or since before.
    /// `authority` is checked right before each write. An adapter that cannot close is `not_ready`.
    async fn close_pull(
        &self,
        _ctx: &Ctx,
        _connection: &SourceConnection,
        _credential: &Credential,
        _pull: &RemotePull,
        _authority: &dyn Authority,
    ) -> Result<bool> {
        fail(Code::NotReady)
    }
}
