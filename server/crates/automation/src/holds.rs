//! How a CodeCommit head is held to approvals while it has no judged tier, and which heads lack what Milo keeps on them.
//!
//! CodeCommit enforces no approval of its own, so in apply Milo's approval rule is what holds a head: the high tier's count
//! until the head is judged, the judged count afterwards.

use std::borrow::Cow;

use base::Result;
use connectors::source::Reviewer;
use cstore::{
    Project, ProjectReviewMode, ProjectReviewer, ProjectStatus, Pull, PullTierJudgmentStatus, PullTierLabel,
    RemotePullState, Run, User,
};
use ctx::Ctx;
use domain::{Code, bootstrap_change, ensure};
use jsjson::obj;
use platform::hash;
use records::{Entry, required};
use review_domain::{REVIEW_AGAIN, RuleBasis, is_same_set};
use reviewtier::{applies_on_codecommit, required_approvals, review_mode};
use rules::approval;

use crate::approvals::{has_active, is_active, is_requested_change, provider_identities};
use crate::automation::Automation;
use crate::display::judged;
use crate::review_requests::{RequestBasis, ReviewPool};
use crate::writes::Subject;

impl Automation {
    /// The project of a pull request whose head Milo rules on CodeCommit, with the run that delivered it: one a request's
    /// change delivered, in an active project in apply. None for every other. A project or run not given is read.
    async fn ruled<'a>(
        &self,
        ctx: &Ctx,
        pull: &Pull,
        project: Option<&'a Project>,
        delivered: Option<&'a Run>,
    ) -> Result<Option<(Cow<'a, Project>, Cow<'a, Run>)>> {
        let store = &*self.context.store;
        let project = match project {
            Some(project) => Cow::Borrowed(project),
            None => Cow::Owned(required::<Project>(ctx, store, &pull.project_id).await?.value),
        };
        if !applies_on_codecommit(&project) {
            return Ok(None);
        }
        let run = match delivered {
            Some(run) => Cow::Borrowed(run),
            None => Cow::Owned(required::<Run>(ctx, store, &pull.run_id).await?.value),
        };
        let is_ruled = project.status == ProjectStatus::Active && is_requested_change(&run);
        Ok(is_ruled.then_some((project, run)))
    }

    /// Whether the current head of the pull request lacks the hold Milo keeps on CodeCommit in apply.
    ///
    /// It is an open pull request a request's change delivered, in an active project, whose head has no judgment that stands
    /// and carries no hold of Milo's, while a hold can be written. Only a stopped review keeps the judged rule of the head it
    /// stopped on. A high-count rule Milo recorded for the head holds it while its pool is the one a hold names now. A
    /// project or delivering run not given is read.
    pub async fn unheld(
        &self,
        ctx: &Ctx,
        pull: &Entry<Pull>,
        project: Option<&Project>,
        delivered: Option<&Run>,
    ) -> Result<bool> {
        let value = &pull.value;
        let Some((project, run)) = self.ruled(ctx, value, project, delivered).await? else { return Ok(false) };
        // A bootstrap pull request takes no tier, so nothing would release a hold; people merge it as it is.
        if bootstrap_change(run.kind, &run.profile.checks) || value.remote.state != RemotePullState::Open {
            return Ok(false);
        }
        if judged(value).is_some() && self.is_current(ctx, pull).await? {
            return Ok(false);
        }
        let head = &value.remote.head_sha;
        let request = value.review_request.get().filter(|request| request.head_sha == *head);
        let is_stopped = value.tier_judgment.get().is_some_and(|judgment| {
            judgment.status == PullTierJudgmentStatus::Stopped && judgment.head_sha == *head
        });
        if is_stopped && (request.is_some() || value.rule_free_head_sha.get() == Some(head)) {
            return Ok(false);
        }
        let known = self.reviewers(ctx, &project.id).await?;
        let is_voided = value.voided_rule_head_sha.get() == Some(head);
        if let Some(request) = request.filter(|request| request.tier == PullTierLabel::High && !is_voided) {
            let hold = self.hold_rule(ctx, &project, value, &known).await?;
            // A pool nobody is left in has no hold to write; the rule in place stays.
            let pool = hold.identities();
            return Ok(!pool.is_empty() && !is_same_set(&pool, &request.identities));
        }
        Ok(!provider_identities(value).is_empty() || has_active(&known))
    }

    /// Whether the current head of the pull request, judged for exactly its current inputs, lacks the CodeCommit rule that
    /// judgment sets in apply while that rule would be written.
    ///
    /// Only an open pull request a request's change delivered, in an active CodeCommit project in apply, has such a head. A
    /// project or delivering run not given is read.
    pub async fn unruled(
        &self,
        ctx: &Ctx,
        pull: &Entry<Pull>,
        project: Option<&Project>,
        delivered: Option<&Run>,
    ) -> Result<bool> {
        let value = &pull.value;
        let Some((project, _)) = self.ruled(ctx, value, project, delivered).await? else { return Ok(false) };
        let Some(judgment) = judged(value).filter(|_| value.remote.state == RemotePullState::Open) else {
            return Ok(false);
        };
        let head = &value.remote.head_sha;
        let needed = approval::required(judgment.required_approvals, &value.remote);
        let is_ruled = if needed == 0.0 {
            value.rule_free_head_sha.get() == Some(head)
        } else {
            let kept = value.provider_review.get().and_then(|review| review.required).unwrap_or_default();
            let request = value.review_request.get();
            let is_requested =
                request.is_some_and(|request| request.head_sha == *head && request.tier == judgment.tier);
            is_requested && kept >= needed
        };
        // While nobody qualifies for the head as Milo last counted it, a request keeps Milo's earlier rule.
        let has_none_eligible =
            value.approvals.get().is_some_and(|count| count.head_sha == *head && count.eligible.is_empty());
        let keeps_earlier = needed != 0.0 && has_none_eligible && !provider_identities(value).is_empty();
        if is_ruled || keeps_earlier {
            return Ok(false);
        }
        let capabilities = &project.connection.capabilities;
        if self.apply_halted(ctx, &project, capabilities, false).await?.is_some() {
            return Ok(false);
        }
        self.is_current(ctx, pull).await
    }

    /// Whether an open pull request of an active project in display or apply still shows on the provider a tier whose
    /// judgment is gone, so the next control pass withdraws it (see [`Automation::withdraw_voided`]). A project not given is
    /// read.
    pub async fn voided(&self, ctx: &Ctx, pull: &Pull, project: Option<&Project>) -> Result<bool> {
        let project = match project {
            Some(project) => Cow::Borrowed(project),
            None => Cow::Owned(required::<Project>(ctx, &*self.context.store, &pull.project_id).await?.value),
        };
        let displays =
            project.status == ProjectStatus::Active && review_mode(&project) != ProjectReviewMode::Manual;
        let is_open = pull.remote.state == RemotePullState::Open;
        Ok(displays && is_open && !pull.tier_judgment.is_value() && shows_tier(pull))
    }

    /// Withdraws the provider display of a tier whose judgment is gone (see [`Automation::voided`]), as tier processing does
    /// for a state it reviews again. Nothing else is written, and a pull request whose display stands is left as it is.
    pub async fn withdraw_voided(&self, ctx: &Ctx, actor: &User, project_id: &str, id: &str) -> Result<()> {
        let pull = self.pull(ctx, id).await?.value;
        ensure(pull.project_id == project_id, Code::NotFound)?;
        if !self.voided(ctx, &pull, None).await? {
            return Ok(());
        }
        self.invalidate_display(ctx, actor, &pull, REVIEW_AGAIN).await
    }

    /// Holds the current head of a Milo pull request on CodeCommit in apply to the high tier's approvals, or the repository
    /// protection's larger count, while no judgment of it is judged (see [`Automation::unheld`]).
    ///
    /// The pool is the head's qualified reviewers; while none qualifies, the pool of Milo's earlier rule, or without one the
    /// project's reviewers under a count above their number. Only a hold of the head's own qualified reviewers while its
    /// review goes on (`announces`) names them in a request comment.
    ///
    /// It never fails its caller: the write is receipted and read back, and a refused or unclear one, or a failed read of
    /// the head's reviews, is settled on a later pass of the head.
    pub(crate) async fn hold_unjudged(
        &self,
        ctx: &Ctx,
        actor: &User,
        project: &Project,
        delivered: &Run,
        pull_id: &str,
        announces: bool,
    ) {
        let _ = self.try_hold(ctx, actor, project, delivered, pull_id, announces).await;
    }

    async fn try_hold(
        &self,
        ctx: &Ctx,
        actor: &User,
        project: &Project,
        delivered: &Run,
        pull_id: &str,
        announces: bool,
    ) -> Result<()> {
        let pull = self.pull(ctx, pull_id).await?;
        if !self.unheld(ctx, &pull, Some(project), Some(delivered)).await? {
            return Ok(());
        }
        let pull = &pull.value;
        let known = self.reviewers(ctx, &project.id).await?;
        let pool = self.hold_rule(ctx, project, pull, &known).await?;
        if pool.reviewers.is_empty() {
            return Ok(());
        }
        let fingerprint = hash(obj! { "unjudged" => &pull.id, "head" => &pull.remote.head_sha });
        let basis = RequestBasis {
            rule: RuleBasis { tier: PullTierLabel::High, fingerprint, at: None },
            announces: announces && pool.is_qualified,
        };
        self.request_reviewers(ctx, Subject { actor, project, pull }, &basis, &pool, None).await?;
        Ok(())
    }

    /// The rule a hold of the current head sets: the high tier's approvals, or the repository protection's larger count,
    /// from the head's qualified reviewers; while none qualifies, see [`unqualified_rule`]. It reads the head's reviews and
    /// commits.
    async fn hold_rule(
        &self,
        ctx: &Ctx,
        project: &Project,
        pull: &Pull,
        known: &[ProjectReviewer],
    ) -> Result<ReviewPool> {
        let high = approval::required(required_approvals(PullTierLabel::High) as f64, &pull.remote);
        let count = self.count(ctx, project, pull, high).await?;
        if count.eligible.is_empty() {
            return Ok(unqualified_rule(pull, known, high));
        }
        Ok(ReviewPool { required: high, reviewers: named(known, &count.eligible), is_qualified: true })
    }
}

