//! How what Milo asked for or showed on a pull request is taken back.

use async_trait::async_trait;
use base::Result;
use connectors::source::{Authority, ReviewRequest};
use cstore::{OperationKind, ProjectReviewMode, Provider, Pull, PullTierJudgment, Role, User};
use ctx::Ctx;
use domain::{Code, PullReviewState, ensure};
use jsjson::{Value, format_number, obj};
use platform::hash;
use projects::{ExternalWrite, sequenced};
use records::listed;
use review_domain::{MANUAL_ONLY, holds_tier_writes};
use reviewtier::review_mode;

use crate::approvals::provider_identities;
use crate::automation::Automation;
use crate::holds::shows_tier;
use crate::record::Settles;
use crate::review_requests::{rule_basis, sorted_union};
use crate::writes::{Connected, Named, Subject};

impl Automation {
    /// Withdraws what the project's processing mode does not allow from every pull request Milo still records it on, also
    /// one tier processing no longer judges (a cancelled request, a closed pull request); only a merged one keeps the record
    /// it merged with.
    ///
    /// Milo's record of a request or display stays until a provider read confirms it is gone, so a withdrawal that failed is
    /// admitted again on the next call and one whose answer was lost is read back, never sent again. In every mode, tier
    /// writes whose outcome is unclear are settled first.
    pub async fn withdraw_all_disallowed(&self, ctx: &Ctx, actor: &User, project_id: &str) -> Result<()> {
        let project = self.context.project(ctx, &actor.id, project_id, Role::Contributor).await?;
        // What a write whose answer was lost left on the provider is recorded first, so it is withdrawn as well; one that
        // left nothing is settled, so a mode that still wants it sends it again.
        self.settle_tier_writes(ctx, &project).await?;
        // Apply allows everything Milo writes for a tier.
        if review_mode(&project) == ProjectReviewMode::Apply {
            return Ok(());
        }
        for pull in listed::<Pull>(ctx, &*self.context.store, Some(project_id)).await? {
            if holds_tier_writes(&pull.value) {
                // Each write is receipted; the next call admits a failed one again or reads an unclear one back.
                let _ = self.withdraw_disallowed(ctx, actor, &pull.value).await;
            }
        }
        Ok(())
    }

    /// Withdraws what Milo showed or requested on a pull request that its project's processing mode does not allow: outside
    /// apply its reviewer requests and approval rule; in manual also its tier label, and its tier comment then says that no
    /// tier applies. Every write is confirmed by reading the provider back.
    pub(crate) async fn withdraw_disallowed(&self, ctx: &Ctx, actor: &User, pull: &Pull) -> Result<()> {
        let project = &self.context.project(ctx, &actor.id, &pull.project_id, Role::Contributor).await?;
        let mode = review_mode(project);
        if mode != ProjectReviewMode::Apply {
            self.withdraw_review(ctx, Subject { actor, project, pull }).await?;
        }
        let latest = self.pull(ctx, &pull.id).await?.value;
        if mode == ProjectReviewMode::Manual && shows_tier(&latest) {
            return self.invalidate_display(ctx, actor, &latest, MANUAL_ONLY).await;
        }
        Ok(())
    }

    /// Withdraws the reviewer requests or CodeCommit approval rule Milo confirmed for the pull request, also those an
    /// earlier head left on the provider, since a push keeps them.
    pub(crate) async fn withdraw_review(&self, ctx: &Ctx, subject: Subject<'_>) -> Result<()> {
        let Subject { actor, project, pull } = subject;
        let request = pull.review_request.get();
        if request.is_none() && !pull.provider_review.is_value() {
            return Ok(());
        }
        let requested = request.map_or(&[][..], |request| &request.identities);
        let identities = &sorted_union(requested, provider_identities(pull));
        let connected = &self.connect(ctx, project, pull).await?;
        let mode = review_mode(project).as_str();
        let head = &pull.remote.head_sha;
        let key = format!("{}:{head}:withdraw:{mode}:{}", pull.id, format_number(project.revision));
        let fingerprint = hash(obj! {
            "withdraw" => &pull.id,
            "head" => head,
            "mode" => mode,
            "asked" => &identities[..],
        });
        let write = WithdrawalWrite { connected, actor, identities, why: Withdrawing::Disallowed };
        write.perform(ctx, &key, &fingerprint).await?;
        let changes =
            obj! { "reviewRequest" => Value::Null, "providerReview" => Value::Null, "approvals" => Value::Null };
        self.record(ctx, &pull.id, changes).await
    }

