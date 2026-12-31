//! What the outcome of a publication leaves on its pull request and its run.

use base::Result;
use cstore::{
    Operation, OperationState, Project, Pull, PullMergeState, RemotePull, RemotePullState, Role, Run, RunKind,
    User, WriteSettlementOutcome,
};
use ctx::Ctx;
use domain::{Code, ensure, run_ended};
use jsjson::{Object, Value, parse};
use records::{Entry, listed, put, required, stored, unique};
use review_domain::business_verification_passed;
use store::atomic;

use crate::delivery::Delivery;
use crate::observed::{remote_value, set_merge_state};
use crate::publication::{Publication, is_open};
use crate::publication_body::{BOOTSTRAP_REVIEW, MANUAL_REVIEW, is_bootstrap, with_template_error};
use crate::repository::WrittenHead;
use crate::writes::recorded_heads;

/// What a recorded publication leaves on its pull request.
pub(crate) struct PublishedPull<'a> {
    pub run_id: &'a str,
    pub logical_key: &'a str,
    /// The pull request as the provider shows it.
    pub remote: &'a RemotePull,
    /// The head Milo published; None when nothing it published is the pull request's head.
    pub head: Option<&'a str>,
    /// Every head Milo published on the branch.
    pub heads: Vec<String>,
    /// Whether the run's own evidence proves the published changes.
    pub is_verified: bool,
    /// Whether the run's scenario results were produced for exactly the published change.
    pub is_proved: bool,
}

impl PublishedPull<'_> {
    /// The record of the pull request, over the current one or a new entity.
    ///
    /// A new head needs its own reviewer request and approval count, and a new diff is reviewed again; the human floor
    /// stays while the pull request is open.
    pub(crate) fn record(self, base: Object, now: i64) -> Object {
        let kept = ["tierFloor", "tierLabel", "tierComment"].map(|key| match base.member(key) {
            Value::Undefined => Value::Null,
            value => value.clone(),
        });
        let [floor, label, comment] = kept;
        let is_head = self.head == Some(&*self.remote.head_sha);
        let is_merged = self.remote.state == RemotePullState::Merged;
        let mut record = base
            .with("runId", self.run_id)
            .with("logicalKey", self.logical_key)
            .with("remote", remote_value(self.remote))
            .with("testedHeadSha", Value::or_null(self.head.filter(|_| self.is_verified)))
            .with("publishedHeadSha", Value::or_null(self.head))
            .with("publishedHeads", self.heads)
            .with("developmentPassed", self.is_verified && is_head)
            .with("provedHeadSha", Value::or_null(self.head.filter(|_| self.is_proved)))
            .with("reviewRequest", Value::Null)
            .with("approvals", Value::Null)
            .with("tierJudgment", Value::Null)
            .with("tierBasis", Value::Null)
            .with("tierFloor", floor)
            .with("tierLabel", label)
            .with("tierComment", comment);
        set_merge_state(&mut record, if is_merged { PullMergeState::Merged } else { PullMergeState::NotRequested });
        record.with("updatedAt", now)
    }
}

