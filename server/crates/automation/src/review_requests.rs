//! The approvals Milo asks for in apply: GitHub reviewer requests, or a CodeCommit approval rule with a comment that names
//! its pool.

use async_trait::async_trait;
use base::Result;
use connectors::source::{Authority, ReviewRequest, Reviewer};
use cstore::{
    ApprovalCount, OperationKind, Project, ProjectReviewMode, ProjectReviewer, Provider, Pull, PullMergeState,
    PullTierJudgment, Role, User,
};
use ctx::Ctx;
use domain::{Code, ensure};
use jsjson::{Object, Value, arr, format_number, obj};
use platform::hash;
use projects::{ExternalWrite, receipt_id, sequenced};
use records::{required, unique};
use review_domain::{RuleBasis, is_request_shown, is_written_again};
use reviewtier::review_mode;
use rules::approval;

use crate::approvals::{is_active, provider_identities};
use crate::automation::Automation;
use crate::display::judged;
use crate::holds::unqualified_rule;
use crate::record::Settles;
use crate::writes::{Connected, Named, Subject};
use crate::written::approval_object;

/// Why Milo never merges a weakening change.
pub(crate) const WEAKENING_NOT_MERGED: &str = "약화 변경은 Milo가 병합하지 않으며 사람이 직접 병합해야 합니다.";

/// Why Milo sends no review request when the connection's capabilities could not be read again and the recorded ones halt
/// nothing.
const CAPABILITIES_UNREAD: &str = "연결 능력을 다시 확인하지 못해 Milo가 리뷰 요청을 보내지 않습니다.";

/// What a review request rests on.
pub(crate) struct RequestBasis {
    /// The judgment it is made for; one without a time holds a head that is not judged yet.
    pub rule: RuleBasis,
    /// Whether it names its reviewers on the provider.
    pub announces: bool,
}

impl RequestBasis {
    fn of(judgment: &PullTierJudgment, announces: bool) -> RequestBasis {
        RequestBasis { rule: rule_basis(judgment), announces }
    }

    fn is_judged(&self) -> bool {
        self.rule.at.is_some()
    }

    /// Whether it does no more than raise the approval rule of a head that is not judged yet.
    fn raises_only(&self) -> bool {
        !self.is_judged() && !self.announces
    }
}

/// A judgment as the basis of a rule written for it.
pub(crate) fn rule_basis(judgment: &PullTierJudgment) -> RuleBasis {
    RuleBasis { tier: judgment.tier, fingerprint: judgment.fingerprint.clone(), at: Some(judgment.at) }
}

/// Whom Milo asks for approvals, and how many are needed.
pub(crate) struct ReviewPool {
    pub required: f64,
    pub reviewers: Vec<Reviewer>,
    /// Whether they are the qualified reviewers of the head.
    pub is_qualified: bool,
}

impl ReviewPool {
    pub(crate) fn identities(&self) -> Vec<String> {
        self.reviewers.iter().map(|reviewer| reviewer.identity.clone()).collect()
    }
}

impl Automation {
    /// Requests review in apply for the approvals a judged pull request needs (its tier's count, or the repository
    /// protection's larger one) from every qualified reviewer: neither the requester nor an author of a human commit.
    ///
    /// Fewer qualified reviewers than required waits as a shortage, and Milo never merges a weakening change. On CodeCommit
    /// the approval rule follows the current required count and qualified reviewers in each of these cases; without a
    /// qualified reviewer Milo's earlier rule stays as it is, and with no earlier rule either the project's reviewers get a
    /// rule needing more approvals than they number. On GitHub Milo's earlier requests of people who no longer qualify are
    /// withdrawn.
    pub(crate) async fn request(&self, ctx: &Ctx, actor: &User, pull: &Pull) -> Result<()> {
        let project = &self.context.project(ctx, &actor.id, &pull.project_id, Role::Contributor).await?;
        let subject = Subject { actor, project, pull };
        // Only apply requests review; a request an earlier mode left is withdrawn.
        if review_mode(project) != ProjectReviewMode::Apply {
            return self.withdraw_review(ctx, subject).await;
        }
        let Some(judgment) = judged(pull) else { return Ok(()) };
        let needed = approval::required(judgment.required_approvals, &pull.remote);
        if needed == 0.0 {
            return self.request_none(ctx, subject, judgment).await;
        }
        let count = self.count(ctx, project, pull, needed).await?;
        let known = self.reviewers(ctx, &project.id).await?;
        let is_short = (count.eligible.len() as f64) < needed;
        if judgment.weakening.weakens || is_short {
            return self.request_waiting(ctx, subject, judgment, count, &known).await;
        }
        let basis = RequestBasis::of(judgment, true);
        let approvals = obj! { "approvals" => approval_object(&count) };
        let pool = qualified(&known, &count);
        self.request_reviewers(ctx, subject, &basis, &pool, Some(approvals)).await?;
        if project.connection.provider != Provider::Codecommit {
            let latest = &self.pull(ctx, &pull.id).await?.value;
            self.retract(ctx, Subject { pull: latest, ..subject }, &count.eligible).await?;
        }
        Ok(())
    }