    /// Withdraws the GitHub reviewer requests Milo made of people who no longer qualify for the current head (a released
    /// reviewer, an author of a human commit): every identity of Milo's requests outside `keep`. A request a person made
    /// stays.
    ///
    /// Such a person's approval never counts, so this never holds up a review or a merge: the write is receipted and read
    /// back, and an unclear or refused one is settled on a later pass.
    pub(crate) async fn retract(&self, ctx: &Ctx, subject: Subject<'_>, keep: &[String]) -> Result<()> {
        let Subject { project, pull, .. } = subject;
        let outstanding = provider_identities(pull).iter();
        let mut stale: Vec<String> = outstanding.filter(|identity| !keep.contains(identity)).cloned().collect();
        js::sort_utf16(&mut stale);
        if project.connection.provider == Provider::Codecommit || stale.is_empty() {
            return Ok(());
        }
        if self.withdraw_unqualified(ctx, subject, &stale).await.is_err() {
            return Ok(());
        }
        let latest = self.pull(ctx, &pull.id).await?.value;
        let left = provider_identities(&latest).iter().filter(|identity| !stale.contains(identity));
        let left: Vec<String> = left.cloned().collect();
        let left = (!left.is_empty()).then(|| obj! { "identities" => left, "required" => Value::Null });
        self.record(ctx, &pull.id, obj! { "providerReview" => Value::or_null(left) }).await
    }

    async fn withdraw_unqualified(&self, ctx: &Ctx, subject: Subject<'_>, stale: &[String]) -> Result<()> {
        let Subject { actor, project, pull } = subject;
        let connected = &self.connect(ctx, project, pull).await?;
        let head = &pull.remote.head_sha;
        let base = format!("{}:retract:{head}:{}", pull.id, hash(stale));
        let key = sequenced(ctx, &self.context, &project.id, OperationKind::ReviewRequest, &base).await?;
        let fingerprint = hash(obj! { "retract" => &pull.id, "head" => head, "stale" => stale });
        let write = WithdrawalWrite { connected, actor, identities: stale, why: Withdrawing::Unqualified };
        write.perform(ctx, &key, &fingerprint).await
    }

    /// Removes, for a judged CodeCommit tier that needs no approval, Milo's approval rule, receipted and read back, and
    /// records the head as the one that judgment left without a rule, which keeps the head unheld only while that judgment
    /// stands (see [`Automation::unheld`] and [`review_domain::clears_voided_rule`]).
    pub(crate) async fn clear_approval_rule(
        &self,
        ctx: &Ctx,
        subject: Subject<'_>,
        judgment: &PullTierJudgment,
    ) -> Result<()> {
        let Subject { actor, project, pull } = subject;
        let connected = &self.connect(ctx, project, pull).await?;
        let head = &pull.remote.head_sha;
        let rule = &rule_basis(judgment);
        let settles = Settles { receipt: None, rule: Some(rule) };
        if connected.review_state(ctx).await?.rule.is_none() {
            let is_voided = pull.voided_rule_head_sha.get().is_some_and(|head| !head.is_empty());
            let is_free = pull.rule_free_head_sha.get() == Some(head);
            if is_free && !is_voided && !pull.provider_review.is_value() {
                return Ok(());
            }
            let changes = obj! { "providerReview" => Value::Null, "ruleFreeHeadSha" => head };
            return self.record_settling(ctx, &pull.id, changes, settles).await;
        }
        if self.review_halted(ctx, subject, true, false).await? {
            return Ok(());
        }
        let kind = OperationKind::ReviewRequest;
        let base = format!("{}:{head}:clear:{}", pull.id, format_number(judgment.at));
        let key = &sequenced(ctx, &self.context, &project.id, kind, &base).await?;
        let named = Named { actor, kind, key, fingerprint: &judgment.fingerprint, tier_write: None };
        connected.perform(ctx, named, &ClearanceWrite { connected, actor }).await?;
        let changes =
            obj! { "reviewRequest" => Value::Null, "providerReview" => Value::Null, "ruleFreeHeadSha" => head };
        self.record_settling(ctx, &pull.id, changes, settles).await
    }
}

