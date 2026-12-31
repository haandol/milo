use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use base::Result;
use cruntime::RuntimeSnapshot;
use cstore::{Provider, RemotePull, SourceConnection};
use ctx::Ctx;
use domain::{Code, PullReviewState};
use reviewtier::Tier;

use super::*;

/// Sends each connection to its provider's adapter. A provider without one is refused with `not_ready` before anything
/// is sent.
pub struct Providers {
    adapters: HashMap<Provider, Arc<dyn Port>>,
}

impl Providers {
    pub fn new(adapters: impl IntoIterator<Item = (Provider, Arc<dyn Port>)>) -> Providers {
        Providers { adapters: adapters.into_iter().collect() }
    }

    fn of(&self, connection: &SourceConnection) -> Result<&dyn Port> {
        let adapter = self.adapters.get(&connection.provider).ok_or(Code::NotReady)?;
        Ok(&**adapter)
    }
}

#[async_trait]
impl Port for Providers {
    async fn probe(&self, ctx: &Ctx, target: Target<'_>, credential: &Credential) -> Result<ProbeResult> {
        self.of(target.connection)?.probe(ctx, target, credential).await
    }

    async fn snapshot(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        sha: &str,
    ) -> Result<RuntimeSnapshot> {
        self.of(connection)?.snapshot(ctx, connection, credential, sha).await
    }

    async fn pull(
        &self,
        ctx: &Ctx,
        target: Target<'_>,
        credential: &Credential,
        remote_id: &str,
    ) -> Result<RemotePull> {
        self.of(target.connection)?.pull(ctx, target, credential, remote_id).await
    }

    async fn find_pull(
        &self,
        ctx: &Ctx,
        target: Target<'_>,
        credential: &Credential,
        branch: &str,
    ) -> Result<Option<RemotePull>> {
        self.of(target.connection)?.find_pull(ctx, target, credential, branch).await
    }

    async fn branch_pulls(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        branch: &str,
    ) -> Result<Vec<BranchPull>> {
        self.of(connection)?.branch_pulls(ctx, connection, credential, branch).await
    }

    async fn read_branch(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        branch: &str,
    ) -> Result<Option<String>> {
        self.of(connection)?.read_branch(ctx, connection, credential, branch).await
    }

    async fn contains_commit(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        version: &str,
        commit: &str,
    ) -> Result<Option<bool>> {
        self.of(connection)?.contains_commit(ctx, connection, credential, version, commit).await
    }

    async fn verify_reviewer(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        identity: &str,
    ) -> Result<ReviewerCheck> {
        self.of(connection)?.verify_reviewer(ctx, connection, credential, identity).await
    }

    async fn publish(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        input: &PublishInput,
        authority: &dyn Authority,
    ) -> Result<RemotePull> {
        self.of(connection)?.publish(ctx, connection, credential, input, authority).await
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
        self.of(connection)?.rerun_checks(ctx, connection, credential, pull, names, authority).await
    }

    async fn ci_failures(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
        names: &[String],
    ) -> Result<Vec<CiFailure>> {
        self.of(connection)?.ci_failures(ctx, connection, credential, pull, names).await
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
        self.of(connection)?.set_tier_label(ctx, connection, credential, pull, tier, authority).await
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
        let adapter = self.of(connection)?;
        adapter.upsert_tier_comment(ctx, connection, credential, pull, comment_id, body, authority).await
    }

    async fn review_state(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
        milo_heads: &[String],
    ) -> Result<PullReviewState> {
        self.of(connection)?.review_state(ctx, connection, credential, pull, milo_heads).await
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
        self.of(connection)?.request_review(ctx, connection, credential, pull, request, authority).await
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
        self.of(connection)?.withdraw_review(ctx, connection, credential, pull, identities, authority).await
    }

    async fn tier_comment(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
    ) -> Result<Option<TierComment>> {
        self.of(connection)?.tier_comment(ctx, connection, credential, pull).await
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
        self.of(connection)?.merge(ctx, connection, credential, pull, required_ci, authority).await
    }

    async fn cancel_merge(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
        authority: &dyn Authority,
    ) -> Result<()> {
        self.of(connection)?.cancel_merge(ctx, connection, credential, pull, authority).await
    }

    async fn close_pull(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
        authority: &dyn Authority,
    ) -> Result<bool> {
        self.of(connection)?.close_pull(ctx, connection, credential, pull, authority).await
    }
}
