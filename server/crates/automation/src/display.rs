//! What a pull request shows of its review tier on the provider: a label where the provider has them, and one comment.

use async_trait::async_trait;
use base::Result;
use connectors::source::Authority;
use cstore::{
    Nullable, OperationKind, ProjectReviewMode, ProjectStatus, Pull, PullTierJudgment, PullTierJudgmentStatus,
    PullTierLabel, RemotePull, Role, User,
};
use ctx::Ctx;
use domain::{Code, ensure};
use jsjson::{JsString, Value, format_number, obj};
use platform::{hash, hash_text};
use projects::{ExternalWrite, receipt_id, sequenced};
use records::Entry;
use review_domain::{
    Approvals, REVIEW_AGAIN, UNTIERED, invalidated_comment_body, is_written_again, tier_comment_body,
    untiered_comment_body,
};
use reviewtier::{is_tier_label, review_mode, tier_label_name};
use rules::approval;
use rules::source_providers::supports_labels;

use crate::automation::Automation;
use crate::record::Settles;
use crate::writes::{Connected, Named, Subject, remote_value};

/// A comment Milo writes on a pull request.
struct Comment<'a> {
    body: JsString,
    fingerprint: &'a str,
    /// What sets the write of the same body apart from an earlier one.
    version: &'a str,
    /// Whether it shows the current judgment's tier. Such a comment is written only while that judgment stands.
    shows: bool,
}

impl Automation {
    /// Shows the judged tier on the provider in display and apply: a label where supported and one comment.
    ///
    /// Labels outside Milo's tier namespace are kept; a tier label in it is replaced by Milo's judgment whoever attached
    /// it. In apply the comment also shows the approvals Milo requires and the qualified approvals it last counted for the
    /// head, and while no rule can hold the head (see [`Automation::unenforced`]), that the provider does not enforce them.
    /// A judgment that is not judged withdraws what Milo showed for an earlier state. Every write is keyed by the judgment
    /// it shows.
    pub(crate) async fn display(&self, ctx: &Ctx, actor: &User, pull: &Entry<Pull>) -> Result<()> {
        let project_id = &pull.value.project_id;
        let project = &self.context.project(ctx, &actor.id, project_id, Role::Contributor).await?;
        let Some(judgment) = judged(&pull.value) else {
            return self.invalidate_display(ctx, actor, &pull.value, REVIEW_AGAIN).await;
        };
        // Manual review shows the tier on Milo's screen only; anything an earlier mode showed is withdrawn.
        if review_mode(project) == ProjectReviewMode::Manual {
            return Box::pin(self.withdraw_disallowed(ctx, actor, &pull.value)).await;
        }
        ensure(self.is_current(ctx, pull).await?, Code::Conflict)?;
        let subject = Subject { actor, project, pull: &pull.value };
        if supports_labels(project.connection.provider) {
            self.show_label(ctx, subject, judgment).await?;
        }
        self.show_comment(ctx, subject, judgment).await
    }

    /// Leaves the judged tier's label as the one Milo tier label of the pull request.
    async fn show_label(&self, ctx: &Ctx, subject: Subject<'_>, judgment: &PullTierJudgment) -> Result<()> {
        let pull = subject.pull;
        let mut version = format_number(judgment.at);
        if pull.tier_label.get() == Some(&judgment.tier) {
            if is_labelled(&pull.remote, Some(judgment.tier)) {
                return Ok(());
            }
            // A tier label someone else attached or removed since is replaced by Milo's judgment. The write is keyed by the
            // pull request revision that observed it, so each such change is answered once.
            version = format!("{version}:{}", format_number(pull.revision));
        }
        self.label(ctx, subject, Some(judgment.tier), &judgment.fingerprint, &version).await
    }

    async fn show_comment(&self, ctx: &Ctx, subject: Subject<'_>, judgment: &PullTierJudgment) -> Result<()> {
        let Subject { project, pull, .. } = subject;
        let version = format_number(judgment.at);
        let applies = review_mode(project) == ProjectReviewMode::Apply;
        let approvals = applies.then(|| shown_approvals(pull, judgment));
        // A count can return to an earlier value on the same judgment, so its writes are keyed by the revision.
        let version = if applies { format!("{version}:{}", format_number(pull.revision)) } else { version };
        let notice = self.unenforced(ctx, project, pull).await?;
        let comment = Comment {
            body: tier_comment_body(judgment, approvals.as_ref(), notice),
            fingerprint: &judgment.fingerprint,
            version: &version,
            shows: true,
        };
        self.comment(ctx, subject, comment).await
    }