    /// Asks nobody about a pull request whose tier needs no approval: an approval rule Milo set for an earlier state would
    /// still block it, and earlier requests of people who no longer qualify are withdrawn.
    async fn request_none(&self, ctx: &Ctx, subject: Subject<'_>, judgment: &PullTierJudgment) -> Result<()> {
        let Subject { project, pull, .. } = subject;
        if project.connection.provider == Provider::Codecommit {
            return self.clear_approval_rule(ctx, subject, judgment).await;
        }
        if provider_identities(pull).is_empty() {
            return Ok(());
        }
        let count = self.count(ctx, project, pull, 0.0).await?;
        self.retract(ctx, subject, &count.eligible).await
    }

    /// Shows why Milo waits for reviewers of a judged pull request or never merges it.
    ///
    /// GitHub needs no request meanwhile; CodeCommit's rule is the only enforcement. While nobody qualifies, Milo's earlier
    /// rule stays as it is; without one, the project's reviewers get a rule they cannot meet, which asks nobody.
    async fn request_waiting(
        &self,
        ctx: &Ctx,
        subject: Subject<'_>,
        judgment: &PullTierJudgment,
        count: ApprovalCount,
        known: &[ProjectReviewer],
    ) -> Result<()> {
        let Subject { project, pull, .. } = subject;
        let is_codecommit = project.connection.provider == Provider::Codecommit;
        let mut pool = qualified(known, &count);
        if pool.reviewers.is_empty() && provider_identities(pull).is_empty() {
            pool = unqualified_rule(pull, known, count.required);
        }
        let is_ruled = is_codecommit && !pool.reviewers.is_empty();
        if is_ruled {
            let basis = RequestBasis::of(judgment, pool.is_qualified);
            if !self.request_reviewers(ctx, subject, &basis, &pool, None).await? {
                return Ok(());
            }
        } else if !is_codecommit {
            self.retract(ctx, subject, &count.eligible).await?;
        }
        if judgment.weakening.weakens {
            let reasons = [WEAKENING_NOT_MERGED.to_owned()];
            return self.show_wait(ctx, &pull.id, PullMergeState::Blocked, &reasons, None).await;
        }
        let count = if is_ruled {
            let latest = self.pull(ctx, &pull.id).await?.value;
            self.count(ctx, project, &latest, count.required).await?
        } else {
            count
        };
        let state = PullMergeState::ReviewerShortage;
        self.show_wait(ctx, &pull.id, state, &count.reasons, Some(&count)).await
    }

