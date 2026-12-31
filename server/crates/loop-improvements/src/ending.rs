//! The end of an improvement batch, by an administrator or by Milo.

use base::Result;
use cstore::{Evolution, EvolutionStatus, Operation, RemotePullState, Role, Run, RunStatus};
use ctx::Ctx;
use domain::{Code, ensure};
use factory_loop_domain::{
    ACTIVE_STATUSES, BatchState, batch_pull, comparison_claimed, improvement_of, state_of_batch,
};
use jsjson::{JsStr, Object, Value, obj};
use loop_records::{owned, pull_standings, unsettled_publications};
use records::input::{bounded_text, positive_integer, strict_object};
use records::{Entry, listed, put, required, stored};
use store::atomic;

use crate::Improvements;
use crate::improvements::bundle_id;

/// The longest reason of an end, in code points.
const REASON_MAX: usize = 4_000;

const BASIS_MOVED_REASON: &str =
    "기준선이 바뀌어 이 개선 묶음을 게시할 수 없습니다. 묶은 지적은 다음 패턴 리뷰에서 다시 셉니다.";
const CLOSED_UNMERGED_REASON: &str = "개선 묶음 PR이 병합되지 않고 닫혔습니다.";

/// How a batch ended.
pub(crate) struct End<'a> {
    pub(crate) reason: &'a str,
    /// Who ended it; None for Milo.
    pub(crate) actor_id: Option<&'a str>,
    pub(crate) at: i64,
}

/// What an administrator's end states: the batch's revision they saw, and why it ends, trimmed.
fn read_end(input: &Value) -> Result<(f64, String)> {
    let input = strict_object(input, &["revision", "reason"])?;
    let revision = positive_integer(input, "revision")?;
    let reason = bounded_text(input.string("reason").map(JsStr::trim), 1, REASON_MAX)?;
    Ok((revision, reason.well_formed().into_owned()))
}

impl Improvements {
    /// An administrator ends a batch that is still in progress, with a reason; answers the batch as stored. The input is
    /// `{revision, reason}`.
    ///
    /// A queued or running batch stops as its run is cancelled; a completed one is published and compared no more. A batch
    /// whose comparison is starting, or whose bundle and comparison wait for a decision, cannot be ended (`not_ready`), nor
    /// one with a publication whose outcome is unknown (`outcome_unknown`), unless the read right before the end lets that
    /// publication end with the batch: its receipt is then recorded as `ended_with_batch`. A batch whose bundle was adopted
    /// is never ended. A refused end changes nothing.
    ///
    /// The reason is kept with the project's secrets redacted. The findings an ended batch held count again at the next
    /// pattern review.
    pub async fn end(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        run_id: &str,
        input: &Value,
    ) -> Result<Entry<Run>> {
        let (revision, reason) = read_end(input)?;
        let context = &*self.context;
        let store = &*context.store;
        context.project(ctx, actor_id, project_id, Role::Admin).await?;
        let run = owned::<Run>(ctx, store, project_id, run_id).await?.value;
        ensure(improvement_of(&run).is_some(), Code::NotFound)?;
        ensure(run.revision == revision, Code::Conflict)?;
        let read = &self.endable(ctx, &run).await?;
        let reason = &store.redact(ctx, project_id, &reason).await?;
        // Work still queued or running stops first, so nothing it would still do follows the end.
        let is_stopped = ACTIVE_STATUSES.contains(&run.status);
        if is_stopped {
            self.runs.cancel(ctx, actor_id, project_id, run_id, revision).await?;
        }
        let ended = context.write(ctx, actor_id, project_id, "improvement.ended", run_id, |ctx| async move {
            let ctx = &ctx;
            context.project(ctx, actor_id, project_id, Role::Admin).await?;
            let current = required::<Run>(ctx, store, run_id).await?;
            let end = End { reason, actor_id: Some(actor_id), at: context.now() };
            if is_stopped {
                let batch = improvement_of(&current.value).filter(|_| current.value.cancel_requested);
                ensure(batch.is_some_and(|batch| batch.ended.is_none()), Code::Conflict)?;
            } else {
                ensure(current.value.revision == revision, Code::Conflict)?;
                let publications = self.end_checks(ctx, &current.value).await?;
                ensure(are_as_read(&publications, read), Code::Conflict)?;
                for publication in &publications {
                    self.end_publication(ctx, publication, actor_id, &end).await?;
                }
            }
            put(ctx, store, ended_batch(current.object(), &end), current.value.revision).await
        });
        ended.await
    }

    /// Records that a publication whose outcome is unclear ended with its batch.
    async fn end_publication(
        &self,
        ctx: &Ctx,
        publication: &Entry<Operation>,
        actor_id: &str,
        end: &End<'_>,
    ) -> Result<()> {
        let store = &*self.context.store;
        let Operation { id, project_id, revision, .. } = &publication.value;
        let settlement = obj! {
            "actorId" => actor_id,
            "at" => end.at,
            "reason" => end.reason,
            "outcome" => "ended_with_batch",
        };
        let record = publication
            .object()
            .clone()
            .with("state", "confirmed")
            .with("result", Value::Null)
            .with("settlement", settlement)
            .with("updatedAt", end.at);
        put::<Operation>(ctx, store, record, *revision).await?;
        store.audit(ctx, project_id, actor_id, "external.settled_ended_with_batch", id, end.at)
    }

