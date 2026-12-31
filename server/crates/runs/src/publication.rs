//! The publication of a change run whose work ended with changes.

use base::{Error, Result};
use connectors::source::CommitLimitExceeded;
use cstore::{Run, RunKind, RunStatus, WorkRequest};
use ctx::Ctx;
use domain::{Code, RequestHeld, code_of, contended};
use records::{Entry, required, stored};
use requests::{is_held, require_premise_confirmation, successor_revision, wants_no_change};
use store::atomic;
use tickets::Reviews;

use crate::Runs;
use crate::admission::SUPERSEDED_INPUT;
use crate::execution::uncontended;
use crate::support::named;

/// Whether the run is ended change work with changes of its own to publish.
pub(crate) fn is_publishable(run: &Run) -> bool {
    run.kind == RunKind::Change
        && !run.changes.is_empty()
        && !run.cancel_requested
        && matches!(run.status, RunStatus::Completed | RunStatus::Failed)
        && run.stage != "conflict"
        && run.benchmark.is_none()
}

/// The stage of work whose publication is still to be made or to be confirmed.
const WAITING_STAGE: &str = "publication_waiting";

/// Whether the change's publication was recorded since its work ended.
fn is_delivered(run: &Run) -> bool {
    run.result_id.is_some() && matches!(&*run.stage, "published" | "draft_published" | "remote_result_confirmed")
}

/// Whether the run is an ended change whose publication is still to be made: a hold of its request kept it back, which left
/// it in the stage that waits for one, or its step was lost, or its writes to contention, before a completed change had any
/// outcome. The record of other failed work does not tell whether its last round was accepted.
pub(crate) fn is_unpublished(run: &Run) -> bool {
    let is_lost = run.status == RunStatus::Completed && run.result_id.is_none();
    is_publishable(run) && (is_lost || run.stage == WAITING_STAGE)
}

/// The request whose ended change is still to be published (see [`is_unpublished`]); an improvement batch, which its own
/// pass presents, has none.
pub(crate) fn unpublished_request(run: &Run) -> Option<&str> {
    named(&run.request_id).filter(|_| is_unpublished(run) && run.improvement.is_none())
}

impl Runs {
    /// Publishes the ended change run, or records why it waits for its publication. While contention keeps that from being
    /// written, a change a later step would publish (see [`is_unpublished`]) is left as it is, and the failure answered; any
    /// other waits visibly for its publication instead.
    ///
    /// The change of a held request is left for the first pass after the hold.
    pub(crate) async fn publish_change(&self, ctx: &Ctx, run_id: &str, ended: &Entry<Run>) -> Result<()> {
        let Some(follower) = self.follower() else { return Ok(()) };
        let run = &ended.value;
        let failure = match uncontended(ctx, || follower.change_ended(ctx, run)).await {
            Ok(()) => return Ok(()),
            Err(failure) if failure.has::<RequestHeld>() => {
                return uncontended(ctx, || self.leave_for_hold(ctx, run_id)).await;
            }
            Err(failure) if !contended(&failure) => failure,
            Err(failure) if is_unpublished(run) => return Err(failure),
            Err(_) => Code::NotReady.error(),
        };
        uncontended(ctx, || self.record_refused_publication(ctx, run_id, run, &failure)).await
    }

    /// Leaves the ended change to be published once its request's hold ends (see [`is_unpublished`]).
    async fn leave_for_hold(&self, ctx: &Ctx, run_id: &str) -> Result<()> {
        let left = self.change_run(ctx, run_id, |current| {
            let is_new = is_publishable(&current.value) && current.value.stage != WAITING_STAGE;
            is_new.then(|| current.object().clone().with("stage", WAITING_STAGE).with("updatedAt", self.now()))
        });
        left.await.map(drop)
    }

    /// Whether the change waits for its publication until its request's hold ends.
    pub(crate) async fn waits_for_hold(&self, ctx: &Ctx, run: &Run) -> Result<bool> {
        let Some(request_id) = unpublished_request(run) else { return Ok(false) };
        let store = &*self.context.store;
        match stored::<WorkRequest>(ctx, store, request_id).await? {
            Some(request) => {
                Ok(is_held(ctx, store, &request.value).await?
                    && !wants_no_change(ctx, store, &request.value).await?)
            }
            None => Ok(false),
        }
    }

