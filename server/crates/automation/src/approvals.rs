//! The qualified approvals of a pull request's head, and whether Milo and the provider can hold a merge to them.

use std::collections::HashSet;

use base::Result;
use cstore::{
    ApprovalCount, Capabilities, Membership, Project, ProjectReviewer, ProjectReviewerStatus, Provider, Pull,
    RemotePullState, Role, Run, RunKind, User, WorkRequest,
};
use ctx::Ctx;
use domain::{ApprovalRule, PullReviewState};
use records::{listed, required, stored};
use review_domain::{NO_ACTIVE_REVIEWER, RULE_DIFFERS, UNENFORCED, apply_unconfirmed, is_same_set, milo_heads};
use reviewtier::applies_on_codecommit;
use rules::approval::{self, CountInput};

use crate::automation::Automation;
use crate::display::judged;

impl Automation {
    pub(crate) async fn reviewers(&self, ctx: &Ctx, project_id: &str) -> Result<Vec<ProjectReviewer>> {
        let reviewers = listed::<ProjectReviewer>(ctx, &*self.context.store, Some(project_id)).await?;
        Ok(reviewers.into_iter().map(|reviewer| reviewer.value).collect())
    }

    /// Counts the qualified approvals of the current head from the provider's reviews and commits.
    ///
    /// On CodeCommit a rule that differs from the one Milo set adds a reason, so Milo does not merge and shows why.
    pub(crate) async fn count(
        &self,
        ctx: &Ctx,
        project: &Project,
        pull: &Pull,
        needed: f64,
    ) -> Result<ApprovalCount> {
        let store = &*self.context.store;
        let mut state = self.connect(ctx, project, pull).await?.review_state(ctx).await?;
        state.complete &= state.head_sha == pull.remote.head_sha;

        let run = required::<Run>(ctx, store, &pull.run_id).await?.value;
        let requester = match run.request_id.as_deref().filter(|id| !id.is_empty()) {
            Some(id) => Some(required::<WorkRequest>(ctx, store, id).await?.value.initiator_id),
            None => None,
        };
        let memberships = listed::<Membership>(ctx, store, Some(&project.id)).await?;
        let memberships: Vec<Membership> = memberships.into_iter().map(|member| member.value).collect();
        let solo = project.solo_operation.as_ref().is_some_and(|solo| solo.enabled);
        let administrators = if solo { self.administrators(ctx, &memberships).await? } else { HashSet::new() };
        let reviewers = self.reviewers(ctx, &project.id).await?;
        let mut count = approval::count(&CountInput {
            state: &state,
            required: needed,
            reviewers: reviewers.iter().collect(),
            members: &memberships.into_iter().map(|member| member.user_id).collect(),
            requester_id: requester.as_deref(),
            milo_commits: milo_heads(pull),
            solo,
            administrators: &administrators,
        });
        let is_ruled = project.connection.provider == Provider::Codecommit && needed > 0.0;
        if is_ruled && rule_differs(pull, &state, &count) {
            count.reasons.push(RULE_DIFFERS.to_owned());
        }
        Ok(count)
    }

    /// The members holding the administrator role who are people: the installation agent, which never reviews, is left out
    /// whatever its role. A member whose user record is gone is still counted, so solo operation never applies on a guess.
    async fn administrators(&self, ctx: &Ctx, memberships: &[Membership]) -> Result<HashSet<String>> {
        let mut administrators = HashSet::new();
        for member in memberships.iter().filter(|member| member.role == Role::Admin) {
            let user = stored::<User>(ctx, &*self.context.store, &member.user_id).await?;
            if user.is_none_or(|user| user.value.agent != Some(true)) {
                administrators.insert(member.user_id.clone());
            }
        }
        Ok(administrators)
    }

