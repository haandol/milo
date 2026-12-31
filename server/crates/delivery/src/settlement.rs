//! The settlement of a write whose outcome reads cannot establish, by an administrator who checked the provider.

use base::Result;
use cstore::{
    Baseline, BaselineStatus, Operation, OperationKind, OperationState, Project, Pull, PullMergeState, RemotePull,
    RemotePullState, Role, Run, RunKind, RunStatus, User, WriteIntent, WriteSettlementOutcome,
};
use ctx::Ctx;
use domain::{Code, ensure, fail};
use jsjson::{Object, Value, obj, stringify};
use records::{Entry, listed, put, required, same, stored, unique};

use crate::delivery::Delivery;
use crate::observed::{observed_pull, remote_value, set_merge_state};
use crate::outcome::{PublishedPull, is_first_merge};
use crate::publication::is_open;
use crate::repository::{Below, IntendedTree, OwnPull, Repository};
use crate::writes::{is_past_admission, is_settleable, is_settleable_merge, may_settle, recorded_heads};

/// What a run whose publication an administrator settled as not applied says while it waits to be delivered again.
const NOT_APPLIED_REASON: &str = "관리자가 PR 전달을 미반영으로 확정했습니다. 다시 전달할 수 있습니다.";

/// What the run says of a publication settled as rewritten by a person.
pub(crate) const REWRITTEN_REASON: &str =
    "관리자가 사람이 다시 쓴 PR로 확정했습니다. Milo가 게시하거나 검사한 head가 없습니다.";

/// What the run says of a publication settled with no commit of its own identified.
pub(crate) const UNIDENTIFIED_REASON: &str =
    "관리자가 반영(커밋 특정 불가)으로 확정했습니다. 이 전달의 변경은 PR에 있지만 Milo가 기록한 head가 없습니다.";

/// An administrator's settlement of a write.
#[derive(Clone, Copy, Debug)]
pub struct SettleWriteInput<'a> {
    /// The receipt revision they reviewed.
    pub revision: f64,
    pub reason: &'a str,
    /// None means not applied.
    pub outcome: Option<WriteSettlementOutcome>,
}

/// What the read right before a settlement shows of a write (see [`Delivery::last_read`]).
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum LastRead {
    /// The write may have applied, or reads could still establish it.
    Effect,
    Nothing {
        /// Milo's own pull request as the provider shows it, when a person's replaced it on the branch.
        replaced: Option<RemotePull>,
    },
    /// The pull request a publication made, which a person rewrote.
    Rewritten(RemotePull),
    /// The pull request of Milo's the write is settled on: its tree shows in a commit no read can single out as its own.
    Unidentified(RemotePull),
}

/// A settlement that records its write as applied.
struct Applied<'a> {
    actor: &'a User,
    receipt: &'a Operation,
    /// The receipt revision the administrator reviewed.
    revision: f64,
    outcome: WriteSettlementOutcome,
    /// Who settled the write, when, why and how, as the receipt keeps it.
    settlement: &'a Object,
    /// The pull request the last read showed.
    remote: &'a RemotePull,
}

impl Applied<'_> {
    /// The action the audit records, and the reason the run that published shows.
    fn record(&self) -> (&'static str, &'static str) {
        match self.outcome {
            WriteSettlementOutcome::Rewritten => ("external.settled_rewritten", REWRITTEN_REASON),
            _ => ("external.settled_unidentified", UNIDENTIFIED_REASON),
        }
    }

    /// The receipt as it is while it may still be settled, with what it intended.
    fn settleable_intent<'e>(&self, current: &'e Entry<Operation>) -> Result<&'e WriteIntent> {
        let operation = &current.value;
        let intent =
            operation.intent.get().filter(|_| operation.revision == self.revision && is_settleable(operation));
        Ok(intent.ok_or(Code::Conflict)?)
    }

    /// The confirmed receipt: with the pull request the last read showed and the settlement.
    fn receipt(&self, current: &Entry<Operation>, now: i64) -> Result<Object> {
        let result = stringify(&remote_value(self.remote))?;
        let confirmed = current.object().clone().with("state", OperationState::Confirmed.as_str());
        Ok(confirmed.with("result", result).with("settlement", self.settlement).with("updatedAt", now))
    }
}

