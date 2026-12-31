//! The source adapter for GitHub and GitLab: their REST APIs for everything but snapshots and pushes, which go through
//! git.
//!
//! It establishes each capability from the provider's own answers, reads pull requests (merge requests) with their
//! files, checks, approvals and comments, and writes only after Milo's authority is checked again right before the
//! request. A provider's text never leaves as a failure; only fixed categories do.

mod api;
mod branches;
mod checks;
mod comments;
mod merge;
mod probe;
mod publish;
mod pull;
mod reviews;
mod tiers;

use std::sync::Arc;

use async_trait::async_trait;
use base::Result;
use connectors::providerhttp::Client;
use connectors::source::{
    Authority, BranchPull, CiFailure, Credential, Port, ProbeResult, PublishInput, ReviewRequest, ReviewerCheck,
    Target, TierComment,
};
use cruntime::RuntimeSnapshot;
use cstore::{RemotePull, SourceConnection};
use ctx::Ctx;
use domain::PullReviewState;
use git::Repository;
use reviewtier::Tier;

use api::Api;
pub use checks::check_run_status;

/// Reads and writes GitHub and GitLab repositories.
pub struct Connector {
    http: Arc<Client>,
    git: Repository,
}

impl Connector {
    /// A connector that sends provider requests through `http` and fetches and pushes through `git`.
    pub fn new(http: Arc<Client>, git: Repository) -> Connector {
        Connector { http, git }
    }

    fn api<'a>(&'a self, ctx: &'a Ctx, connection: &'a SourceConnection, credential: &'a Credential) -> Api<'a> {
        Api { http: &self.http, ctx, connection, credential }
    }
}

#[async_trait]
impl Port for Connector {
    async fn probe(&self, ctx: &Ctx, target: Target<'_>, credential: &Credential) -> Result<ProbeResult> {
        self.api(ctx, target.connection, credential).probe().await
    }

    async fn snapshot(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        sha: &str,
    ) -> Result<RuntimeSnapshot> {
        self.git.snapshot(ctx, connection, credential, sha).await
    }

    async fn pull(
        &self,
        ctx: &Ctx,
        target: Target<'_>,
        credential: &Credential,
        remote_id: &str,
    ) -> Result<RemotePull> {
        self.api(ctx, target.connection, credential).pull(remote_id).await
    }

    async fn find_pull(
        &self,
        ctx: &Ctx,
        target: Target<'_>,
        credential: &Credential,
        branch: &str,
    ) -> Result<Option<RemotePull>> {
        self.api(ctx, target.connection, credential).find_pull(branch).await
    }

    async fn branch_pulls(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        branch: &str,
    ) -> Result<Vec<BranchPull>> {
        self.api(ctx, connection, credential).branch_pulls(branch).await
    }

    async fn read_branch(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        branch: &str,
    ) -> Result<Option<String>> {
        self.api(ctx, connection, credential).read_branch(branch).await
    }

    async fn contains_commit(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        version: &str,
        commit: &str,
    ) -> Result<Option<bool>> {
        self.api(ctx, connection, credential).contains_commit(version, commit).await
    }

    async fn verify_reviewer(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        identity: &str,
    ) -> Result<ReviewerCheck> {
        self.api(ctx, connection, credential).verify_reviewer(identity).await
    }

    async fn publish(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        input: &PublishInput,
        authority: &dyn Authority,
    ) -> Result<RemotePull> {
        self.api(ctx, connection, credential).publish(&self.git, input, authority).await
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
        self.api(ctx, connection, credential).rerun_checks(pull, names, authority).await
    }

    async fn ci_failures(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
        names: &[String],
    ) -> Result<Vec<CiFailure>> {
        self.api(ctx, connection, credential).ci_failures(pull, names).await
    }

    async fn set_tier_label(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
        tier: Option<Tier>,
        authority: &dyn Authority,
    ) -> Result<()> {
        self.api(ctx, connection, credential).set_tier_label(pull, tier, authority).await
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
        self.api(ctx, connection, credential).upsert_tier_comment(pull, comment_id, body, authority).await
    }

    async fn review_state(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
        _milo_heads: &[String],
    ) -> Result<PullReviewState> {
        self.api(ctx, connection, credential).review_state(pull).await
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
        self.api(ctx, connection, credential).request_review(pull, request, authority).await
    }

    async fn withdraw_review(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
        identities: &[String],
        authority: &dyn Authority,
    ) -> Result<()> {
        self.api(ctx, connection, credential).withdraw_review(pull, identities, authority).await
    }

    async fn tier_comment(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
    ) -> Result<Option<TierComment>> {
        self.api(ctx, connection, credential).tier_comment(pull).await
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
        self.api(ctx, connection, credential).merge(pull, required_ci, authority).await
    }

    async fn cancel_merge(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
        authority: &dyn Authority,
    ) -> Result<()> {
        self.api(ctx, connection, credential).cancel_merge(pull, authority).await
    }

    async fn close_pull(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
        authority: &dyn Authority,
    ) -> Result<bool> {
        self.api(ctx, connection, credential).close_pull(pull, authority).await
    }
}
