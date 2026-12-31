use async_trait::async_trait;
use aws_smithy_runtime_api::client::http::SharedHttpClient;
use awsconf::{ProvideCredentials, SharedCredentialsProvider};
use base::Result;
use connectors::source::{
    Authority, BranchPull, CiFailure, Credential, Port, ProbeResult, PublishInput, ReviewRequest, ReviewerCheck,
    Target, TierComment, is_digits, is_milo_branch,
};
use cruntime::RuntimeSnapshot;
use cstore::{RemotePull, SourceConnection};
use ctx::Ctx;
use domain::{Code, PullReviewState, ensure, fail};
use reviewtier::{TIER_COMMENT_MARKER, Tier};

use crate::reviewers::{Named, named};
use crate::session::is_commit_id;

/// The CodeCommit adapter. Each operation checks its input, assumes the connection's role and then calls AWS with the
/// session's own short-lived keys.
pub struct Source {
    pub(crate) allowed_origins: Vec<String>,
    pub(crate) credentials: SharedCredentialsProvider,
    pub(crate) http_client: SharedHttpClient,
}

impl Source {
    /// `allowed_origins` are the endpoints the operator allowed: CodeCommit's, on which connections may be, and those of
    /// CodeBuild and IAM, without which CI and the access of reviewers stay unknown. `credentials` are the server's own,
    /// which only assume the roles of connections. They are kept while they are valid; a failure to get them is not.
    pub fn new(
        allowed_origins: Vec<String>,
        credentials: impl ProvideCredentials + 'static,
        http_client: SharedHttpClient,
    ) -> Source {
        Source { allowed_origins, credentials: awsconf::kept(credentials), http_client }
    }
}

#[async_trait]
impl Port for Source {
    async fn probe(&self, ctx: &Ctx, target: Target<'_>, credential: &Credential) -> Result<ProbeResult> {
        self.open(ctx, target, credential).await?.probe(ctx).await
    }

    async fn snapshot(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        sha: &str,
    ) -> Result<RuntimeSnapshot> {
        ensure(is_commit_id(sha), Code::InvalidInput)?;
        self.open(ctx, connection.into(), credential).await?.snapshot(ctx, sha).await
    }

    async fn pull(
        &self,
        ctx: &Ctx,
        target: Target<'_>,
        credential: &Credential,
        remote_id: &str,
    ) -> Result<RemotePull> {
        ensure(is_digits(remote_id), Code::InvalidInput)?;
        self.open(ctx, target, credential).await?.read_pull(ctx, remote_id).await
    }

    async fn find_pull(
        &self,
        ctx: &Ctx,
        target: Target<'_>,
        credential: &Credential,
        branch: &str,
    ) -> Result<Option<RemotePull>> {
        let session = self.open(ctx, target, credential).await?;
        match session.newest_pull(ctx, branch).await? {
            Some(id) => session.read_pull(ctx, &id).await.map(Some),
            None => Ok(None),
        }
    }

    async fn branch_pulls(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        branch: &str,
    ) -> Result<Vec<BranchPull>> {
        self.open(ctx, connection.into(), credential).await?.branch_pulls(ctx, branch).await
    }

    async fn read_branch(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        branch: &str,
    ) -> Result<Option<String>> {
        self.open(ctx, connection.into(), credential).await?.branch_head(ctx, branch).await
    }

    async fn contains_commit(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        version: &str,
        commit: &str,
    ) -> Result<Option<bool>> {
        ensure(is_commit_id(version) && is_commit_id(commit), Code::InvalidInput)?;
        if version == commit {
            return Ok(Some(true));
        }
        self.open(ctx, connection.into(), credential).await?.contains_commit(ctx, version, commit).await
    }

    async fn verify_reviewer(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        identity: &str,
    ) -> Result<ReviewerCheck> {
        match named(identity)? {
            Named::Refused(check) => Ok(check),
            Named::Candidate(candidate) => {
                self.open(ctx, connection.into(), credential).await?.verify_reviewer(ctx, &candidate).await
            }
        }
    }