impl Delivery {
    /// An administrator's settlement, after checking the provider, of an admitted write that holds the writes of its
    /// logical change while reads cannot establish its outcome: a publication, integration or CI repair commit still sent or
    /// unknown.
    ///
    /// Only a current project administrator may settle it, at the receipt revision they reviewed, with a reason, and only
    /// once no invocation can still be sending it (`not_ready`). Right before, the provider is read once more (see
    /// [`last_read`](Self::last_read)): a read that fails refuses the settlement (`provider_unavailable`), and so does one
    /// that shows what the settlement denies (`conflict`); either changes nothing. The audit records each settlement.
    ///
    /// - Not applied needs a read that shows nothing of the write, made once the write was last recorded
    ///   [`STOPPED_ADMISSION_MS`](ports::STOPPED_ADMISSION_MS) ago (`not_ready` before): a request whose answer was lost may
    ///   still land after an earlier read. The receipt becomes failed with who, when and why, so the logical change's next
    ///   write is admitted again after a fresh authority check, and a publication's run waits visibly to be delivered again.
    ///   When a person's pull request replaced Milo's on the branch, Milo's own is recorded as the provider showed it, no
    ///   longer open, so that next write gets a branch of its own.
    /// - Rewritten settles a publication that made its branch's first pull request, which a person then rewrote so that no
    ///   commit of it holds the write's tree.
    /// - Unidentified settles any of these writes whose tree the read shows in a commit no read can single out as the
    ///   write's own, or whose commits the read cannot all reach because the provider lists them only in part.
    ///
    /// A merge Milo sent whose outcome is unclear is settled the same way, only as not applied: the read right before must
    /// show its pull request neither merged nor in the provider's merge queue, and once settled, a merge of its head is
    /// admitted again after the merge's own checks.
    pub async fn settle_write(
        &self,
        ctx: &Ctx,
        actor: &User,
        project_id: &str,
        id: &str,
        input: SettleWriteInput<'_>,
    ) -> Result<Entry<Operation>> {
        let context = &*self.context;
        let store = &*context.store;
        let outcome = input.outcome.unwrap_or(WriteSettlementOutcome::NotApplied);
        let is_not_applied = outcome == WriteSettlementOutcome::NotApplied;
        context.project(ctx, &actor.id, project_id, Role::Admin).await?;
        let receipt = &required::<Operation>(ctx, store, id).await?.value;
        ensure(receipt.project_id == project_id, Code::NotFound)?;
        ensure(may_settle(receipt), Code::NotReady)?;
        ensure(receipt.revision == input.revision, Code::Conflict)?;
        let is_rewritten = outcome == WriteSettlementOutcome::Rewritten;
        ensure(!is_rewritten || receipt.kind == OperationKind::Publish, Code::InvalidInput)?;
        ensure(is_not_applied || !is_settleable_merge(receipt), Code::InvalidInput)?;
        let is_recent = !is_past_admission(receipt, context.now());
        let is_sending = is_recent && receipt.state == OperationState::Sent && receipt.transmission_started;
        let is_published_now = receipt.kind == OperationKind::Publish && self.is_publishing(&receipt.target_id);
        ensure(!is_published_now && !is_sending, Code::NotReady)?;

        let read = self.last_read(ctx, receipt).await.map_err(|_| Code::ProviderUnavailable)?;
        let (settled_on, replaced) = match (outcome, read) {
            (WriteSettlementOutcome::NotApplied, LastRead::Nothing { replaced }) => (None, replaced),
            (WriteSettlementOutcome::Rewritten, LastRead::Rewritten(remote))
            | (WriteSettlementOutcome::Unidentified, LastRead::Unidentified(remote)) => (Some(remote), None),
            _ => return fail(Code::Conflict),
        };
        // The read shows nothing yet, but the request of an unknown write may still land.
        let may_land = is_recent && receipt.state == OperationState::Unknown;
        ensure(!is_not_applied || !may_land, Code::NotReady)?;
        let reason = store.redact(ctx, project_id, input.reason).await?;
        let settlement = &obj! {
            "actorId" => &actor.id,
            "at" => context.now(),
            "reason" => reason,
            "outcome" => outcome.as_str(),
        };
        let revision = input.revision;
        let Some(remote) = &settled_on else {
            let replaced = replaced.as_ref();
            return self.settle_not_applied(ctx, actor, receipt, revision, settlement, replaced).await;
        };
        let applied = Applied { actor, receipt, revision, outcome, settlement, remote };
        if receipt.kind == OperationKind::Publish {
            self.settle_publication(ctx, &applied).await
        } else {
            self.settle_commit_write(ctx, &applied).await
        }
    }