impl Delivery {
    /// Records what the write left as the pull request of its logical change, and the run as delivered.
    pub(crate) async fn record_publication(
        &self,
        ctx: &Ctx,
        actor: &User,
        project: &Project,
        publication: &Publication<'_>,
        draft: bool,
        written: &WrittenHead,
    ) -> Result<Entry<Pull>> {
        let context = &*self.context;
        let store = &*context.store;
        let (Publication { run, logical_key, .. }, project_id) = (*publication, &*project.id);
        let (head, remote_id) = (&*written.written.head_sha, &*written.written.remote_id);
        let is_change = run.value.kind == RunKind::Change;
        // Development checks count for the published head only when the run's own evidence proves these changes.
        let is_verified = !draft && is_change && business_verification_passed(run.object());
        let transaction = atomic(store, ctx, |ctx| async move {
            context.project(&ctx, &actor.id, project_id, Role::Viewer).await?;
            let mut pulls = listed::<Pull>(&ctx, store, Some(project_id)).await?;
            pulls.retain(|pull| pull.value.logical_key == logical_key);
            let is_recorded = |pull: &&Entry<Pull>| pull.value.remote.remote_id == remote_id;
            ensure(!pulls.iter().any(|pull| is_open(&pull.value) && !is_recorded(&pull)), Code::Conflict)?;
            let current = pulls.iter().find(is_recorded);
            let mut heads = current.map(|current| recorded_heads(&current.value)).unwrap_or_default();
            heads.push(head.to_owned());
            let published = PublishedPull {
                run_id: &run.value.id,
                logical_key,
                remote: written.now(),
                head: Some(head),
                heads: unique(heads),
                is_verified,
                is_proved: is_change,
            };
            let base = match current {
                Some(current) => current.object().clone(),
                None => context.new_entity(project_id)?.object(),
            };
            let expected = current.map_or(0.0, |current| current.value.revision);
            let pull = put::<Pull>(&ctx, store, published.record(base, context.now()), expected).await?;
            let latest = required::<Run>(&ctx, store, &run.value.id).await?;
            let ended = self.record_delivered(&ctx, &latest, &pull.value.id, draft, None).await?;
            store.audit(&ctx, project_id, &actor.id, "publication.recorded", &pull.value.id, context.now())?;
            let is_merge = is_first_merge(written.now(), current.map(|current| &current.value));
            Ok((pull, ended, is_merge))
        });
        let (pull, ended, is_merge) = transaction.await?;
        self.observe_end(ended.as_ref());
        self.follow_recorded(ctx, actor, &pull, is_merge).await;
        required(ctx, store, &pull.value.id).await
    }

    /// What follows recording a write on its pull request: a merge the record shows for the first time is followed up, and
    /// the tier label of the previous diff is removed, since the new one has no review tier yet.
    pub(crate) async fn follow_recorded(&self, ctx: &Ctx, actor: &User, pull: &Entry<Pull>, is_merge: bool) {
        if is_merge {
            self.follow_merge(ctx, pull, true).await;
        }
        self.release_tier_label(ctx, actor, pull).await;
    }

    /// The pull request that already records the confirmed outcome of the receipt as the run's result: the run links it and
    /// Milo recorded the head the receipt confirmed on it, or an administrator settled the receipt as applied (rewritten by
    /// a person, or with no commit of its own identified). None while that outcome is not recorded yet.
    pub(crate) async fn recorded_result(
        &self,
        ctx: &Ctx,
        run: &Run,
        receipt: Option<&Entry<Operation>>,
    ) -> Result<Option<Entry<Pull>>> {
        let Some(receipt) = receipt.map(|receipt| &receipt.value) else { return Ok(None) };
        let Some(result_id) = run.result_id.as_deref().filter(|id| !id.is_empty()) else { return Ok(None) };
        let Some(result) = confirmed_result(receipt)? else { return Ok(None) };
        let Some(pull) = stored::<Pull>(ctx, &*self.context.store, result_id).await? else { return Ok(None) };
        let is_applied = receipt.settlement.get().is_some_and(|settlement| {
            matches!(settlement.outcome, WriteSettlementOutcome::Rewritten | WriteSettlementOutcome::Unidentified)
        });
        let recorded = &pull.value;
        let is = |member: &str, text: &str| result.member(member).as_js().is_some_and(|value| value == text);
        let has_head = match result.member("headSha") {
            head if head.is_nullish() => recorded.published_head_sha.is_none(),
            _ => {
                let mut heads = recorded.published_heads.iter().flatten().chain(&recorded.published_head_sha);
                heads.any(|head| is("headSha", head))
            }
        };
        let is_result = is("remoteId", &recorded.remote.remote_id) && (is_applied || has_head);
        Ok(is_result.then_some(pull))
    }