    /// Makes, in a process that executes work itself, the publications its completed changes still wait for and no hold
    /// keeps back. A conductor's work is left to the dispatcher (see [`dispatch`](Runs::dispatch)).
    pub(crate) async fn publish_left(&self, ctx: &Ctx) -> Result<()> {
        for run in self.listed_runs(ctx, None).await? {
            let run = &run.value;
            let is_left = unpublished_request(run).is_some() && !run.conductor.is_value();
            if is_left && self.running_work(&run.id).is_none() && !self.waits_for_hold(ctx, run).await? {
                self.spawn_from_stored(&run.id);
            }
        }
        Ok(())
    }

    /// Records a change run whose publication failed as waiting for its publication, with the failure's code. A publication
    /// past the provider's commit limits wrote nothing; the delivery ended the run with why. A publication refused because the
    /// branch moved returns a ready request to confirmation against the current source instead of leaving it advertised while
    /// neither publication nor new work can succeed.
    ///
    /// Unless its write may have been made, a change that can never be published ends instead, so it does not keep later work
    /// of its logical request from starting: that request asks for no change any more, or a newer input revision replaced the
    /// one the change was made for and what it rests on no longer holds. A change that was published, or work that was
    /// resumed, meanwhile stays as it is.
    async fn record_refused_publication(
        &self,
        ctx: &Ctx,
        run_id: &str,
        ended: &Run,
        failure: &Error,
    ) -> Result<()> {
        if failure.has::<CommitLimitExceeded>() {
            return Ok(());
        }
        let code = code_of(failure);
        let branch_sha = match named(&ended.request_id) {
            Some(_) if code == Code::Conflict => self.branch_now(ctx, ended).await.ok(),
            _ => None,
        };
        let moved_to = &branch_sha.filter(|sha| !sha.is_empty());
        let store = &*self.context.store;
        let recording = atomic(store, ctx, |ctx| async move {
            let current = self.required_run(&ctx, run_id).await?;
            let run = &current.value;
            if is_delivered(run) || matches!(run.status, RunStatus::Queued | RunStatus::Running) {
                return Ok(());
            }
            let (is_unwanted, is_replaced) = match named(&run.request_id).filter(|_| code != Code::OutcomeUnknown) {
                Some(request_id) => {
                    let request = required::<WorkRequest>(&ctx, store, request_id).await?.value;
                    let is_replaced = successor_revision(&ctx, store, &request).await?.is_some();
                    (wants_no_change(&ctx, store, &request).await?, is_replaced)
                }
                None => (false, false),
            };
            if is_replaced && !is_unwanted && code == Code::Conflict {
                return self.put_superseded(&ctx, &current, SUPERSEDED_INPUT).await.map(drop);
            }
            let (status, stage) = match run.status {
                _ if !is_unwanted => (RunStatus::AwaitingExternal, WAITING_STAGE),
                RunStatus::Failed => (RunStatus::Failed, "cancelled"),
                _ => (RunStatus::Cancelled, "cancelled"),
            };
            let recorded = current
                .object()
                .clone()
                .with("status", status.as_str())
                .with("stage", stage)
                .with("reason", code.as_str())
                .with("updatedAt", self.now());
            self.put_run(&ctx, recorded, run.revision).await?;
            match (moved_to.as_ref().filter(|sha| **sha != run.source_sha), named(&run.request_id)) {
                (Some(sha), Some(request_id)) if !is_unwanted => {
                    self.confirm_premises(&ctx, request_id, &run.actor_id, sha).await
                }
                _ => Ok(()),
            }
        });
        recording.await
    }

    /// The commit the project's branch is at now, read as the run's actor.
    pub(crate) async fn branch_now(&self, ctx: &Ctx, run: &Run) -> Result<String> {
        let actor = self.context.user(ctx, &run.actor_id).await?;
        Ok(self.context.current_source(ctx, &actor.id, &run.project_id).await?.branch_sha)
    }

    /// Returns a ready request whose source moved to confirmation of its changed premises, inside the caller's transaction
    /// (see [`require_premise_confirmation`]).
    pub(crate) async fn confirm_premises(
        &self,
        ctx: &Ctx,
        request_id: &str,
        actor_id: &str,
        branch_sha: &str,
    ) -> Result<()> {
        let request = required::<WorkRequest>(ctx, &*self.context.store, request_id).await?.value;
        let reviews = Reviews(self.context.clone());
        require_premise_confirmation(ctx, &self.context, &reviews, &request, actor_id, branch_sha).await.map(drop)
    }
}