    async fn settle_not_applied(
        &self,
        ctx: &Ctx,
        actor: &User,
        receipt: &Operation,
        revision: f64,
        settlement: &Object,
        replaced: Option<&RemotePull>,
    ) -> Result<Entry<Operation>> {
        let context = &*self.context;
        let store = &*context.store;
        let Operation { id, project_id, .. } = receipt;
        let action = "external.settled_not_applied";
        let transaction = context.write(ctx, &actor.id, project_id, action, id, |ctx| async move {
            context.project(&ctx, &actor.id, project_id, Role::Admin).await?;
            let current = required::<Operation>(&ctx, store, id).await?;
            ensure(current.value.revision == revision && may_settle(&current.value), Code::Conflict)?;
            let failed = current
                .object()
                .clone()
                .with("state", OperationState::Failed.as_str())
                .with("settlement", settlement)
                .with("updatedAt", context.now());
            let settled = put::<Operation>(&ctx, store, failed, revision).await?;
            let merged = match replaced {
                Some(replaced) => self.record_replaced(&ctx, project_id, replaced).await?,
                None => None,
            };
            if current.value.kind == OperationKind::Publish {
                self.await_delivery(&ctx, &current.value.target_id).await?;
            }
            Ok((settled, merged))
        });
        let (settled, merged) = transaction.await?;
        if let Some(merged) = merged {
            self.follow_merge(ctx, &merged, true).await;
        }
        Ok(settled)
    }

    /// Records Milo's own pull request that a person's replaced on the branch as the provider showed it, no longer open, so
    /// no later write of the logical change goes onto that branch and the person's. Answers it when that first shows its
    /// merge.
    async fn record_replaced(
        &self,
        ctx: &Ctx,
        project_id: &str,
        replaced: &RemotePull,
    ) -> Result<Option<Entry<Pull>>> {
        let store = &*self.context.store;
        let pulls = listed::<Pull>(ctx, store, Some(project_id)).await?;
        let own = pulls.into_iter().find(|pull| pull.value.remote.remote_id == replaced.remote_id);
        let Some(own) = own else { return Ok(None) };
        let next = observed_pull(&own, replaced);
        if same(&Value::from(&next), &Value::from(own.object())) {
            return Ok(None);
        }
        let next = next.with("updatedAt", self.context.now());
        let recorded = put::<Pull>(ctx, store, next, own.value.revision).await?;
        Ok(is_first_merge(&recorded.value.remote, Some(&own.value)).then_some(recorded))
    }

    /// Shows a change run whose publication did not apply as waiting to be delivered again. An improvement request's
    /// publication continues on the next control pass from its own record instead.
    async fn await_delivery(&self, ctx: &Ctx, run_id: &str) -> Result<()> {
        let store = &*self.context.store;
        let Some(run) = stored::<Run>(ctx, store, run_id).await? else { return Ok(()) };
        let value = &run.value;
        let is_change = value.kind == RunKind::Change && value.improvement.is_none();
        let is_undelivered = value.result_id.is_none() && !value.cancel_requested;
        let may_deliver =
            matches!(value.status, RunStatus::Completed | RunStatus::Failed | RunStatus::AwaitingExternal);
        if is_change && is_undelivered && may_deliver {
            let next = run
                .object()
                .clone()
                .with("status", RunStatus::AwaitingExternal.as_str())
                .with("stage", "publication_waiting")
                .with("reason", NOT_APPLIED_REASON)
                .with("updatedAt", self.context.now());
            put::<Run>(ctx, store, next, value.revision).await?;
        }
        Ok(())
    }

