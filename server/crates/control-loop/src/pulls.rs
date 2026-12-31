//! The reconciliation of one pull request as its project's processing mode allows.

use std::collections::HashSet;

use base::Result;
use cstore::{
    Project, ProjectReviewMode, ProjectStatus, Provider, Pull, PullTierJudgmentStatus, RemotePullState, Run,
    RunKind,
};
use ctx::Ctx;
use delivery::pull_work_stops;
use platform::LogKeys;
use records::{Entry, listed, required, stored};
use reviewtier::{applies_on_codecommit, review_mode};

use crate::control_loop::Loop;
use crate::understanding::named;

impl Loop {
    /// Whether Milo still reads the pull request once it is recorded closed: one of a request's change on a provider where
    /// a person may reopen it, which Milo then reconciles again, its tier approvals and a person's merge of it included.
    ///
    /// A closed CodeCommit pull request stays closed: the provider moves a status only from OPEN to OPEN or CLOSED, or from
    /// CLOSED to CLOSED. One a later pull request of the same logical change superseded is read as well, and the read
    /// records only its end (see [`Delivery::refresh`](delivery::Delivery::refresh)): one a person reopens stays closed in
    /// Milo's record and never becomes Milo's open pull request of the change again beside the later one, while a person's
    /// merge of it is recorded with who made it.
    async fn rereads_closed(&self, ctx: &Ctx, pull: &Pull) -> Result<bool> {
        let store = &*self.context.store;
        if pull.remote.state != RemotePullState::Closed {
            return Ok(false);
        }
        let project = stored::<Project>(ctx, store, &pull.project_id).await?;
        if project.is_none_or(|project| project.value.connection.provider == Provider::Codecommit) {
            return Ok(false);
        }
        let run = stored::<Run>(ctx, store, &pull.run_id).await?;
        Ok(run.is_some_and(|run| run.value.kind == RunKind::Change && named(&run.value.request_id).is_some()))
    }

    /// Reads a pull request that is not merged again and processes it as its processing mode allows: classified, merged and
    /// landed in apply mode under an enabled administrator, its provider merge queue withdrawn once the change no longer
    /// stands. A pull request that stays closed gets nothing more; one the read found merged has its merge recorded.
    pub(crate) async fn reconcile_pull(&self, ctx: &Ctx, pull: &Entry<Pull>) -> Result<()> {
        let store = &*self.context.store;
        let automation = &self.services.automation;
        let Pull { id, project_id, run_id, .. } = &pull.value;
        let was_open = pull.value.remote.state == RemotePullState::Open;
        if !was_open && !self.rereads_closed(ctx, &pull.value).await? {
            return Ok(());
        }
        let run = required::<Run>(ctx, store, run_id).await?.value;
        let project = required::<Project>(ctx, store, project_id).await?.value;
        // A project that is not active had its merge queues withdrawn and gets nothing else.
        if project.status != ProjectStatus::Active {
            return Ok(());
        }
        let admin = self.context.administrator(ctx, project_id).await?;
        // The pull request shows why nothing goes on when nobody may reconcile it.
        let Some(user) = automation.reconciler(ctx, &pull.value).await? else { return Ok(()) };
        let current = self.services.delivery.refresh(ctx, &user, project_id, id).await?;
        if !was_open && current.value.remote.state != RemotePullState::Open {
            return Ok(());
        }
        let is_applying = review_mode(&project) == ProjectReviewMode::Apply;
        if current.value.remote.merge_queued && self.stops_merge(ctx, is_applying, &run, &current).await? {
            let Some(admin) = &admin else { return Ok(()) };
            automation.cancel_queued(ctx, admin, project_id, id).await?;
        }
        // Tier processing is idempotent: it reviews only a changed state and writes only differences.
        let classified = automation.classify(ctx, &user, project_id, id).await?.value;
        // Without an enabled administrator Milo neither merges nor lands it, and shows why.
        automation.show_administered(ctx, id, is_applying && admin.is_none()).await?;
        let Some(admin) = admin.filter(|_| is_applying) else { return Ok(()) };
        let judgment = classified.tier_judgment.get();
        let is_judged = judgment.is_some_and(|judgment| judgment.status == PullTierJudgmentStatus::Judged);
        if is_judged && classified.remote.state == RemotePullState::Open {
            // The pull request shows what refused the merge.
            let _ = automation.merge(ctx, &admin, project_id, id).await;
        }
        // Milo also lands it: it runs failed required CI again once per head and integrates a target that moved. A refused
        // or unclear step leaves the pull request as it was.
        let latest = required::<Pull>(ctx, store, id).await?;
        if latest.value.remote.state != RemotePullState::Open {
            return Ok(());
        }
        self.services.landing.consider(ctx, &admin, &project, &latest).await
    }

