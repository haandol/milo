//! A source provider whose branch is at one version.

use async_trait::async_trait;
use base::Result;
use connectors::source::{
    Authority, BranchPull, CiFailure, Credential, Port, ProbeResult, PublishInput, ReviewRequest, ReviewerCheck,
    Target, TierComment,
};
use cruntime::RuntimeSnapshot;
use cstore::{Capabilities, CapabilitiesMergeStrategy, RemotePull, SourceConnection};
use ctx::Ctx;
use domain::PullReviewState;
use reviewtier::Tier;

/// Answers only a probe: the request services ask nothing else.
pub struct Provider {
    pub branch_sha: String,
}

#[async_trait]
impl Port for Provider {
    async fn probe(&self, _: &Ctx, target: Target<'_>, _: &Credential) -> Result<ProbeResult> {
        let repository = target.connection.repository.to_lowercase();
        Ok(ProbeResult {
            repository_id: format!("{}:fixture:{repository}", target.connection.provider),
            repository,
            branch_sha: self.branch_sha.clone(),
            clone_url: "https://example.test/repository.git".to_owned(),
            capabilities: Capabilities {
                checks: Some(true),
                merge: Some(true),
                merge_strategy: Some(CapabilitiesMergeStrategy::ProtectedHead),
                publish: Some(true),
                read: Some(true),
                reasons: Vec::new(),
                review: true.into(),
            },
            enforced_checks: vec!["test".to_owned()],
        })
    }

    async fn snapshot(&self, _: &Ctx, _: &SourceConnection, _: &Credential, _: &str) -> Result<RuntimeSnapshot> {
        unreachable!("a snapshot")
    }

    async fn pull(&self, _: &Ctx, _: Target<'_>, _: &Credential, _: &str) -> Result<RemotePull> {
        unreachable!("a pull request")
    }

    async fn find_pull(&self, _: &Ctx, _: Target<'_>, _: &Credential, _: &str) -> Result<Option<RemotePull>> {
        unreachable!("a pull request")
    }

    async fn branch_pulls(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &str,
    ) -> Result<Vec<BranchPull>> {
        unreachable!("the pull requests of a branch")
    }

    async fn read_branch(&self, _: &Ctx, _: &SourceConnection, _: &Credential, _: &str) -> Result<Option<String>> {
        unreachable!("a branch")
    }

    async fn contains_commit(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &str,
        _: &str,
    ) -> Result<Option<bool>> {
        unreachable!("a commit")
    }

    async fn verify_reviewer(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &str,
    ) -> Result<ReviewerCheck> {
        unreachable!("a reviewer")
    }

    async fn publish(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &PublishInput,
        _: &dyn Authority,
    ) -> Result<RemotePull> {
        unreachable!("a publication")
    }

    async fn rerun_checks(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &RemotePull,
        _: &[String],
        _: &dyn Authority,
    ) -> Result<Vec<String>> {
        unreachable!("a rerun")
    }

    async fn ci_failures(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &RemotePull,
        _: &[String],
    ) -> Result<Vec<CiFailure>> {
        unreachable!("CI failures")
    }

    async fn set_tier_label(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &RemotePull,
        _: Option<Tier>,
        _: &dyn Authority,
    ) -> Result<()> {
        unreachable!("a label")
    }

    async fn upsert_tier_comment(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &RemotePull,
        _: Option<&str>,
        _: &str,
        _: &dyn Authority,
    ) -> Result<String> {
        unreachable!("a comment")
    }

    async fn review_state(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &RemotePull,
        _: &[String],
    ) -> Result<PullReviewState> {
        unreachable!("a review state")
    }

    async fn request_review(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &RemotePull,
        _: &ReviewRequest,
        _: &dyn Authority,
    ) -> Result<()> {
        unreachable!("a review request")
    }

    async fn withdraw_review(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &RemotePull,
        _: &[String],
        _: &dyn Authority,
    ) -> Result<()> {
        unreachable!("a withdrawn review request")
    }

    async fn tier_comment(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &RemotePull,
    ) -> Result<Option<TierComment>> {
        unreachable!("a comment")
    }

    async fn merge(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &RemotePull,
        _: &[String],
        _: &dyn Authority,
    ) -> Result<()> {
        unreachable!("a merge")
    }

    async fn cancel_merge(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &RemotePull,
        _: &dyn Authority,
    ) -> Result<()> {
        unreachable!("a cancelled merge")
    }
}