    /// Records a publication an administrator settled as applied, rewritten by a person or with no commit of its own
    /// identified.
    ///
    /// Its receipt is confirmed with the pull request the last read showed. That pull request becomes the logical change's
    /// with no Milo head: nothing Milo published, checked or proved is on it, and nothing of this write is added to the
    /// heads Milo published there before. The run that published it, or the candidate baseline it initializes, links it. So
    /// Milo writes nothing to it while it is open, and the logical change's next input revision gets a new pull request once
    /// it ends; its diff gets a review tier, review request and approvals anew.
    ///
    /// Refused (`conflict`) while the logical change has another open pull request, or when Milo records this one already
    /// and a person rewrote it, and (`not_ready`) for an improvement request: such a publication ends with the request
    /// instead (see [`ends_with_batch`](Self::ends_with_batch)).
    async fn settle_publication(&self, ctx: &Ctx, applied: &Applied<'_>) -> Result<Entry<Operation>> {
        let context = &*self.context;
        let store = &*context.store;
        let (actor, remote) = (applied.actor, applied.remote);
        let Operation { id, project_id, .. } = applied.receipt;
        let (action, reason) = applied.record();
        let transaction = context.write(ctx, &actor.id, project_id, action, id, |ctx| async move {
            context.project(&ctx, &actor.id, project_id, Role::Admin).await?;
            let current = required::<Operation>(&ctx, store, id).await?;
            let logical_key = &applied.settleable_intent(&current)?.logical_key;
            let run = required::<Run>(&ctx, store, &current.value.target_id).await?;
            let is_change = run.value.kind == RunKind::Change && run.value.improvement.is_none();
            ensure(is_change || run.value.kind == RunKind::Baseline, Code::NotReady)?;
            let pulls = listed::<Pull>(&ctx, store, Some(project_id)).await?;
            let is_settled_on = |pull: &&Entry<Pull>| pull.value.remote.remote_id == remote.remote_id;
            let earlier = pulls.iter().find(is_settled_on);
            let is_of_change = |pull: &Entry<Pull>| pull.value.logical_key == *logical_key;
            let has_other =
                pulls.iter().any(|pull| is_of_change(pull) && is_open(&pull.value) && !is_settled_on(&pull));
            let is_unidentified = applied.outcome == WriteSettlementOutcome::Unidentified;
            let may_record = earlier.is_none_or(|earlier| is_unidentified && is_of_change(earlier));
            ensure(may_record && !has_other, Code::Conflict)?;

            let published = PublishedPull {
                run_id: &run.value.id,
                logical_key,
                remote,
                head: None,
                heads: earlier.map(|earlier| recorded_heads(&earlier.value)).unwrap_or_default(),
                is_verified: false,
                is_proved: false,
            };
            let base = match earlier {
                Some(earlier) => earlier.object().clone(),
                None => context.new_entity(project_id)?.object(),
            };
            let expected = earlier.map_or(0.0, |earlier| earlier.value.revision);
            let pull = put::<Pull>(&ctx, store, published.record(base, context.now()), expected).await?;
            let draft = run.value.publication_draft.unwrap_or(remote.draft);
            let ended = self.record_delivered(&ctx, &run, &pull.value.id, draft, Some(reason)).await?;
            if run.value.kind == RunKind::Baseline {
                self.link_candidate(&ctx, &run.value, &pull.value.id).await?;
            }
            let receipt = applied.receipt(&current, context.now())?;
            let settled = put::<Operation>(&ctx, store, receipt, applied.revision).await?;
            Ok((settled, pull, ended, is_first_merge(remote, earlier.map(|earlier| &earlier.value))))
        });
        let (settled, pull, ended, is_merge) = transaction.await?;
        self.observe_end(ended.as_ref());
        self.follow_recorded(ctx, actor, &pull, is_merge).await;
        Ok(settled)
    }

    /// Links the initialization pull request to the candidate baseline the run made, while it is still one.
    async fn link_candidate(&self, ctx: &Ctx, run: &Run, pull_id: &str) -> Result<()> {
        let store = &*self.context.store;
        let Some(baseline_id) = run.result_id.as_deref().filter(|id| !id.is_empty()) else { return Ok(()) };
        let candidate = stored::<Baseline>(ctx, store, baseline_id).await?;
        let candidate = candidate.filter(|baseline| baseline.value.status == BaselineStatus::Candidate);
        if let Some(candidate) = candidate {
            let next = candidate
                .object()
                .clone()
                .with("pullId", pull_id)
                .with("status", BaselineStatus::AwaitingMerge.as_str())
                .with("updatedAt", self.context.now());
            put::<Baseline>(ctx, store, next, candidate.value.revision).await?;
        }
        Ok(())
    }