    /// Whether a merge Milo queued stops: outside apply mode, once the run's cancellation was asked, once the request no
    /// longer stands behind the change (held, cancelled, replaced, analysed again or awaiting confirmation) or once the
    /// judgment it rested on no longer holds.
    async fn stops_merge(&self, ctx: &Ctx, is_applying: bool, run: &Run, current: &Entry<Pull>) -> Result<bool> {
        if !is_applying || run.cancel_requested {
            return Ok(true);
        }
        let waits = &*self.services.ticket_waits;
        if !pull_work_stops(ctx, &*self.context.store, waits, run, false).await?.is_empty() {
            return Ok(true);
        }
        if named(&current.value.merge_operation_key).is_none() {
            return Ok(false);
        }
        Ok(!self.services.automation.is_current(ctx, current).await?)
    }

    /// Keeps, at every scheduled pass, the hold of each open pull request that `due` leaves out (see
    /// [`reconcile_head`](Loop::reconcile_head)). One whose read failed is reconciled at its project's next tick.
    pub(crate) async fn reconcile_heads(&self, ctx: &Ctx, due: &HashSet<String>) -> Result<()> {
        for pull in listed::<Pull>(ctx, &*self.context.store, None).await? {
            let project_id = &pull.value.project_id;
            if pull.value.remote.state != RemotePullState::Open || due.contains(project_id) {
                continue;
            }
            let reconciled = Box::pin(self.reconcile_head(ctx, &pull)).await;
            let keys = LogKeys { project_id: Some(project_id), ..LogKeys::default() };
            self.log_failed("pull_head", reconciled, keys);
        }
        Ok(())
    }

    /// Reads an open pull request of an active CodeCommit project in apply mode again and gives it tier processing when its
    /// head needs one.
    ///
    /// That is a head that moved since it was recorded, or one neither judged nor held: a head another read recorded first,
    /// a pull request's first head, a hold the provider refused or whose answer was lost. Tier processing holds it to the
    /// high tier's approvals until it is judged and settles a hold write left unclear by reading it back. A judged head
    /// whose recorded rule is not the one its judgment sets, as after a raise or withdrawal of its floor whose tier
    /// processing failed or a judged rule the provider refused, gets that rule written as well. Any other head gets nothing
    /// more: the rest of its reconciliation waits for its project's tick.
    ///
    /// In every other active project a tier shown on the provider whose judgment is gone is withdrawn.
    async fn reconcile_head(&self, ctx: &Ctx, pull: &Entry<Pull>) -> Result<()> {
        let automation = &self.services.automation;
        let Pull { id, project_id, .. } = &pull.value;
        let project = &required::<Project>(ctx, &*self.context.store, project_id).await?.value;
        if project.status != ProjectStatus::Active || !applies_on_codecommit(project) {
            if !automation.voided(ctx, &pull.value, project).await? {
                return Ok(());
            }
            let Some(user) = automation.reconciler(ctx, &pull.value).await? else { return Ok(()) };
            return automation.withdraw_voided(ctx, &user, project_id, id).await;
        }
        let Some(user) = automation.reconciler(ctx, &pull.value).await? else { return Ok(()) };
        let current = self.services.delivery.refresh(ctx, &user, project_id, id).await?;
        if current.value.remote.state != RemotePullState::Open {
            return Ok(());
        }
        let needs_processing = current.value.remote.head_sha != pull.value.remote.head_sha
            || automation.unheld(ctx, &current).await?
            || automation.unruled(ctx, &current, project).await?
            || automation.voided(ctx, &current.value, project).await?;
        if needs_processing {
            automation.classify(ctx, &user, project_id, id).await?;
        }
        Ok(())
    }
}