    /// Withdraws what Milo showed for an earlier state: its tier label is removed and its comment says that no tier
    /// applies, so an earlier tier never stands for code that was not reviewed.
    ///
    /// While no rule can hold the head (see [`Automation::unenforced`]), the comment says so as well. A pull request Milo
    /// has shown no tier on gets that notice alone (see [`Automation::show_untiered`]).
    pub(crate) async fn invalidate_display(
        &self,
        ctx: &Ctx,
        actor: &User,
        pull: &Pull,
        reason: &str,
    ) -> Result<()> {
        let project = &self.context.project(ctx, &actor.id, &pull.project_id, Role::Contributor).await?;
        self.release_tier_label(ctx, actor, pull).await?;
        let latest = self.pull(ctx, &pull.id).await?.value;
        // The judgment withdrawn here exempts no head.
        let unjudged = Pull { tier_judgment: Nullable::Null, ..latest.clone() };
        let notice = self.unenforced(ctx, project, &unjudged).await?;
        let subject = Subject { actor, project, pull: &latest };
        if latest.tier_comment.get().is_none_or(|comment| UNTIERED.contains(&comment.digest)) {
            return self.show_untiered(ctx, subject, notice).await;
        }
        let head = &latest.remote.head_sha;
        let comment = Comment {
            body: invalidated_comment_body(reason, notice),
            fingerprint: &hash(obj! {
                "invalidated" => &pull.id,
                "head" => head,
                "revision" => latest.revision,
            }),
            version: &format_number(latest.revision),
            shows: false,
        };
        self.comment(ctx, subject, comment).await
    }

    /// Shows why the provider enforces no approvals for the head on a pull request Milo has shown no tier on.
    ///
    /// Without a Milo comment, one naming no tier is written only while the notice applies, and once it no longer does, that
    /// comment is written again without it. Nothing is written while the project is not active.
    async fn show_untiered(&self, ctx: &Ctx, subject: Subject<'_>, notice: Option<&str>) -> Result<()> {
        let Subject { project, pull, .. } = subject;
        let is_commented = pull.tier_comment.is_value();
        if (!is_commented && notice.is_none()) || project.status != ProjectStatus::Active {
            return Ok(());
        }
        let body = untiered_comment_body(notice);
        let fingerprint = hash(obj! { "untiered" => &pull.id, "body" => body.clone() });
        let comment = Comment { body, fingerprint: &fingerprint, version: "untiered", shows: false };
        self.comment(ctx, subject, comment).await
    }

    /// Writes the one Milo tier comment of the pull request, receipted under its digest and version and read back. A comment
    /// Milo records with the same digest is left as it is.
    async fn comment(&self, ctx: &Ctx, subject: Subject<'_>, comment: Comment<'_>) -> Result<()> {
        let Subject { actor, project, pull } = subject;
        let Comment { body, fingerprint, version, shows } = comment;
        let digest = &hash_text(&body);
        let recorded = pull.tier_comment.get();
        if recorded.is_some_and(|recorded| recorded.digest == *digest) {
            return Ok(());
        }
        let connected = &self.connect(ctx, project, pull).await?;
        let kind = OperationKind::TierComment;
        let base = format!("{}:{digest}:{version}", pull.id);
        let key = &sequenced(ctx, &self.context, &project.id, kind, &base).await?;
        let tier_write = &obj! { "kind" => kind.as_str(), "digest" => digest, "shows" => shows };
        let write = CommentWrite {
            connected,
            actor,
            body: &body.well_formed(),
            digest,
            shows,
            is_again: is_written_again(key),
            recorded: recorded.map(|recorded| recorded.id.as_str()),
        };
        let named = Named { actor, kind, key, fingerprint, tier_write: Some(tier_write) };
        let id = connected.perform(ctx, named, &write).await?;
        let changes = obj! { "tierComment" => obj! { "id" => id, "digest" => digest, "shows" => shows } };
        let receipt = receipt_id(&project.id, kind, key);
        self.record_settling(ctx, &pull.id, changes, Settles { receipt: Some(&receipt), rule: None }).await
    }

    /// Leaves exactly the label of the tier, or none for None, among the Milo tier labels of the pull request, receipted
    /// under its head, tier and version and read back. A tier's label is written only while the judgment it shows stands.
    async fn label(
        &self,
        ctx: &Ctx,
        subject: Subject<'_>,
        tier: Option<PullTierLabel>,
        fingerprint: &str,
        version: &str,
    ) -> Result<()> {
        let Subject { actor, project, pull } = subject;
        let connected = &self.connect(ctx, project, pull).await?;
        let kind = OperationKind::TierLabel;
        let name = tier.map_or("none", |tier| tier.as_str());
        let base = format!("{}:{}:{name}:{version}", pull.id, pull.remote.head_sha);
        let key = &sequenced(ctx, &self.context, &project.id, kind, &base).await?;
        let tier_write = tier.map(|tier| obj! { "kind" => kind.as_str(), "tier" => tier.as_str() });
        let named = Named { actor, kind, key, fingerprint, tier_write: tier_write.as_ref() };
        let write = LabelWrite { connected, actor, tier, is_again: is_written_again(key) };
        connected.perform(ctx, named, &write).await?;
        let changes = obj! { "tierLabel" => Value::or_null(tier.map(|tier| tier.as_str())) };
        let receipt = receipt_id(&project.id, kind, key);
        self.record_settling(ctx, &pull.id, changes, Settles { receipt: Some(&receipt), rule: None }).await
    }

