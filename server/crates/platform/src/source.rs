//! The source port as the features use it.

use std::sync::Arc;

use async_trait::async_trait;
use base::{Result, err};
use connectors::source::{
    Authority, BranchPull, CiFailure, Credential, Port, ProbeResult, PublishInput, ReviewRequest, ReviewerCheck,
    Target, TierComment,
};
use cruntime::{EEncoding, RuntimeSnapshot};
use cstore::{Profile, Project, RemotePull, SourceConnection};
use ctx::Ctx;
use domain::{Code, PullReviewState, ensure};
use reviewtier::Tier;
use serde::Serialize;
use store::Redactor;

use crate::StateStore;
use crate::state_store::stored;
use crate::texts::{any_text, map_texts};

/// Replaces the content of a snapshot file that holds a project credential.
pub const EXCLUDED_CONTENT_REASON: &str = "자격 증명과 일치하는 내용은 분석에서 제외합니다.";

/// A provider's adapter whose answers about repository content and pull requests are checked against the owning project's
/// credentials before they are kept or dispatched, and whose pull request reads judge exactly the project's current
/// required external CI, never a caller's list.
pub struct ContextSource {
    pub port: Arc<dyn Port>,
    pub store: Arc<dyn StateStore>,
}

impl ContextSource {
    async fn owner(&self, ctx: &Ctx, connection: &SourceConnection) -> Result<String> {
        self.store.secret_owner(ctx, &connection.credential_id).await
    }

    /// The external CI the project owning the connection requires now.
    async fn required_ci(&self, ctx: &Ctx, connection: &SourceConnection) -> Result<Vec<String>> {
        let owner = self.owner(ctx, connection).await?;
        let Some(project) = stored::<Project>(ctx, &*self.store, &owner).await? else { return Ok(Vec::new()) };
        let profile = stored::<Profile>(ctx, &*self.store, &project.profile_id).await?;
        Ok(profile.map(|profile| profile.required_ci).unwrap_or_default())
    }

    async fn safe_snapshot(&self, ctx: &Ctx, project: &str, snapshot: RuntimeSnapshot) -> Result<RuntimeSnapshot> {
        safe_snapshot(&self.store.redactor(ctx, project).await?, snapshot)
    }

    async fn safe_pull(&self, ctx: &Ctx, project: &str, pull: RemotePull) -> Result<RemotePull> {
        ensure_safe_url(&pull.url)?;
        redacted_pull(&self.store.redactor(ctx, project).await?, pull)
    }
}

/// Whether redaction leaves every text of the value as it is.
fn is_clean(redactor: &Redactor, value: &impl Serialize) -> Result<bool> {
    let value = jsjson::to_value(value)?;
    Ok(!any_text(&value, &mut |text| redactor.redact(text) != text))
}

/// Checks a provider's repository snapshot against the project's credentials. Source identity cannot be redacted into a
/// different file: a snapshot whose identity or file metadata holds a credential is `provider_unavailable`. Skip reasons
/// are redacted, and a file whose content (decoded when it is base64) holds one keeps no content and says why.
fn safe_snapshot(redactor: &Redactor, mut snapshot: RuntimeSnapshot) -> Result<RuntimeSnapshot> {
    let files = std::mem::take(&mut snapshot.files);
    ensure(is_clean(redactor, &snapshot)?, Code::ProviderUnavailable)?;
    for mut file in files {
        let (content, reason) = (file.content.take(), file.reason.take());
        ensure(is_clean(redactor, &file)?, Code::ProviderUnavailable)?;
        file.reason = reason.map(|reason| redactor.redact(&reason));
        if let Some(content) = content {
            let is_clean = if file.encoding == EEncoding::Base64 {
                let decoded = js::decode_base64(&content);
                let text = jsjson::decode_utf8(&decoded);
                redactor.redact(&text) == text
            } else {
                redactor.redact(&content) == content
            };
            if is_clean {
                file.content = Some(content);
            } else {
                file.reason = Some(EXCLUDED_CONTENT_REASON.to_owned());
            }
        }
        snapshot.files.push(file);
    }
    Ok(snapshot)
}

/// A pull request's URL must be HTTPS without credentials, and is `provider_unavailable` otherwise.
fn ensure_safe_url(url: &str) -> Result<()> {
    let url = uri::parse(url).ok().filter(|url| !url.scheme().is_empty() && url.opaque().is_empty());
    let url = url.ok_or_else(|| err!("a pull request URL that is not a URL"))?;
    let is_safe = url.scheme() == "https" && url.user().is_none_or(uri::UserInfo::is_empty);
    ensure(is_safe, Code::ProviderUnavailable)
}