    async fn publish(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        input: &PublishInput,
        authority: &dyn Authority,
    ) -> Result<RemotePull> {
        let named = is_milo_branch(&input.branch)
            && is_commit_id(&input.base_sha)
            && input.expected_pull.as_deref().is_none_or(is_digits);
        ensure(named, Code::InvalidInput)?;
        self.open(ctx, connection.into(), credential).await?.publish(ctx, input, authority).await
    }

    async fn rerun_checks(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
        names: &[String],
        authority: &dyn Authority,
    ) -> Result<Vec<String>> {
        ensure(is_commit_id(&pull.head_sha), Code::InvalidInput)?;
        self.open(ctx, connection.into(), credential).await?.rerun_checks(ctx, pull, names, authority).await
    }

    async fn ci_failures(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
        names: &[String],
    ) -> Result<Vec<CiFailure>> {
        if !is_commit_id(&pull.head_sha) {
            return Ok(Vec::new());
        }
        Ok(self.open(ctx, connection.into(), credential).await?.ci_failures(ctx, pull, names).await)
    }

    /// CodeCommit has no labels: the tier is shown in the comment alone.
    async fn set_tier_label(
        &self,
        _ctx: &Ctx,
        _connection: &SourceConnection,
        _credential: &Credential,
        _pull: &RemotePull,
        _tier: Option<Tier>,
        _authority: &dyn Authority,
    ) -> Result<()> {
        fail(Code::NotReady)
    }

    async fn upsert_tier_comment(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
        comment_id: Option<&str>,
        body: &str,
        authority: &dyn Authority,
    ) -> Result<String> {
        ensure(body.contains(TIER_COMMENT_MARKER), Code::InvalidInput)?;
        let session = self.open(ctx, connection.into(), credential).await?;
        session.upsert_tier_comment(ctx, pull, comment_id, body, authority).await
    }

    async fn review_state(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
        milo_heads: &[String],
    ) -> Result<PullReviewState> {
        let session = self.open(ctx, connection.into(), credential).await?;
        session.review_state(ctx, &pull.remote_id, milo_heads).await
    }

    async fn request_review(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
        request: &ReviewRequest,
        authority: &dyn Authority,
    ) -> Result<()> {
        // A rule with fewer reviewers than its count cannot be met, which keeps a raised count in force while too few
        // people qualify. A rule without reviewers would take anyone's approval, so it is refused.
        ensure(request.required == 0 || !request.reviewers.is_empty(), Code::InvalidInput)?;
        self.open(ctx, connection.into(), credential).await?.request_review(ctx, pull, request, authority).await
    }

    /// Milo's approval rule is the review request of a CodeCommit pull request, so it is removed as a whole.
    async fn withdraw_review(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
        _identities: &[String],
        authority: &dyn Authority,
    ) -> Result<()> {
        let nobody = ReviewRequest { required: 0, reviewers: Vec::new(), announce: false };
        self.request_review(ctx, connection, credential, pull, &nobody, authority).await
    }

    async fn tier_comment(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
    ) -> Result<Option<TierComment>> {
        self.open(ctx, connection.into(), credential).await?.tier_comment(ctx, &pull.remote_id).await
    }

    async fn merge(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
        required_ci: &[String],
        authority: &dyn Authority,
    ) -> Result<()> {
        ensure(pull.base_branch == connection.branch, Code::Conflict)?;
        self.open(ctx, Target { connection, required_ci }, credential).await?.merge(ctx, pull, authority).await
    }

    /// CodeCommit has no merge queue, so there is nothing to cancel.
    async fn cancel_merge(
        &self,
        _ctx: &Ctx,
        _connection: &SourceConnection,
        _credential: &Credential,
        _pull: &RemotePull,
        _authority: &dyn Authority,
    ) -> Result<()> {
        Ok(())
    }

    async fn close_pull(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
        authority: &dyn Authority,
    ) -> Result<bool> {
        self.open(ctx, connection.into(), credential).await?.close_pull(ctx, pull, authority).await
    }
}
