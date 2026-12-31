//! A source provider and a runner that answer as told and record what they were asked.

use std::sync::{Mutex, MutexGuard};

use async_trait::async_trait;
use base::Result;
use connectors::source::{
    Authority, BranchPull, CiFailure, Credential, Port, ProbeResult, PublishInput, ReviewRequest, ReviewerCheck,
    Target, TierComment,
};
use cruntime::RuntimeSnapshot;
use cstore::{RemotePull, SourceConnection};
use ctx::Ctx;
use domain::{Code, PullReviewState, fail};
use reviewtier::Tier;

#[derive(Default)]
pub struct Provider {
    /// What it answers; None fails.
    pub probe: Option<Result<ProbeResult>>,
    /// What happens elsewhere while it probes.
    pub meanwhile: Option<Box<dyn Fn() + Send + Sync>>,
    pub snapshot: Option<RuntimeSnapshot>,
    pub pull: Mutex<Option<RemotePull>>,
    pub asked: Mutex<Asked>,
}

#[derive(Default)]
pub struct Asked {
    /// The operations, in order, each with its arguments.
    pub calls: Vec<String>,
    pub connections: Vec<SourceConnection>,
    pub required_ci: Vec<Vec<String>>,
    pub tokens: Vec<String>,
}

impl Provider {
    pub fn asked(&self) -> MutexGuard<'_, Asked> {
        self.asked.lock().unwrap()
    }

    fn call(&self, connection: &SourceConnection, credential: &Credential, call: String) {
        let mut asked = self.asked();
        asked.calls.push(call);
        asked.connections.push(connection.clone());
        asked.tokens.push(credential.token.clone());
    }

    fn call_target(&self, target: Target<'_>, credential: &Credential, call: String) {
        self.call(target.connection, credential, call);
        self.asked().required_ci.push(target.required_ci.to_vec());
    }

    fn pull(&self) -> Option<RemotePull> {
        self.pull.lock().unwrap().clone()
    }
}

#[async_trait]
impl Port for Provider {
    async fn probe(&self, _: &Ctx, target: Target<'_>, credential: &Credential) -> Result<ProbeResult> {
        self.call_target(target, credential, "probe".to_owned());
        if let Some(meanwhile) = &self.meanwhile {
            meanwhile();
        }
        self.probe.clone().expect("the test answers a probe")
    }

    async fn snapshot(
        &self,
        _: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        sha: &str,
    ) -> Result<RuntimeSnapshot> {
        self.call(connection, credential, format!("snapshot {sha}"));
        Ok(self.snapshot.clone().expect("the test answers a snapshot"))
    }

    async fn pull(&self, _: &Ctx, target: Target<'_>, credential: &Credential, id: &str) -> Result<RemotePull> {
        self.call_target(target, credential, format!("pull {id}"));
        Ok(Provider::pull(self).ok_or(Code::NotFound)?)
    }

    async fn find_pull(
        &self,
        _: &Ctx,
        target: Target<'_>,
        credential: &Credential,
        branch: &str,
    ) -> Result<Option<RemotePull>> {
        self.call_target(target, credential, format!("find_pull {branch}"));
        Ok(Provider::pull(self))
    }

    async fn branch_pulls(
        &self,
        _: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        branch: &str,
    ) -> Result<Vec<BranchPull>> {
        self.call(connection, credential, format!("branch_pulls {branch}"));
        Ok(vec![BranchPull { remote_id: "7".to_owned(), milo: true }])
    }

    async fn read_branch(
        &self,
        _: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        branch: &str,
    ) -> Result<Option<String>> {
        self.call(connection, credential, format!("read_branch {branch}"));
        Ok(Some("head".to_owned()))
    }

    async fn contains_commit(
        &self,
        _: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        version: &str,
        commit: &str,
    ) -> Result<Option<bool>> {
        self.call(connection, credential, format!("contains_commit {version} {commit}"));
        Ok(Some(true))
    }

    async fn verify_reviewer(
        &self,
        _: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        identity: &str,
    ) -> Result<ReviewerCheck> {
        self.call(connection, credential, format!("verify_reviewer {identity}"));
        Ok(ReviewerCheck { identity: identity.to_owned(), ..ReviewerCheck::default() })
    }

    async fn publish(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        input: &PublishInput,
        authority: &dyn Authority,
    ) -> Result<RemotePull> {
        self.call(connection, credential, format!("publish {}", input.branch));
        authority.check(ctx).await?;
        Ok(Provider::pull(self).ok_or(Code::NotFound)?)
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
        self.call(connection, credential, format!("rerun_checks {} {}", pull.remote_id, names.join(",")));
        authority.check(ctx).await?;
        Ok(names.to_vec())
    }

    async fn ci_failures(
        &self,
        _: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
        names: &[String],
    ) -> Result<Vec<CiFailure>> {
        self.call(connection, credential, format!("ci_failures {} {}", pull.remote_id, names.join(",")));
        Ok(vec![CiFailure { name: "test".to_owned(), text: "failed".to_owned() }])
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
        self.call(connection, credential, format!("set_tier_label {} {tier:?}", pull.remote_id));
        authority.check(ctx).await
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
        self.call(connection, credential, format!("upsert_tier_comment {} {comment_id:?} {body}", pull.remote_id));
        authority.check(ctx).await?;
        Ok("comment-1".to_owned())
    }

    async fn review_state(
        &self,
        _: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
        milo_heads: &[String],
    ) -> Result<PullReviewState> {
        self.call(connection, credential, format!("review_state {} {}", pull.remote_id, milo_heads.join(",")));
        fail(Code::NotReady)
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
        self.call(connection, credential, format!("request_review {} {}", pull.remote_id, request.required));
        authority.check(ctx).await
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
        self.call(connection, credential, format!("withdraw_review {} {}", pull.remote_id, identities.join(",")));
        authority.check(ctx).await
    }

    async fn tier_comment(
        &self,
        _: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
    ) -> Result<Option<TierComment>> {
        self.call(connection, credential, format!("tier_comment {}", pull.remote_id));
        Ok(None)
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
        self.call(connection, credential, format!("merge {} {}", pull.remote_id, required_ci.join(",")));
        authority.check(ctx).await
    }

    async fn cancel_merge(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
        authority: &dyn Authority,
    ) -> Result<()> {
        self.call(connection, credential, format!("cancel_merge {}", pull.remote_id));
        authority.check(ctx).await
    }

    async fn close_pull(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
        authority: &dyn Authority,
    ) -> Result<bool> {
        self.call(connection, credential, format!("close_pull {}", pull.remote_id));
        authority.check(ctx).await?;
        Ok(true)
    }
}