/// Whether Milo records a tier label or a comment showing a tier on the pull request.
pub(crate) fn shows_tier(pull: &Pull) -> bool {
    pull.tier_label.is_value() || pull.tier_comment.get().is_some_and(|comment| comment.shows == Some(true))
}

/// The CodeCommit approval rule for the needed approvals while no reviewer qualifies for the pull request's head: the pool
/// of Milo's earlier rule, or without one the project's active reviewers with a count above their number, which nobody can
/// meet. It has no reviewers when the project has none either.
pub(crate) fn unqualified_rule(pull: &Pull, known: &[ProjectReviewer], needed: f64) -> ReviewPool {
    let earlier = provider_identities(pull);
    if !earlier.is_empty() {
        return ReviewPool { required: needed, reviewers: named(known, earlier), is_qualified: false };
    }
    let active = known.iter().filter(|reviewer| is_active(reviewer));
    let mut pool: Vec<String> = active.map(|reviewer| reviewer.identity.clone()).collect();
    js::sort_utf16(&mut pool);
    let required = js::max(needed, (pool.len() + 1) as f64);
    ReviewPool { required, reviewers: named(known, &pool), is_qualified: false }
}

/// The reviewers with these identities, named as the project registered them.
fn named(known: &[ProjectReviewer], identities: &[String]) -> Vec<Reviewer> {
    let name = |identity: &String| {
        let reviewer = known.iter().find(|reviewer| reviewer.identity == *identity);
        reviewer.map_or(identity, |reviewer| &reviewer.display_name).clone()
    };
    identities
        .iter()
        .map(|identity| Reviewer { identity: identity.clone(), display_name: name(identity) })
        .collect()
}