/// A provider's pull request with every credential in its text redacted, which leaves it incomplete.
fn redacted_pull(redactor: &Redactor, pull: RemotePull) -> Result<RemotePull> {
    if is_clean(redactor, &pull)? {
        return Ok(pull);
    }
    let redacted = map_texts(jsjson::to_value(&pull)?, &mut |text| redactor.redact(text));
    Ok(RemotePull { complete: false, ..jsjson::from_value(redacted)? })
}

#[async_trait]
impl Port for ContextSource {
    async fn probe(&self, ctx: &Ctx, target: Target<'_>, credential: &Credential) -> Result<ProbeResult> {
        self.port.probe(ctx, target, credential).await
    }

    async fn snapshot(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        sha: &str,
    ) -> Result<RuntimeSnapshot> {
        let owner = self.owner(ctx, connection).await?;
        let snapshot = self.port.snapshot(ctx, connection, credential, sha).await?;
        self.safe_snapshot(ctx, &owner, snapshot).await
    }

    async fn pull(
        &self,
        ctx: &Ctx,
        target: Target<'_>,
        credential: &Credential,
        remote_id: &str,
    ) -> Result<RemotePull> {
        let connection = target.connection;
        let owner = self.owner(ctx, connection).await?;
        let required_ci = self.required_ci(ctx, connection).await?;
        let target = Target { connection, required_ci: &required_ci };
        let pull = self.port.pull(ctx, target, credential, remote_id).await?;
        self.safe_pull(ctx, &owner, pull).await
    }

    async fn find_pull(
        &self,
        ctx: &Ctx,
        target: Target<'_>,
        credential: &Credential,
        branch: &str,
    ) -> Result<Option<RemotePull>> {
        let connection = target.connection;
        let required_ci = self.required_ci(ctx, connection).await?;
        let target = Target { connection, required_ci: &required_ci };
        let Some(pull) = self.port.find_pull(ctx, target, credential, branch).await? else { return Ok(None) };
        let owner = self.owner(ctx, connection).await?;
        self.safe_pull(ctx, &owner, pull).await.map(Some)
    }

    async fn branch_pulls(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        branch: &str,
    ) -> Result<Vec<BranchPull>> {
        self.port.branch_pulls(ctx, connection, credential, branch).await
    }

    async fn read_branch(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        branch: &str,
    ) -> Result<Option<String>> {
        self.port.read_branch(ctx, connection, credential, branch).await
    }

    async fn contains_commit(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        version: &str,
        commit: &str,
    ) -> Result<Option<bool>> {
        self.port.contains_commit(ctx, connection, credential, version, commit).await
    }

    async fn verify_reviewer(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        identity: &str,
    ) -> Result<ReviewerCheck> {
        self.port.verify_reviewer(ctx, connection, credential, identity).await
    }

    async fn publish(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        input: &PublishInput,
        authority: &dyn Authority,
    ) -> Result<RemotePull> {
        let owner = self.owner(ctx, connection).await?;
        let pull = self.port.publish(ctx, connection, credential, input, authority).await?;
        self.safe_pull(ctx, &owner, pull).await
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
        self.port.rerun_checks(ctx, connection, credential, pull, names, authority).await
    }

    async fn ci_failures(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
        names: &[String],
    ) -> Result<Vec<CiFailure>> {
        self.port.ci_failures(ctx, connection, credential, pull, names).await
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
        self.port.set_tier_label(ctx, connection, credential, pull, tier, authority).await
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
        self.port.upsert_tier_comment(ctx, connection, credential, pull, comment_id, body, authority).await
    }

    async fn review_state(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
        milo_heads: &[String],
    ) -> Result<PullReviewState> {
        self.port.review_state(ctx, connection, credential, pull, milo_heads).await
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
        self.port.request_review(ctx, connection, credential, pull, request, authority).await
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
        self.port.withdraw_review(ctx, connection, credential, pull, identities, authority).await
    }

    async fn tier_comment(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
    ) -> Result<Option<TierComment>> {
        self.port.tier_comment(ctx, connection, credential, pull).await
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
        self.port.merge(ctx, connection, credential, pull, required_ci, authority).await
    }

    async fn cancel_merge(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
        authority: &dyn Authority,
    ) -> Result<()> {
        self.port.cancel_merge(ctx, connection, credential, pull, authority).await
    }

    async fn close_pull(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        credential: &Credential,
        pull: &RemotePull,
        authority: &dyn Authority,
    ) -> Result<bool> {
        self.port.close_pull(ctx, connection, credential, pull, authority).await
    }
}