    /// Removes the tier label Milo confirmed for an earlier diff. A provider without labels has none to remove.
    pub async fn release_tier_label(&self, ctx: &Ctx, actor: &User, pull: &Pull) -> Result<()> {
        if !pull.tier_label.is_value() {
            return Ok(());
        }
        let project = &self.context.project(ctx, &actor.id, &pull.project_id, Role::Contributor).await?;
        if !supports_labels(project.connection.provider) {
            return Ok(());
        }
        let fingerprint = hash(obj! { "release" => &pull.id, "head" => &pull.remote.head_sha });
        let subject = Subject { actor, project, pull };
        self.label(ctx, subject, None, &fingerprint, &format_number(pull.revision)).await
    }
}

/// The judgment of a pull request that has a tier; None while it has none or its review stopped.
pub(crate) fn judged(pull: &Pull) -> Option<&PullTierJudgment> {
    pull.tier_judgment.get().filter(|judgment| judgment.status == PullTierJudgmentStatus::Judged)
}

/// The approvals a judged pull request needs, with those Milo last counted for its head against that many.
fn shown_approvals(pull: &Pull, judgment: &PullTierJudgment) -> Approvals {
    let required = approval::required(judgment.required_approvals, &pull.remote);
    let counted = pull.approvals.get();
    let counted = counted.filter(|count| count.head_sha == pull.remote.head_sha && count.required == required);
    Approvals { required, approved: counted.map(|count| count.approvers.len() as f64) }
}

/// Whether the tier's label, or none for None, is all there is of Milo's tier labels on the pull request.
fn is_labelled(remote: &RemotePull, tier: Option<PullTierLabel>) -> bool {
    let mut owned = remote.labels.iter().filter(|label| is_tier_label(label));
    match tier.map(tier_label_name) {
        Some(name) => owned.next() == Some(&name) && owned.next().is_none(),
        None => owned.next().is_none(),
    }
}

/// Writes Milo's tier comment; its outcome is the comment's id.
struct CommentWrite<'a> {
    connected: &'a Connected<'a>,
    actor: &'a User,
    body: &'a str,
    digest: &'a str,
    shows: bool,
    /// Whether an earlier write of the same comment was confirmed: it is written again only if it is no longer there.
    is_again: bool,
    /// The id of the comment Milo recorded.
    recorded: Option<&'a str>,
}

#[async_trait]
impl ExternalWrite for CommentWrite<'_> {
    type Outcome = String;

    async fn guard(&self, ctx: &Ctx) -> Result<()> {
        self.connected.writable_project(ctx, self.actor).await?;
        if self.shows { self.connected.ensure_judgment_stands(ctx).await } else { Ok(()) }
    }

    async fn send(&self, ctx: &Ctx, authority: &dyn Authority) -> Result<String> {
        if self.is_again
            && let Some(shown) = self.read_back(ctx).await?
        {
            return Ok(shown);
        }
        let Connected { project, pull, source, credential, .. } = self.connected;
        let existing = match self.recorded {
            Some(id) => Some(id.to_owned()),
            None => self.connected.tier_comment(ctx).await?.map(|comment| comment.id),
        };
        let connection = &project.connection;
        let existing = existing.as_deref();
        source
            .upsert_tier_comment(ctx, connection, credential, &pull.remote, existing, self.body, authority)
            .await?;
        Ok(self.read_back(ctx).await?.ok_or(Code::OutcomeUnknown)?)
    }

    async fn read_back(&self, ctx: &Ctx) -> Result<Option<String>> {
        let shown = self.connected.tier_comment(ctx).await?;
        Ok(shown.filter(|comment| hash_text(&comment.body) == self.digest).map(|comment| comment.id))
    }

    fn kept(&self, id: &String) -> Value {
        id.into()
    }
}

/// Leaves a tier's label, or none, among Milo's tier labels; its outcome is the pull request that shows it.
struct LabelWrite<'a> {
    connected: &'a Connected<'a>,
    actor: &'a User,
    tier: Option<PullTierLabel>,
    /// Whether an earlier write of the same label was confirmed: it is written again only if it is no longer there.
    is_again: bool,
}

#[async_trait]
impl ExternalWrite for LabelWrite<'_> {
    type Outcome = RemotePull;

    async fn guard(&self, ctx: &Ctx) -> Result<()> {
        self.connected.writable_project(ctx, self.actor).await?;
        if self.tier.is_some() { self.connected.ensure_judgment_stands(ctx).await } else { Ok(()) }
    }

    async fn send(&self, ctx: &Ctx, authority: &dyn Authority) -> Result<RemotePull> {
        if self.is_again
            && let Some(shown) = self.read_back(ctx).await?
        {
            return Ok(shown);
        }
        let Connected { project, pull, source, credential, .. } = self.connected;
        source.set_tier_label(ctx, &project.connection, credential, &pull.remote, self.tier, authority).await?;
        Ok(self.read_back(ctx).await?.ok_or(Code::OutcomeUnknown)?)
    }

    async fn read_back(&self, ctx: &Ctx) -> Result<Option<RemotePull>> {
        let remote = self.connected.remote(ctx).await?;
        Ok(Some(remote).filter(|remote| is_labelled(remote, self.tier)))
    }

    fn kept(&self, remote: &RemotePull) -> Value {
        remote_value(remote)
    }
}