    /// Records an integration or CI repair commit an administrator settled as applied with no commit of its own identified.
    ///
    /// Its receipt is confirmed with the pull request the last read showed, and the pull request gets no Milo head for it.
    /// The heads Milo published there before stay Milo's, but none is its current head any more, so Milo writes nothing more
    /// to it while it is open and the logical change's next input revision gets a new pull request once it ends. An
    /// integration's target counts as integrated; the head's tier, review request, approvals, landing and CI repair are
    /// established anew, and nothing reads the commit back again. Refused (`conflict`) when the pull request the read showed
    /// is not the one the commit was made on.
    async fn settle_commit_write(&self, ctx: &Ctx, applied: &Applied<'_>) -> Result<Entry<Operation>> {
        let context = &*self.context;
        let store = &*context.store;
        let (actor, remote) = (applied.actor, applied.remote);
        let Operation { id, project_id, .. } = applied.receipt;
        let (action, _) = applied.record();
        let transaction = context.write(ctx, &actor.id, project_id, action, id, |ctx| async move {
            context.project(&ctx, &actor.id, project_id, Role::Admin).await?;
            let current = required::<Operation>(&ctx, store, id).await?;
            let intent = applied.settleable_intent(&current)?;
            let pull = required::<Pull>(&ctx, store, &current.value.target_id).await?;
            ensure(pull.value.remote.remote_id == remote.remote_id, Code::Conflict)?;
            let mut next = pull
                .object()
                .clone()
                .with("remote", remote_value(remote))
                .with("publishedHeadSha", Value::Null)
                .with("publishedHeads", recorded_heads(&pull.value));
            if current.value.kind == OperationKind::Integrate {
                next.set("integratedBase", &intent.base);
            }
            next.set("developmentPassed", false);
            for key in ["tierJudgment", "tierBasis", "reviewRequest", "approvals", "landing", "ciRepair"] {
                next.set(key, Value::Null);
            }
            let is_merged = remote.state == RemotePullState::Merged;
            set_merge_state(
                &mut next,
                if is_merged { PullMergeState::Merged } else { PullMergeState::NotRequested },
            );
            let next = next.with("updatedAt", context.now());
            let recorded = put::<Pull>(&ctx, store, next, pull.value.revision).await?;
            let receipt = applied.receipt(&current, context.now())?;
            let settled = put::<Operation>(&ctx, store, receipt, applied.revision).await?;
            Ok((settled, recorded, is_first_merge(remote, Some(&pull.value))))
        });
        let (settled, recorded, is_merge) = transaction.await?;
        self.follow_recorded(ctx, actor, &recorded, is_merge).await;
        Ok(settled)
    }

    /// Reads the provider once more right before a settlement and answers what it shows of an admitted write, judged by the
    /// exact tree the write intended on the commits that can be its own (see [`Repository::below`]) and only against the pull
    /// request it was made on (see [`own_pull`](Self::own_pull)).
    ///
    /// - An effect when the write may have applied or reads could still establish it: its branch moved past what its pull
    ///   request shows, a publication pushed its branch without a pull request, the branch shows a pull request Milo recorded
    ///   for another write in place of Milo's own one, its head or the single commit that can be its own holds the tree on
    ///   Milo's own pull request (the read-back records it), or the pull request moved while its commits were read.
    /// - Nothing when none of it shows, a person's commit on a recorded pull request included.
    /// - Rewritten for a publication that made its branch's first pull request, none of whose commits that can be its own
    ///   holds the tree, as after a person's rebase or force-push.
    /// - Unidentified when the tree shows in a commit no read can single out as the write's own (another commit that can be
    ///   its own holds it too), or when the provider's listing limit keeps the read from every commit that can be its own.
    ///
    /// While Milo's own pull request is open, the write is judged on it, whatever other pull requests a person opened from
    /// its branch. When the branch shows a person's pull request in place of Milo's own one that the write was made on and
    /// that is no longer open, the person's pull request is read only for the write's tree: what would be an effect because
    /// the tree shows is unidentified there, and the write is settled on Milo's own pull request as the provider shows it
    /// now; nothing is recorded on the person's. A publication that made its branch's first pull request, when no single pull
    /// request on the branch was opened by the connection's own identity, is judged by its branch alone, as a push whose pull
    /// request write was lost: nothing once the branch is gone, an effect while it shows.
    ///
    /// A read that fails fails, and a pull request that moves while it is read shows an effect, so either settlement is
    /// refused.
    pub(crate) async fn last_read(&self, ctx: &Ctx, receipt: &Operation) -> Result<LastRead> {
        let store = &*self.context.store;
        if receipt.kind == OperationKind::Merge {
            return self.last_merge_read(ctx, receipt).await;
        }
        let intent = receipt.intent.get().ok_or(Code::NotReady)?;
        let project = &required::<Project>(ctx, store, &receipt.project_id).await?.value;
        let repository = &self.repository(ctx, project).await?;
        // Both are read, as one read of the branch; either failing fails the read.
        let shown = repository.find_pull(ctx, &intent.branch).await;
        let branch_head =
            repository.source.read_branch(ctx, &project.connection, &repository.credential, &intent.branch).await;
        let (shown, branch_head) = (shown?, branch_head?);
        let of_branch = if branch_head.is_some() { LastRead::Effect } else { LastRead::Nothing { replaced: None } };
        let Some(shown) = shown else { return Ok(of_branch) };
        let own = self.own_pull(ctx, repository, receipt.kind, &receipt.target_id, intent, shown).await?;
        let has_moved = match &branch_head {
            Some(head) => *head != own.remote.head_sha,
            None => own.remote.state == RemotePullState::Open,
        };
        if has_moved {
            return Ok(LastRead::Effect);
        }
        if !own.is_own {
            let pulls = listed::<Pull>(ctx, store, Some(&project.id)).await?;
            let is_recorded = pulls.iter().any(|pull| pull.value.remote.remote_id == own.remote.remote_id);
            // A publication none of whose branch's pull requests can be its own made none Milo can tell: its branch alone
            // shows what it did, as for a push whose pull request write was lost.
            if own.remote_id.is_none() && !is_recorded && receipt.kind == OperationKind::Publish {
                return Ok(of_branch);
            }
            if own.closed.is_none() || is_recorded {
                return Ok(LastRead::Effect);
            }
        }
        let tree = repository.intended_tree(ctx, intent).await?;
        judged(ctx, repository, receipt, &own, &tree).await
    }