    /// Requests review from exactly the pool for its count, once per head, tier and request: GitHub requested reviewers, or
    /// a CodeCommit approval rule whose pool is exactly them plus a comment. Answers false when [`Automation::review_halted`]
    /// stops it, sending nothing.
    ///
    /// The write is receipted, confirmed by reading it back, and recorded with `also` together with what Milo's requests now
    /// leave on the provider. A judged request Milo confirmed before and no longer records is sent again under the next key
    /// of its sequence; one a read still shows in place is only recorded.
    pub(crate) async fn request_reviewers(
        &self,
        ctx: &Ctx,
        subject: Subject<'_>,
        basis: &RequestBasis,
        pool: &ReviewPool,
        also: Option<Object>,
    ) -> Result<bool> {
        let Subject { actor, project, pull } = subject;
        let rule = &basis.rule;
        let tier = rule.tier.as_str();
        let head = &pull.remote.head_sha;
        let mut identities = pool.identities();
        js::sort_utf16(&mut identities);
        let digest = &hash(obj! { "required" => pool.required, "identities" => &identities[..] });
        // A request already in place (also the hold of a head then judged high) is not sent again; a hold that named nobody
        // is still announced by the judgment's request of the same rule.
        let is_in_place = pull.review_request.get().is_some_and(|request| {
            request.head_sha == *head
                && request.tier == rule.tier
                && request.digest == *digest
                && (request.rule_only != Some(true) || !basis.announces)
        });
        let settles = Settles { receipt: None, rule: Some(rule) };
        if is_in_place {
            self.record_settling(ctx, &pull.id, also.unwrap_or_default(), settles).await?;
            return Ok(true);
        }
        if self.review_halted(ctx, subject, basis.is_judged(), basis.raises_only()).await? {
            return Ok(false);
        }
        let connected = &self.connect(ctx, project, pull).await?;
        // A hold of an unjudged head stays outside the head's keys a merge waits on: the judgment's own request is read back
        // before any merge, and the merge reads the rule again. Each hold of the head is a write of its own, since a head
        // that returns after another head's rule replaced its hold is held again.
        let base = match rule.at {
            Some(at) => format!("{}:{head}:{tier}:{digest}:{}", pull.id, format_number(at)),
            None => format!("{}:unjudged:{head}:{digest}", pull.id),
        };
        let kind = OperationKind::ReviewRequest;
        let key = &sequenced(ctx, &self.context, &project.id, kind, &base).await?;
        let tier_write = &obj! {
            "kind" => kind.as_str(),
            "headSha" => head,
            "tier" => tier,
            "identities" => &identities[..],
            "digest" => digest,
            "required" => pool.required,
            "ruleOnly" => !basis.announces,
        };
        let named = Named { actor, kind, key, fingerprint: &rule.fingerprint, tier_write: Some(tier_write) };
        let is_again = basis.is_judged() && is_written_again(key);
        let write = RequestWrite { connected, actor, basis, pool, identities: &identities, is_again };
        connected.perform(ctx, named, &write).await?;

        let latest = self.pull(ctx, &pull.id).await?.value;
        let mut request =
            obj! { "headSha" => head, "tier" => tier, "identities" => &identities[..], "digest" => digest };
        if !basis.announces {
            request.set("ruleOnly", true);
        }
        let mut changes = obj! {
            "reviewRequest" => request,
            "providerReview" => left_on_provider(project, &latest, &identities, pool.required),
            "ruleFreeHeadSha" => Value::Null,
        };
        changes.extend(also.unwrap_or_default().iter());
        // A rubric change may have voided the judgment while its rule was on the way.
        let receipt = &receipt_id(&project.id, kind, key);
        self.record_settling(ctx, &pull.id, changes, Settles { receipt: Some(receipt), ..settles }).await?;
        Ok(true)
    }

    /// Whether apply must not write a review request or approval rule for the pull request now.
    ///
    /// The connection's capabilities are read from the provider right before the write; while apply halts (see
    /// [`Automation::apply_halted`]) a judged pull request shows why and nothing is sent. A judged write waits while the
    /// judgment no longer stands; a hold of an unjudged head stands only while the head is still the one it holds and no
    /// judgment arrived meanwhile.
    pub(crate) async fn review_halted(
        &self,
        ctx: &Ctx,
        subject: Subject<'_>,
        is_judged: bool,
        raises_only: bool,
    ) -> Result<bool> {
        let Subject { project, pull, .. } = subject;
        let reason = match self.halted_now(ctx, subject, raises_only).await {
            Ok(reason) => reason,
            Err(_) => {
                let stored = required::<Project>(ctx, &*self.context.store, &project.id).await?.value;
                let capabilities = &stored.connection.capabilities;
                let halted = self.apply_halted(ctx, &stored, capabilities, raises_only).await?;
                Some(halted.unwrap_or_else(|| CAPABILITIES_UNREAD.to_owned()))
            }
        };
        if let Some(reason) = reason {
            if is_judged {
                let changes = obj! {
                    "mergeState" => PullMergeState::Blocked.as_str(),
                    "mergeReasons" => arr![reason],
                };
                self.record(ctx, &pull.id, changes).await?;
            }
            return Ok(true);
        }
        let stored = self.pull(ctx, &pull.id).await?;
        if is_judged {
            return Ok(!self.is_current(ctx, &stored).await?);
        }
        Ok(stored.value.remote.head_sha != pull.remote.head_sha || judged(&stored.value).is_some())
    }