    /// Why apply cannot request reviews, write an approval rule or merge in the project now; None while Milo may.
    ///
    /// It is a capability it needs that `capabilities` leave unconfirmed, or, on CodeCommit, no active project reviewer. A
    /// hold that only raises the rule needs no reviewer.
    pub(crate) async fn apply_halted(
        &self,
        ctx: &Ctx,
        project: &Project,
        capabilities: &Capabilities,
        raises_only: bool,
    ) -> Result<Option<String>> {
        let unconfirmed = apply_unconfirmed(capabilities);
        if unconfirmed.is_some() || project.connection.provider != Provider::Codecommit || raises_only {
            return Ok(unconfirmed);
        }
        let is_active = has_active(&self.reviewers(ctx, &project.id).await?);
        Ok((!is_active).then(|| NO_ACTIVE_REVIEWER.to_owned()))
    }

    /// Why the provider enforces no approval for a direct merge of the current head of an open CodeCommit pull request in
    /// apply that a request's change delivered: no project reviewer is active and Milo holds no rule on it. None otherwise,
    /// also for a head judged to need no approval.
    pub(crate) async fn unenforced(
        &self,
        ctx: &Ctx,
        project: &Project,
        pull: &Pull,
    ) -> Result<Option<&'static str>> {
        let is_held = !provider_identities(pull).is_empty();
        if !applies_on_codecommit(project) || pull.remote.state != RemotePullState::Open || is_held {
            return Ok(None);
        }
        let delivered = required::<Run>(ctx, &*self.context.store, &pull.run_id).await?.value;
        let needs_none = judged(pull).is_some_and(|judgment| {
            judgment.head_sha == pull.remote.head_sha
                && approval::required(judgment.required_approvals, &pull.remote) == 0.0
        });
        if !is_requested_change(&delivered) || needs_none {
            return Ok(None);
        }
        let is_active = has_active(&self.reviewers(ctx, &project.id).await?);
        Ok((!is_active).then_some(UNENFORCED))
    }
}

/// The identities of what Milo's confirmed reviewer requests leave on the provider.
pub(crate) fn provider_identities(pull: &Pull) -> &[String] {
    pull.provider_review.get().map_or(&[], |review| &review.identities)
}

pub(crate) fn is_active(reviewer: &ProjectReviewer) -> bool {
    reviewer.status == ProjectReviewerStatus::Active
}

pub(crate) fn has_active(reviewers: &[ProjectReviewer]) -> bool {
    reviewers.iter().any(is_active)
}

/// Whether the run is the change of a request.
pub(crate) fn is_requested_change(run: &Run) -> bool {
    run.kind == RunKind::Change && run.request_id.as_ref().is_some_and(|id| !id.is_empty())
}

/// Whether the CodeCommit rule on the pull request is not the one Milo set.
fn rule_differs(pull: &Pull, state: &PullReviewState, count: &ApprovalCount) -> bool {
    let rule = state.rule.as_ref();
    if (count.eligible.len() as f64) >= count.required {
        return !rule.is_some_and(|rule| is_requested_rule(pull, rule, count));
    }
    // While too few reviewers qualify, Milo keeps the rule it set before (or has none to set, since an empty pool accepts
    // anyone's approval): the shortage is the reason, and only a rule someone else removed, changed or overrode differs.
    match (rule, pull.provider_review.get()) {
        (Some(rule), Some(kept)) => {
            rule.overridden || kept.required != Some(rule.required) || !is_same_set(&rule.members, &kept.identities)
        }
        (Some(_), None) | (None, Some(_)) => true,
        (None, None) => false,
    }
}

/// Whether the rule is exactly the one Milo set for this head: the required count, a pool of exactly the reviewers it
/// requested, all still qualified, and no override.
fn is_requested_rule(pull: &Pull, rule: &ApprovalRule, count: &ApprovalCount) -> bool {
    let request = pull.review_request.get().filter(|request| request.head_sha == pull.remote.head_sha);
    !rule.overridden
        && rule.required == count.required
        && !rule.members.is_empty()
        && request.is_some_and(|request| is_same_set(&rule.members, &request.identities))
        && rule.members.iter().all(|member| count.eligible.contains(member))
}