    /// Records a lost publication that a read-back settled on a head an earlier write produced and that already holds
    /// exactly the tree this write intended. Nothing new reached the code, so the pull request keeps its run, its proved and
    /// checked head, its review tier, approvals and labels: the run only learns where its changes are delivered. The pull
    /// request is then read again like any refresh.
    pub(crate) async fn settle_on_unchanged(
        &self,
        ctx: &Ctx,
        actor: &User,
        project: &Project,
        publication: &Publication<'_>,
        draft: bool,
        remote: &RemotePull,
    ) -> Result<Entry<Pull>> {
        let Publication { run, logical_key, .. } = *publication;
        let context = &*self.context;
        let store = &*context.store;
        let transaction = atomic(store, ctx, |ctx| async move {
            context.project(&ctx, &actor.id, &project.id, Role::Viewer).await?;
            let mut pulls = listed::<Pull>(&ctx, store, Some(&project.id)).await?;
            pulls.retain(|pull| pull.value.logical_key == logical_key);
            let is_settled_on = |pull: &Entry<Pull>| pull.value.remote.remote_id == remote.remote_id;
            let has_other = pulls.iter().any(|pull| is_open(&pull.value) && !is_settled_on(pull));
            let pull = pulls.into_iter().find(is_settled_on).ok_or(Code::OutcomeUnknown)?;
            ensure(!has_other, Code::Conflict)?;
            let latest = required::<Run>(&ctx, store, &run.value.id).await?;
            let ended = self.record_delivered(&ctx, &latest, &pull.value.id, draft, None).await?;
            store.audit(&ctx, &project.id, &actor.id, "publication.recorded", &pull.value.id, context.now())?;
            Ok((pull, ended))
        });
        let (pull, ended) = transaction.await?;
        self.observe_end(ended.as_ref());
        // The record is made; a refresh the provider cannot answer now is repeated by the next poll.
        Ok(self.refresh(ctx, actor, &project.id, &pull.value.id).await.unwrap_or(pull))
    }

    /// Records, in the caller's transaction, the run once its publication's remote result is recorded on the pull request
    /// `result_id`.
    ///
    /// A baseline run keeps its baseline result, whose record links its initialization pull request; a draft waits for
    /// manual review. `reason` replaces the publication's own, and a template error the run ended on stays in front of
    /// either (see [`with_template_error`]). Answers the run when this write ended it, such as one that waited for its
    /// publication, for the caller to report once its transaction committed; a run whose step already ended it keeps the
    /// one end that step counted.
    pub(crate) async fn record_delivered(
        &self,
        ctx: &Ctx,
        latest: &Entry<Run>,
        result_id: &str,
        draft: bool,
        reason: Option<&str>,
    ) -> Result<Option<Entry<Run>>> {
        let run = &latest.value;
        let mut next = latest.object().clone();
        if run.kind != RunKind::Baseline {
            next.set("resultId", result_id);
        }
        let (status, stage) = match (run.cancel_requested, draft) {
            (true, _) => ("cancelled", "remote_result_confirmed"),
            (false, true) => ("completed", "draft_published"),
            (false, false) => ("completed", "published"),
        };
        let review = if is_bootstrap(run) { BOOTSTRAP_REVIEW } else { MANUAL_REVIEW };
        let reason = with_template_error(run, reason.or(draft.then_some(review)));
        let next = next
            .with("status", status)
            .with("stage", stage)
            .with("reason", Value::or_null(reason))
            .with("updatedAt", self.context.now());
        let delivered = put::<Run>(ctx, &*self.context.store, next, run.revision).await?;
        Ok((!run_ended(run.status)).then_some(delivered))
    }
}

/// Whether the provider shows as merged what Milo's record, if any, does not show merged yet.
pub(crate) fn is_first_merge(remote: &RemotePull, recorded: Option<&Pull>) -> bool {
    let is_merged = |remote: &RemotePull| remote.state == RemotePullState::Merged;
    is_merged(remote) && !recorded.is_some_and(|recorded| is_merged(&recorded.remote))
}

/// The pull request a confirmed receipt keeps; None while it is not confirmed or keeps none.
pub(crate) fn confirmed_result(receipt: &Operation) -> Result<Option<Value>> {
    let result = receipt.result.as_deref().filter(|result| !result.is_empty());
    let result = result.filter(|_| receipt.state == OperationState::Confirmed);
    Ok(result.map(parse).transpose()?)
}

/// The head a confirmed receipt keeps.
pub(crate) fn confirmed_head(receipt: &Operation) -> Result<Option<String>> {
    let result = confirmed_result(receipt)?.unwrap_or_default();
    Ok(result.member("headSha").as_js().map(|head| head.well_formed().into_owned()))
}