    /// Whether the batch may end, as a read right before the end shows it; answers its publications whose outcome is
    /// unclear, which end with it.
    ///
    /// It refuses as [`end_checks`](Self::end_checks) does, and with `outcome_unknown` unless each of those publications may
    /// end with the batch, as [`ImprovementDelivery`](loop_evolutions::ImprovementDelivery) tells, also when that read fails.
    pub(crate) async fn endable(&self, ctx: &Ctx, run: &Run) -> Result<Vec<Entry<Operation>>> {
        let unclear = self.end_checks(ctx, run).await?;
        for publication in &unclear {
            let ends = self.delivery.ends_with_batch(ctx, &publication.value).await;
            ensure(ends.unwrap_or(false), Code::OutcomeUnknown)?;
        }
        Ok(unclear)
    }

    /// Refuses the end (`not_ready`) unless the batch is still in progress, no comparison of it is starting and no bundle of
    /// it waits for a decision; a claim that outlived its lifetime is no one's and refuses nothing. It reads no provider, and
    /// answers the batch's publications that may have reached the provider unconfirmed.
    ///
    /// A completed batch that ended without activation while its pull request is closed or merged may still be ended while
    /// such a publication of it holds its logical change, so that the publication ends with it. A batch whose bundle was
    /// adopted is never ended.
    async fn end_checks(&self, ctx: &Ctx, run: &Run) -> Result<Vec<Entry<Operation>>> {
        let store = &*self.context.store;
        let improvement = improvement_of(run).ok_or(Code::NotFound)?;
        let bundle = match bundle_id(improvement) {
            Some(id) => stored::<Evolution>(ctx, store, id).await?.map(|bundle| bundle.value),
            None => None,
        };
        let pulls = pull_standings(ctx, store, &run.project_id).await?;
        let unclear = unsettled_publications(ctx, store, run).await?;
        let state = state_of_batch(run, &pulls, &bundle);
        let bundle = bundle.map(|bundle| bundle.status);
        // Its pull request closed or merged, or none was recorded: the request's one commit is that publication.
        let is_presented = batch_pull(run, &pulls).is_some_and(|pull| pull.remote.state == RemotePullState::Open);
        let is_held_by_publication = state == BatchState::Ended
            && !unclear.is_empty()
            && run.status == RunStatus::Completed
            && improvement.ended.is_none()
            && bundle != Some(EvolutionStatus::Adopted)
            && !is_presented;
        let is_comparing = comparison_claimed(improvement, self.context.now() as f64);
        let is_decidable = bundle == Some(EvolutionStatus::Proposed);
        let is_in_progress = state == BatchState::Open || is_held_by_publication;
        ensure(!is_comparing && !is_decidable && is_in_progress, Code::NotReady)?;
        Ok(unclear)
    }

    /// Ends a batch whose publication can no longer be admitted, because the project's basis, its baseline and the version
    /// that baseline adopted, moved since the batch started.
    ///
    /// Its changes rest on what is no longer the project's understanding, so it ends with that reason instead of holding the
    /// project's one improvement in progress for ever. A publication of it whose outcome is still unsettled keeps it, to be
    /// read back.
    pub(crate) async fn end_unpublishable(&self, ctx: &Ctx, run: &Run) -> Result<()> {
        let context = &*self.context;
        let store = &*context.store;
        let project = required(ctx, store, &run.project_id).await?.value;
        let has_moved = run.basis != context.basis(ctx, &project, None).await?;
        if !has_moved || !unsettled_publications(ctx, store, run).await?.is_empty() {
            return Ok(());
        }
        let ended = atomic(store, ctx, |ctx| async move {
            let ctx = &ctx;
            let current = required::<Run>(ctx, store, &run.id).await?;
            if current.value.improvement.as_ref().is_some_and(|batch| batch.ended.is_some()) {
                return Ok(());
            }
            let end = End { reason: BASIS_MOVED_REASON, actor_id: None, at: context.now() };
            put::<Run>(ctx, store, ended_batch(current.object(), &end), current.value.revision).await?;
            store.audit(ctx, &run.project_id, "system", "improvement.ended", &run.id, end.at)
        });
        ended.await
    }

    /// Ends the waiting bundle of each batch whose pull request was closed without merging, so that the batch is no longer in
    /// progress and its history says why.
    pub(crate) async fn close_unmerged(&self, ctx: &Ctx, project_id: &str) -> Result<()> {
        let store = &*self.context.store;
        let pulls = pull_standings(ctx, store, project_id).await?;
        for run in listed::<Run>(ctx, store, Some(project_id)).await? {
            let Some(bundle) = improvement_of(&run.value).and_then(bundle_id) else { continue };
            let pull = batch_pull(&run.value, &pulls);
            if pull.is_some_and(|pull| pull.remote.state == RemotePullState::Closed) {
                self.end_bundle(ctx, project_id, bundle, CLOSED_UNMERGED_REASON).await?;
            }
        }
        Ok(())
    }
}

/// Whether the publications are those that were read, each unchanged since.
fn are_as_read(publications: &[Entry<Operation>], read: &[Entry<Operation>]) -> bool {
    let was_read = |publication: &Entry<Operation>| {
        let Operation { id, revision, .. } = &publication.value;
        read.iter().any(|read| read.value.id == *id && read.value.revision == *revision)
    };
    publications.len() == read.len() && publications.iter().all(was_read)
}

/// The batch's run recording its end, which lets go of a comparison claim it still carries.
pub(crate) fn ended_batch(run: &Object, end: &End<'_>) -> Object {
    let mut improvement = run.object("improvement").cloned().unwrap_or_default();
    improvement.delete("comparing");
    let End { reason, actor_id, at } = *end;
    improvement.set("ended", obj! { "reason" => reason, "actorId" => Value::or_null(actor_id), "at" => at });
    run.clone().with("improvement", improvement).with("updatedAt", at)
}