    async fn halted_now(&self, ctx: &Ctx, subject: Subject<'_>, raises_only: bool) -> Result<Option<String>> {
        let Subject { actor, project, .. } = subject;
        let probe = self.context.current_source(ctx, &actor.id, &project.id).await?;
        self.apply_halted(ctx, project, &probe.capabilities, raises_only).await
    }
}

/// The active reviewers who qualify for the counted head, for the approvals it needs.
fn qualified(known: &[ProjectReviewer], count: &ApprovalCount) -> ReviewPool {
    let qualified =
        known.iter().filter(|reviewer| is_active(reviewer) && count.eligible.contains(&reviewer.identity));
    let reviewers = qualified.map(|reviewer| Reviewer {
        identity: reviewer.identity.clone(),
        display_name: reviewer.display_name.clone(),
    });
    ReviewPool { required: count.required, reviewers: reviewers.collect(), is_qualified: true }
}

/// What a confirmed request leaves on the provider. A CodeCommit rule is replaced as a whole; GitHub requests add to those
/// already there.
fn left_on_provider(project: &Project, latest: &Pull, identities: &[String], needed: f64) -> Object {
    if project.connection.provider == Provider::Codecommit {
        return obj! { "identities" => identities, "required" => needed };
    }
    let all = sorted_union(provider_identities(latest), identities);
    obj! { "identities" => all, "required" => Value::Null }
}

/// The distinct texts of both lists in UTF-16 order.
pub(crate) fn sorted_union(left: &[String], right: &[String]) -> Vec<String> {
    let mut all = unique(left.iter().chain(right).cloned());
    js::sort_utf16(&mut all);
    all
}

/// Requests review of a head from a pool.
struct RequestWrite<'a> {
    connected: &'a Connected<'a>,
    actor: &'a User,
    basis: &'a RequestBasis,
    pool: &'a ReviewPool,
    /// The pool's identities in order.
    identities: &'a [String],
    /// Whether an earlier request for the same judgment was confirmed: it named the reviewers, so it is sent again only if
    /// it is no longer in place.
    is_again: bool,
}

impl RequestWrite<'_> {
    /// Whether the provider shows the request in place. Only such a read establishes it; any other leaves the outcome open.
    async fn is_shown(&self, ctx: &Ctx) -> Result<bool> {
        let state = self.connected.review_state(ctx).await?;
        let is_codecommit = self.connected.project.connection.provider == Provider::Codecommit;
        Ok(is_request_shown(&state, is_codecommit, self.pool.required, self.identities))
    }
}

#[async_trait]
impl ExternalWrite for RequestWrite<'_> {
    type Outcome = ();

    async fn guard(&self, ctx: &Ctx) -> Result<()> {
        let Connected { automation, pull, .. } = self.connected;
        let project = self.connected.writable_project(ctx, self.actor).await?;
        ensure(review_mode(&project) == ProjectReviewMode::Apply, Code::Conflict)?;
        let capabilities = &project.connection.capabilities;
        let halted = automation.apply_halted(ctx, &project, capabilities, self.basis.raises_only()).await?;
        ensure(halted.is_none(), Code::Conflict)?;
        if self.basis.is_judged() {
            return self.connected.ensure_judgment_stands(ctx).await;
        }
        let stored = automation.pull(ctx, &pull.id).await?.value;
        let is_same_head = stored.remote.head_sha == pull.remote.head_sha;
        ensure(is_same_head && judged(&stored).is_none(), Code::Conflict)
    }

    async fn send(&self, ctx: &Ctx, authority: &dyn Authority) -> Result<()> {
        if !self.is_again || !self.is_shown(ctx).await? {
            let Connected { project, pull, source, credential, .. } = self.connected;
            let request = ReviewRequest {
                required: self.pool.required as u32,
                reviewers: self.pool.reviewers.clone(),
                announce: self.basis.announces,
            };
            let connection = &project.connection;
            source.request_review(ctx, connection, credential, &pull.remote, &request, authority).await?;
        }
        ensure(self.is_shown(ctx).await?, Code::OutcomeUnknown)
    }

    async fn read_back(&self, ctx: &Ctx) -> Result<Option<()>> {
        Ok(self.is_shown(ctx).await?.then_some(()))
    }

    fn kept(&self, _: &()) -> Value {
        true.into()
    }
}