/// Why reviewer requests are withdrawn.
enum Withdrawing {
    /// The project's processing mode no longer asks for reviews.
    Disallowed,
    /// The people asked no longer qualify for the head.
    Unqualified,
}

/// Withdraws what Milo asked of the identities. The provider is read before and after, so a withdrawal it already shows is
/// never sent again.
struct WithdrawalWrite<'a> {
    connected: &'a Connected<'a>,
    actor: &'a User,
    identities: &'a [String],
    why: Withdrawing,
}

impl WithdrawalWrite<'_> {
    async fn perform(&self, ctx: &Ctx, key: &str, fingerprint: &str) -> Result<()> {
        let kind = OperationKind::ReviewRequest;
        let named = Named { actor: self.actor, kind, key, fingerprint, tier_write: None };
        self.connected.perform(ctx, named, self).await
    }

    /// Whether the provider shows nothing of the request any more: no approval rule of Milo's on CodeCommit, elsewhere none
    /// of the identities as a requested reviewer.
    fn is_withdrawn(&self, state: &PullReviewState) -> bool {
        if self.connected.project.connection.provider == Provider::Codecommit {
            return state.rule.is_none();
        }
        !self.identities.iter().any(|identity| state.requested.contains(identity))
    }
}

#[async_trait]
impl ExternalWrite for WithdrawalWrite<'_> {
    type Outcome = ();

    async fn guard(&self, ctx: &Ctx) -> Result<()> {
        let project = self.connected.writable_project(ctx, self.actor).await?;
        let applies = review_mode(&project) == ProjectReviewMode::Apply;
        match self.why {
            Withdrawing::Disallowed => ensure(!applies, Code::Conflict),
            Withdrawing::Unqualified => {
                ensure(applies, Code::Conflict)?;
                let pull = self.connected.pull;
                let stored = self.connected.automation.pull(ctx, &pull.id).await?.value;
                ensure(stored.remote.head_sha == pull.remote.head_sha, Code::Conflict)
            }
        }
    }

    async fn send(&self, ctx: &Ctx, authority: &dyn Authority) -> Result<()> {
        if self.read_back(ctx).await?.is_none() {
            let Connected { project, pull, source, credential, .. } = self.connected;
            let connection = &project.connection;
            source.withdraw_review(ctx, connection, credential, &pull.remote, self.identities, authority).await?;
        }
        Ok(self.read_back(ctx).await?.ok_or(Code::OutcomeUnknown)?)
    }

    async fn read_back(&self, ctx: &Ctx) -> Result<Option<()>> {
        Ok(self.is_withdrawn(&self.connected.review_state(ctx).await?).then_some(()))
    }

    fn kept(&self, _: &()) -> Value {
        true.into()
    }
}

/// Removes Milo's CodeCommit approval rule from a head judged to need no approval.
struct ClearanceWrite<'a> {
    connected: &'a Connected<'a>,
    actor: &'a User,
}

#[async_trait]
impl ExternalWrite for ClearanceWrite<'_> {
    type Outcome = ();

    async fn guard(&self, ctx: &Ctx) -> Result<()> {
        let project = self.connected.writable_project(ctx, self.actor).await?;
        ensure(review_mode(&project) == ProjectReviewMode::Apply, Code::Conflict)?;
        let capabilities = &project.connection.capabilities;
        let halted = self.connected.automation.apply_halted(ctx, &project, capabilities, false).await?;
        ensure(halted.is_none(), Code::Conflict)?;
        self.connected.ensure_judgment_stands(ctx).await
    }

    async fn send(&self, ctx: &Ctx, authority: &dyn Authority) -> Result<()> {
        let Connected { project, pull, source, credential, .. } = self.connected;
        let nobody = ReviewRequest { required: 0, reviewers: Vec::new(), announce: true };
        source.request_review(ctx, &project.connection, credential, &pull.remote, &nobody, authority).await?;
        Ok(self.read_back(ctx).await?.ok_or(Code::OutcomeUnknown)?)
    }

    async fn read_back(&self, ctx: &Ctx) -> Result<Option<()>> {
        Ok(self.connected.review_state(ctx).await?.rule.is_none().then_some(()))
    }

    fn kept(&self, _: &()) -> Value {
        true.into()
    }
}