    /// What the read right before a settlement shows of a merge: its pull request merged, or in the provider's merge queue,
    /// shows its effect; open or closed without either shows nothing.
    async fn last_merge_read(&self, ctx: &Ctx, receipt: &Operation) -> Result<LastRead> {
        let store = &*self.context.store;
        let pull = required::<Pull>(ctx, store, &receipt.target_id).await?.value;
        let project = required::<Project>(ctx, store, &receipt.project_id).await?.value;
        let repository = self.repository(ctx, &project).await?;
        let remote = repository.pull(ctx, &pull.remote.remote_id).await?;
        let has_effect = remote.state == RemotePullState::Merged || remote.merge_queued;
        Ok(if has_effect { LastRead::Effect } else { LastRead::Nothing { replaced: None } })
    }
}

/// What the pull request a write is judged on, Milo's own or a person's that replaced Milo's closed one, shows of the
/// write's tree.
async fn judged(
    ctx: &Ctx,
    repository: &Repository<'_>,
    receipt: &Operation,
    own: &OwnPull,
    tree: &IntendedTree<'_>,
) -> Result<LastRead> {
    let OwnPull { remote, closed, .. } = own;
    let intent = tree.intent;
    // The pull request of Milo's the write is settled on.
    let settled_on = closed.as_ref().unwrap_or(remote);
    // What a read-back records by itself on Milo's own pull request; on a person's no read singles it out.
    let established = || if own.is_own { LastRead::Effect } else { LastRead::Unidentified(settled_on.clone()) };
    let nothing = || LastRead::Nothing { replaced: closed.clone() };
    // An integration or CI repair commit onto an unmoved head that already holds its tree is read back as having changed
    // nothing only while the pull request is up to date, as its read-back does.
    let is_unmoved = receipt.kind != OperationKind::Publish && intent.head.as_ref() == Some(&remote.head_sha);
    if is_unmoved && remote.up_to_date.get() == Some(&false) {
        return Ok(nothing());
    }
    if tree.is_at(ctx, &remote.head_sha).await? {
        return Ok(established());
    }
    let heads = own.record.as_ref().map(|own| recorded_heads(&own.value)).unwrap_or_default();
    if is_unmoved || heads.contains(&remote.head_sha) {
        return Ok(nothing());
    }
    let written_onto = intent.head.iter().filter(|head| !head.is_empty()).chain([&intent.base]).cloned();
    let known = unique(heads.into_iter().chain(written_onto));
    Ok(match repository.below(ctx, remote, &known, tree).await? {
        Below::Unidentified | Below::Unreached => LastRead::Unidentified(settled_on.clone()),
        Below::Commit(_) => established(),
        Below::Moved => LastRead::Effect,
        Below::Nothing if own.record.is_some() || closed.is_some() => nothing(),
        Below::Nothing if receipt.kind == OperationKind::Publish => LastRead::Rewritten(remote.clone()),
        Below::Nothing => LastRead::Effect,
    })
}
