use std::sync::{Mutex, PoisonError};

use async_trait::async_trait;
use base::Result;
use connectors::source::{
    Authority, BranchPull, CiFailure, Credential, Port, ProbeResult, PublishInput, ReviewRequest, ReviewerCheck,
    Target, TierComment,
};
use cruntime::RuntimeSnapshot;
use cstore::{Capabilities, CapabilitiesMergeStrategy, RemotePull, SourceConnection};
use ctx::Ctx;
use domain::{Code, PullReviewState, fail};
use reviewtier::Tier;

/// The head of the default branch of every repository.
const BASE: &str = "cae662172fd450bb0cd710a769079c05bfc5d8e3";

/// A source provider where every repository exists, Milo may do everything, and every identity is one person with access.
/// No repository has a branch or a pull request of Milo's, and what no route needs is unavailable.
#[derive(Default)]
pub struct Repositories {
    verified: Mutex<Vec<String>>,
}

impl Repositories {
    /// The identities that were verified, in order.
    pub fn verified(&self) -> Vec<String> {
        self.verified.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

fn unavailable<T>() -> Result<T> {
    fail(Code::ProviderUnavailable)
}

#[async_trait]
impl Port for Repositories {
    async fn probe(&self, _: &Ctx, target: Target<'_>, _: &Credential) -> Result<ProbeResult> {
        let repository = target.connection.repository.to_lowercase();
        Ok(ProbeResult {
            repository_id: format!("{}:fixture:{repository}", target.connection.provider),
            repository,
            branch_sha: BASE.to_owned(),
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

    async fn verify_reviewer(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        identity: &str,
    ) -> Result<ReviewerCheck> {
        self.verified.lock().unwrap_or_else(PoisonError::into_inner).push(identity.to_owned());
        let name = identity.trim();
        Ok(ReviewerCheck {
            identity: format!("user:{}", name.to_lowercase()),
            display_name: name.to_owned(),
            person: Some(true),
            access: Some(true),
            reasons: Vec::new(),
        })
    }

    async fn find_pull(&self, _: &Ctx, _: Target<'_>, _: &Credential, _: &str) -> Result<Option<RemotePull>> {
        Ok(None)
    }

    async fn read_branch(&self, _: &Ctx, _: &SourceConnection, _: &Credential, _: &str) -> Result<Option<String>> {
        Ok(None)
    }

    async fn contains_commit(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &str,
        _: &str,
    ) -> Result<Option<bool>> {
        Ok(None)
    }

    async fn tier_comment(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &RemotePull,
    ) -> Result<Option<TierComment>> {
        Ok(None)
    }

    async fn snapshot(&self, _: &Ctx, _: &SourceConnection, _: &Credential, _: &str) -> Result<RuntimeSnapshot> {
        unavailable()
    }

    async fn pull(&self, _: &Ctx, _: Target<'_>, _: &Credential, _: &str) -> Result<RemotePull> {
        unavailable()
    }

    async fn branch_pulls(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &str,
    ) -> Result<Vec<BranchPull>> {
        unavailable()
    }

    async fn publish(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &PublishInput,
        _: &dyn Authority,
    ) -> Result<RemotePull> {
        unavailable()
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
        unavailable()
    }

    async fn ci_failures(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &RemotePull,
        _: &[String],
    ) -> Result<Vec<CiFailure>> {
        unavailable()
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
        unavailable()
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
        unavailable()
    }

    async fn review_state(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &RemotePull,
        _: &[String],
    ) -> Result<PullReviewState> {
        unavailable()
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
        unavailable()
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
        unavailable()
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
        unavailable()
    }

    async fn cancel_merge(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &RemotePull,
        _: &dyn Authority,
    ) -> Result<()> {
        unavailable()
    }
}
