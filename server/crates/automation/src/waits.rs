//! The reasons Milo's screen shows for what an open pull request waits for or is stopped by.

use base::Result;
use cstore::{
    ApprovalCount, Project, ProjectReviewMode, ProjectStatus, Pull, PullMergeState, RemotePullState, User,
};
use ctx::Ctx;
use jsjson::{Object, Value};
use records::{Entry, put, required};
use review_domain::{NO_ADMINISTRATOR, NOTICE_ONLY, REVIEW_AGAIN, UNENFORCED};
use reviewtier::review_mode;
use store::atomic;

use crate::automation::Automation;
use crate::written::approval_object;

impl Automation {
    /// Records why Milo waits for or never merges a judged pull request (a reviewer shortage, a weakening change), with the
    /// approvals it counted, unless the record shows that already: the same approvals, and every one of the reasons under
    /// the state or under blocked.
    pub(crate) async fn show_wait(
        &self,
        ctx: &Ctx,
        id: &str,
        state: PullMergeState,
        reasons: &[String],
        approvals: Option<&ApprovalCount>,
    ) -> Result<()> {
        let current = self.pull(ctx, id).await?;
        let shown = &current.value;
        let approvals = approvals.map(approval_object);
        let has_same_approvals = approvals.as_ref().is_none_or(|approvals| {
            current.object().object("approvals").is_some_and(|shown| shown.to_json() == approvals.to_json())
        });
        let has_state = shown.merge_state == state || shown.merge_state == PullMergeState::Blocked;
        if has_state && has_same_approvals && reasons.iter().all(|reason| shown.merge_reasons.contains(reason)) {
            return Ok(());
        }
        let mut changes = Object::new();
        if let Some(approvals) = approvals {
            changes.set("approvals", approvals);
        }
        changes.set("mergeState", state.as_str());
        changes.set("mergeReasons", reasons);
        self.record(ctx, id, changes).await
    }

    /// Keeps the reason a pull request's head has no provider enforcement (see [`Automation::unenforced`]) shown while it
    /// holds, and drops it once it no longer does: among the merge reasons Milo's screen shows, and on an open pull request
    /// that has no Milo comment while the reason holds, or whose Milo comment shows no tier and carries the other notice.
    pub(crate) async fn show_enforcement(&self, ctx: &Ctx, actor: &User, pull: &Pull) -> Result<Entry<Pull>> {
        let store = &*self.context.store;
        let project = required::<Project>(ctx, store, &pull.project_id).await?.value;
        let is_unenforced = self.unenforced(ctx, &project, pull).await?.is_some();
        let outdated = if is_unenforced { &NOTICE_ONLY.without } else { &NOTICE_ONLY.with };
        let is_outdated = match pull.tier_comment.get() {
            Some(comment) => outdated.contains(&comment.digest),
            None => is_unenforced,
        };
        if pull.remote.state == RemotePullState::Open && is_outdated {
            self.invalidate_display(ctx, actor, pull, REVIEW_AGAIN).await?;
        }
        let recording = atomic(store, ctx, |ctx| async move {
            let current = self.pull(&ctx, &pull.id).await?;
            let mut reasons = current.value.merge_reasons.clone();
            if shows(&reasons, UNENFORCED) == is_unenforced {
                return Ok(());
            }
            if is_unenforced {
                reasons.push(UNENFORCED.to_owned());
            } else {
                reasons.retain(|reason| reason != UNENFORCED);
            }
            self.put_reasons(&ctx, &current, None, &reasons).await
        });
        recording.await?;
        self.pull(ctx, &pull.id).await
    }

    /// Shows on an open pull request of an active project in apply whether Milo stops merging and landing it because the
    /// project has no enabled administrator.
    ///
    /// While it has none, Milo's screen shows blocked with that reason beside the others, and once an administrator is back
    /// the reason is dropped. Nothing is written when the record shows that already.
    pub async fn show_administered(&self, ctx: &Ctx, id: &str, is_missing: bool) -> Result<()> {
        let store = &*self.context.store;
        let recording = atomic(store, ctx, |ctx| async move {
            let current = self.pull(&ctx, id).await?;
            let pull = &current.value;
            let is_shown = shows(&pull.merge_reasons, NO_ADMINISTRATOR);
            let mut reasons = pull.merge_reasons.clone();
            reasons.retain(|reason| reason != NO_ADMINISTRATOR);
            let state = if is_missing {
                let project = required::<Project>(&ctx, store, &pull.project_id).await?.value;
                let applies = pull.remote.state == RemotePullState::Open
                    && project.status == ProjectStatus::Active
                    && review_mode(&project) == ProjectReviewMode::Apply;
                if !applies || (is_shown && pull.merge_state == PullMergeState::Blocked) {
                    return Ok(());
                }
                reasons.push(NO_ADMINISTRATOR.to_owned());
                PullMergeState::Blocked
            } else if !is_shown {
                return Ok(());
            } else if pull.merge_state == PullMergeState::Merged {
                PullMergeState::Merged
            } else {
                PullMergeState::NotRequested
            };
            self.put_reasons(&ctx, &current, Some(state), &reasons).await
        });
        recording.await
    }

    /// Writes, in the caller's transaction, the merge state (None keeps the recorded one) and the reasons for it.
    pub(crate) async fn put_reasons(
        &self,
        ctx: &Ctx,
        current: &Entry<Pull>,
        state: Option<PullMergeState>,
        reasons: &[String],
    ) -> Result<()> {
        let mut next = current.object().clone();
        if let Some(state) = state {
            next.set("mergeState", state.as_str());
        }
        let next = next.with("mergeReasons", Value::from(reasons)).with("updatedAt", self.context.now());
        put::<Pull>(ctx, &*self.context.store, next, current.value.revision).await.map(drop)
    }
}

pub(crate) fn shows(reasons: &[String], reason: &str) -> bool {
    reasons.iter().any(|shown| shown == reason)
}
