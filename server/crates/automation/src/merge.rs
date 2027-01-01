//! Milo's merge of a pull request once every condition holds for its current head.

use async_trait::async_trait;
use base::Result;
use connectors::source::Authority;
use cstore::{
    ApprovalCount, BaselineStatus, CiCheckStatus, Operation, OperationKind, OperationState, Profile, Project,
    ProjectReviewMode, ProjectStatus, Provider, Pull, PullMergeState, PullState, PullTierJudgment, PullTierLabel,
    RemotePull, RemotePullState, Role, Run, User, WorkRequest,
};
use ctx::Ctx;
use delivery::{PullWorkStop, head_key_prefix, pull_work_stops, stopped_or_unconfirmed};
use domain::{Code, bootstrap_change, ensure, external_checks_passed, fail};
use jsjson::{Object, Value, arr, format_number, obj};
use platform::{ensure_active, hash};
use projects::{ExternalWrite, read_back};
use records::{Entry, listed, put, required, stored};
use review::{merge_stopped, unclear_merge};
use review_domain::{
    BOOTSTRAP_UNTIERED, CANARY_UNMERGED, MERGE_UNCLEAR, RULE_DIFFERS, TIER_UNPROTECTED,
    business_verification_passed,
};
use reviewtier::review_mode;
use rules::approval;
use store::atomic;

use crate::automation::{Automation, code_of};
use crate::display::judged;
use crate::review_requests::WEAKENING_NOT_MERGED;
use crate::waits::shows;
use crate::writes::{Connected, Named, remote_value};
use crate::written::approval_object;

const PERSON_QUEUE: &str =
    "사람이 켠 공급자 병합 대기가 있습니다. Milo는 이 대기를 취소하지 않으며 저장소 보호 규칙만 적용됩니다.";
const MERGE_READ_NEEDED: &str = "원격 병합 결과를 조회해야 합니다.";
const CANCEL_READ_FIRST: &str = "이전 병합 대기 취소의 실제 결과를 먼저 확인해야 합니다.";
const REQUEST_READ_FIRST: &str = "리뷰 요청 또는 승인 규칙 반영 결과를 원격 조회로 먼저 확인해야 합니다.";
const PROJECT_INACTIVE: &str = "프로젝트가 실행 가능 상태가 아닙니다.";
const NOT_APPLIED: &str = "처리 모드가 적용이 아닙니다.";
const NO_JUDGMENT: &str = "현재 변경에 대한 리뷰 등급 판정이 필요합니다.";
const UNCHECKED: &str = "일반 PR과 현재 head의 개발 검사 통과가 필요합니다.";
const CI_NOT_PASSED: &str = "현재 통합 변경의 필수 외부 CI가 통과하지 않았습니다.";
const BEHIND_TARGET: &str = "대상 브랜치를 통합해야 합니다. 통합한 head는 개발 검사·리뷰·승인을 다시 받습니다.";
const UNPROTECTED: &str = "저장소 승인·보호 조건·충돌 상태를 확인해야 합니다.";
const UNVERIFIED: &str = "같은 변경의 업무 경계·규칙·인계와 필수 시나리오 검증을 확인해야 합니다.";
const RUN_UNCONFIRMED: &str = "실행이 중단되었거나 종료 결과가 불명확합니다.";
const PROTECTION_UNREAD: &str = "저장소 보호 규칙의 필요 승인 수를 확인하지 못했습니다.";
const NO_BASELINE: &str = "현재 대상 커밋의 채택 기준선이 필요합니다.";
const TARGET_MOVED: &str = "현재 대상의 기준이 달라졌습니다.";

/// A pull request an administrator's authority merges, as the call read it.
struct Merging<'a> {
    actor: &'a User,
    project: &'a Project,
    profile: Profile,
    pull: &'a Entry<Pull>,
    /// The run that delivered it.
    delivered: Entry<Run>,
    /// Its judgment, while it is judged and belongs to its exact current state.
    judgment: Option<&'a PullTierJudgment>,
}

/// What keeps a pull request from being merged.
struct Findings {
    reasons: Vec<String>,
    /// What it waits for, while no reason is one that no wait resolves.
    wait: PullMergeState,
    /// Whether a reason that no wait resolves is among them: it is shown before any CI, review or integration wait.
    is_blocked: bool,
    /// Whether an earlier merge of the head may still land.
    is_unclear: bool,
    /// The approvals counted for a judged head.
    approvals: Option<ApprovalCount>,
}

impl Findings {
    fn new() -> Findings {
        let wait = PullMergeState::Blocked;
        Findings { reasons: Vec::new(), wait, is_blocked: false, is_unclear: false, approvals: None }
    }

    fn add(&mut self, reason: &str) {
        self.reasons.push(reason.to_owned());
    }

    fn block(&mut self, reason: &str) {
        self.add(reason);
        self.is_blocked = true;
    }

    fn block_when(&mut self, applies: bool, reason: &str) {
        if applies {
            self.block(reason);
        }
    }
}

impl Automation {
    /// Merges a pull request in apply when every condition holds for its current head.
    ///
    /// It is an ordinary pull request with passed development checks, the current judged tier without weakening, qualified
    /// approvals for the tier or the repository protection's larger count, the adopted baseline, current authority, the
    /// connection's CI read, reviewer request and approval read and conditional merge capabilities confirmed again right
    /// before, external CI, provider protection, no conflict and no merge, review request or approval rule write of the head
    /// whose outcome is still unclear, for a request that still stands behind the change (see [`pull_work_stops`]) and a
    /// delivering run neither stopped nor with an unconfirmed end, checked again right before the merge is sent.
    ///
    /// Otherwise it records why and which state applies: a reason no wait resolves shows Milo cannot merge before any CI,
    /// review or integration wait, an earlier merge of the head whose outcome reads cannot establish shows the outcome as
    /// unclear, and a provider queue a person turned on is left to the provider.
    pub async fn merge(&self, ctx: &Ctx, actor: &User, project_id: &str, id: &str) -> Result<Entry<Pull>> {
        let context = &*self.context;
        let store = &*context.store;
        let project = &context.project(ctx, &actor.id, project_id, Role::Admin).await?;
        // A merge of this pull request whose answer was lost, whatever judgment, approvals or head it was sent for, is read
        // back first, so the refresh records what it did.
        let operations = self.settled_operations(ctx, project, id).await?;
        let pull = &self.delivery.refresh(ctx, actor, project_id, id).await?;
        // An administrator merges: the project has one, so the reason that it has none no longer applies.
        self.show_administered(ctx, &pull.value.id, false).await?;

        let mut findings = Findings::new();
        find_unsettled(&mut findings, &pull.value, &operations);
        let merging = Merging {
            actor,
            project,
            profile: required::<Profile>(ctx, store, &project.profile_id).await?.value,
            pull,
            delivered: required::<Run>(ctx, store, &pull.value.run_id).await?,
            judgment: self.standing_judgment(ctx, pull).await?,
        };
        merging.find_unjudged(&mut findings);
        merging.find_unready(&mut findings);
        self.find_unfinished_work(ctx, &merging, &mut findings).await?;
        merging.find_unprotected(&mut findings);
        self.find_missing_approvals(ctx, &merging, &mut findings).await?;
        self.find_moved_target(ctx, &merging, &mut findings).await?;

        match (&findings.reasons[..], merging.judgment, &findings.approvals) {
            ([], Some(judgment), Some(approvals)) => {
                Box::pin(self.send_merge(ctx, &merging, judgment, approvals)).await
            }
            _ => Box::pin(self.record_unmerged(ctx, &merging, findings)).await,
        }
    }

    /// Milo's receipts for writes on the pull request.
    pub(crate) async fn operations_on(
        &self,
        ctx: &Ctx,
        project_id: &str,
        id: &str,
    ) -> Result<Vec<Entry<Operation>>> {
        let mut operations = listed::<Operation>(ctx, &*self.context.store, Some(project_id)).await?;
        operations.retain(|operation| operation.value.target_id == id);
        Ok(operations)
    }

    async fn standing_judgment<'a>(
        &self,
        ctx: &Ctx,
        pull: &'a Entry<Pull>,
    ) -> Result<Option<&'a PullTierJudgment>> {
        let is_current = self.is_current(ctx, pull).await?;
        Ok(judged(&pull.value).filter(|_| is_current))
    }

    /// What the work behind the pull request still leaves open.
    async fn find_unfinished_work(&self, ctx: &Ctx, merging: &Merging<'_>, findings: &mut Findings) -> Result<()> {
        let run = &merging.delivered.value;
        findings.block_when(bootstrap_change(run.kind, &run.profile.checks), BOOTSTRAP_UNTIERED);
        findings.block_when(self.is_canary_work(ctx, run).await?, CANARY_UNMERGED);
        findings.block_when(!business_verification_passed(merging.delivered.object()), UNVERIFIED);
        findings.block_when(stopped_or_unconfirmed(run), RUN_UNCONFIRMED);
        // The request must still stand behind the change, here and again right before the merge is sent.
        for stop in pull_work_stops(ctx, &*self.context.store, &*self.tickets, run, false).await? {
            findings.block(merge_stopped(stop));
        }
        Ok(())
    }

    async fn find_missing_approvals(
        &self,
        ctx: &Ctx,
        merging: &Merging<'_>,
        findings: &mut Findings,
    ) -> Result<()> {
        let Some(judgment) = merging.judgment else { return Ok(()) };
        let needed = approval::required(judgment.required_approvals, &merging.pull.value.remote);
        let count = self.count(ctx, merging.project, &merging.pull.value, needed).await?;
        findings.reasons.extend_from_slice(&count.reasons);
        // An unattributed human commit or a rule that is not Milo's waits for a person, not for reviews.
        findings.is_blocked |= !count.unattributed.is_empty() || shows(&count.reasons, RULE_DIFFERS);
        let approved = count.approvers.len();
        if (count.eligible.len() as f64) < needed {
            findings.wait = PullMergeState::ReviewerShortage;
        } else if (approved as f64) < needed {
            let needed = format_number(needed);
            findings.add(&format!("자격 승인 {approved}건으로 필요 승인 {needed}건이 모이지 않았습니다."));
            if findings.wait == PullMergeState::Blocked {
                findings.wait = PullMergeState::ReviewWaiting;
            }
        }
        findings.approvals = Some(count);
        Ok(())
    }

    /// Whether the target is still the adopted one, and the connection may still apply tiers to it.
    async fn find_moved_target(&self, ctx: &Ctx, merging: &Merging<'_>, findings: &mut Findings) -> Result<()> {
        let Merging { actor, project, pull, .. } = merging;
        let remote = &pull.value.remote;
        let is_adopted = self.baseline(ctx, project).await?.is_some_and(|baseline| {
            baseline.status == BaselineStatus::Adopted && baseline.adopted_sha.as_ref() == Some(&remote.base_sha)
        });
        findings.block_when(!is_adopted, NO_BASELINE);
        // The capabilities apply mode needs, and a CodeCommit project's active reviewer, are read again right before every
        // merge; the mode stays meanwhile.
        let probe = self.context.current_source(ctx, &actor.id, &project.id).await?;
        if let Some(halted) = self.apply_halted(ctx, project, &probe.capabilities, false).await? {
            findings.block(&halted);
        }
        if let Some(unenforced) = self.unenforced(ctx, project, &pull.value).await? {
            findings.block(unenforced);
        }
        let is_moved = probe.branch_sha != remote.base_sha || remote.base_branch != project.connection.branch;
        findings.block_when(is_moved, TARGET_MOVED);
        Ok(())
    }

    /// Whether a run is work of the factory canary: its request, or the request it was split or discovered from, is a
    /// canary request. Milo never merges such a pull request.
    async fn is_canary_work(&self, ctx: &Ctx, run: &Run) -> Result<bool> {
        let store = &*self.context.store;
        let Some(id) = run.request_id.as_deref().filter(|id| !id.is_empty()) else { return Ok(false) };
        let Some(request) = stored::<WorkRequest>(ctx, store, id).await? else { return Ok(false) };
        if request.value.canary.is_some() {
            return Ok(true);
        }
        let Some(parent) = request.value.parent_id.get().filter(|id| !id.is_empty()) else { return Ok(false) };
        let origin = stored::<WorkRequest>(ctx, store, parent).await?;
        Ok(origin.is_some_and(|origin| origin.value.canary.is_some()))
    }

    /// Records why the pull request is not merged and what it waits for.
    async fn record_unmerged(
        &self,
        ctx: &Ctx,
        merging: &Merging<'_>,
        mut findings: Findings,
    ) -> Result<Entry<Pull>> {
        let context = &*self.context;
        let store = &*context.store;
        let Merging { actor, project, pull, .. } = merging;
        let remote = &pull.value.remote;
        let (project_id, id) = (&project.id, &pull.value.id);
        // A queue a person turned on is theirs: Milo neither cancels it nor shows it as Milo's unclear outcome.
        let is_persons = remote.merge_queued && !self.is_queued_by_milo(ctx, project_id, id).await?;
        if is_persons {
            findings.add(PERSON_QUEUE);
        } else if remote.merge_queued {
            self.cancel_queued(ctx, actor, project_id, id).await?;
        }
        let state = if remote.state == RemotePullState::Merged {
            findings.reasons.clear();
            PullMergeState::Merged
        } else if is_persons {
            PullMergeState::Queued
        } else if findings.is_unclear {
            PullMergeState::Unknown
        } else if findings.is_blocked {
            PullMergeState::Blocked
        } else {
            findings.wait
        };
        let changes = &obj! {
            "mergeState" => state.as_str(),
            "mergeReasons" => &findings.reasons[..],
            "approvals" => Value::or_null(findings.approvals.as_ref().map(approval_object)),
        };
        let recording = atomic(store, ctx, |ctx| async move {
            let latest = self.pull(&ctx, id).await?;
            let next = with_changes(latest.object(), changes);
            if next.to_json() == latest.object().to_json() {
                return Ok(());
            }
            let next = next.with("updatedAt", context.now());
            put::<Pull>(&ctx, store, next, latest.value.revision).await?;
            store.audit(&ctx, project_id, &actor.id, "merge.blocked", id, context.now())
        });
        recording.await?;
        self.pull(ctx, id).await
    }

    /// Sends the merge under its receipt, and records what became of it.
    async fn send_merge(
        &self,
        ctx: &Ctx,
        merging: &Merging<'_>,
        judgment: &PullTierJudgment,
        approvals: &ApprovalCount,
    ) -> Result<Entry<Pull>> {
        let pull = &merging.pull.value;
        let id = &pull.id;
        let connected = &self.connect(ctx, merging.project, pull).await?;
        match self.merged(ctx, connected, merging, judgment, approvals).await {
            Ok(recorded) => Ok(recorded),
            Err(error) => {
                self.record_unsent(ctx, id, code_of(&error)).await?;
                Err(if code_of(&error).is_some() { error } else { Code::OutcomeUnknown.error() })
            }
        }
    }

    async fn merged(
        &self,
        ctx: &Ctx,
        connected: &Connected<'_>,
        merging: &Merging<'_>,
        judgment: &PullTierJudgment,
        approvals: &ApprovalCount,
    ) -> Result<Entry<Pull>> {
        let store = &*self.context.store;
        let Merging { actor, pull, .. } = merging;
        let (id, remote) = (&pull.value.id, &pull.value.remote);
        let needed = approvals.required;
        let fingerprint = &hash(obj! {
            "judgment" => &judgment.fingerprint,
            "approvers" => &approvals.approvers[..],
            "tier" => judgment.tier.as_str(),
            "required" => needed,
        });
        // The key names the head, so a merge of the head whose outcome is unclear is found whatever it rested on.
        let key = &format!("{}{fingerprint}", head_key_prefix(id, &remote.head_sha));
        let named = Named { actor, kind: OperationKind::Merge, key, fingerprint, tier_write: None };
        let write = MergeWrite { connected, merging, key, tier: judgment.tier, needed };
        let observed = &connected.perform(ctx, named, &write).await?;

        // A merge a concurrent refresh already recorded is counted there; its follow-up may repeat here.
        let is_merged = observed.state == RemotePullState::Merged;
        let state = if is_merged { PullMergeState::Merged } else { PullMergeState::Queued };
        let recording = atomic(store, ctx, |ctx| async move {
            let latest = self.pull(&ctx, id).await?;
            let is_first = is_merged && latest.value.remote.state != RemotePullState::Merged;
            let mut changes = obj! {
                "remote" => remote_value(observed),
                "approvals" => approval_object(approvals),
                "mergeState" => state.as_str(),
                "mergeReasons" => arr![],
                "updatedAt" => self.context.now(),
            };
            // The request is back and its required CI passed: nothing of either is paused any more.
            if latest.value.ci_repair.get().is_some_and(|left| left.state == PullState::Paused) {
                changes.set("ciRepair", Value::Null);
            }
            let next = with_changes(latest.object(), &changes);
            Ok((put::<Pull>(&ctx, store, next, latest.value.revision).await?, is_first))
        });
        let (recorded, is_first) = recording.await?;
        if is_merged {
            self.delivery.follow_merge(ctx, &recorded, is_first).await;
        }
        Ok(recorded)
    }

    /// Records a merge that failed, with its public category: one that was not sent blocks, any other leaves the outcome to
    /// be read back.
    async fn record_unsent(&self, ctx: &Ctx, id: &str, code: Option<Code>) -> Result<()> {
        let reason = code.map_or(MERGE_READ_NEEDED, Code::message);
        let state = match code {
            None | Some(Code::OutcomeUnknown) => PullMergeState::Unknown,
            Some(_) => PullMergeState::Blocked,
        };
        let recording = atomic(&*self.context.store, ctx, |ctx| async move {
            let latest = self.pull(&ctx, id).await?;
            self.put_reasons(&ctx, &latest, Some(state), &[reason.to_owned()]).await
        });
        recording.await
    }

    /// Milo's receipts for writes on the pull request, once every merge of it whose outcome is unclear was read back by its
    /// receipt alone, sending nothing: a read that shows the pull request merged or queued confirms it, and one that shows
    /// neither, or fails, leaves it unclear.
    async fn settled_operations(&self, ctx: &Ctx, project: &Project, id: &str) -> Result<Vec<Entry<Operation>>> {
        let operations = self.operations_on(ctx, &project.id, id).await?;
        let is_unclear = |operation: &&Entry<Operation>| unclear_merge(&operation.value, id, None);
        let unclear: Vec<&Entry<Operation>> = operations.iter().filter(is_unclear).collect();
        if unclear.is_empty() {
            return Ok(operations);
        }
        let pull = self.pull(ctx, id).await?.value;
        let connected = &self.connect(ctx, project, &pull).await?;
        // One read of the pull request answers for every unclear merge of it.
        let mut answer = None;
        for merge in unclear {
            let outcome = async {
                if answer.is_none() {
                    answer = Some(connected.merge_outcome(ctx).await.unwrap_or_default());
                }
                Ok(answer.clone().flatten())
            };
            let _ = read_back(ctx, &self.context, &merge.value.id, outcome, remote_value).await;
        }
        self.operations_on(ctx, &project.id, id).await
    }
}

impl Connected<'_> {
    /// What the provider made of a merge Milo sent: the pull request once it is merged or queued. Anything else answers
    /// nothing.
    async fn merge_outcome(&self, ctx: &Ctx) -> Result<Option<RemotePull>> {
        let remote = self.remote(ctx).await?;
        Ok(Some(remote).filter(|remote| remote.state == RemotePullState::Merged || remote.merge_queued))
    }
}

/// The writes on the pull request whose outcome is still unclear and has to be read back first.
fn find_unsettled(findings: &mut Findings, pull: &Pull, operations: &[Entry<Operation>]) {
    let head = &pull.remote.head_sha;
    let pending: Vec<&Operation> =
        operations.iter().map(|operation| &operation.value).filter(|operation| is_pending(operation)).collect();
    if pending.iter().any(|operation| operation.kind == OperationKind::CancelMerge) {
        findings.add(CANCEL_READ_FIRST);
    }
    // One that the read could not establish keeps every other merge of the head from being sent, also one for another
    // judgment or set of approvers: no merge is sent while an earlier one may still land.
    findings.is_unclear = pending.iter().any(|operation| unclear_merge(operation, &pull.id, Some(head)));
    if findings.is_unclear {
        findings.add(MERGE_UNCLEAR);
    }
    // A review request or approval rule write for this head whose answer was lost is read back first.
    let prefix = &head_key_prefix(&pull.id, head);
    let is_request_of_head = |operation: &&Operation| {
        operation.kind == OperationKind::ReviewRequest && operation.key.starts_with(prefix)
    };
    if pending.iter().any(is_request_of_head) {
        findings.add(REQUEST_READ_FIRST);
    }
}

/// Whether a receipt's outcome is still unclear.
pub(crate) fn is_pending(operation: &Operation) -> bool {
    matches!(operation.state, OperationState::Sent | OperationState::Unknown)
}

impl Merging<'_> {
    fn find_unjudged(&self, findings: &mut Findings) {
        let project = self.project;
        findings.block_when(project.status != ProjectStatus::Active, PROJECT_INACTIVE);
        findings.block_when(review_mode(project) != ProjectReviewMode::Apply, NOT_APPLIED);
        findings.block_when(self.judgment.is_none(), NO_JUDGMENT);
        let weakens = self.pull.value.tier_judgment.get().is_some_and(|judgment| judgment.weakening.weakens);
        findings.block_when(weakens, WEAKENING_NOT_MERGED);
    }

    /// What the provider's state of the pull request and its checks leave open.
    fn find_unready(&self, findings: &mut Findings) {
        let pull = &self.pull.value;
        let remote = &pull.remote;
        let is_checked = pull.development_passed && pull.tested_head_sha.as_ref() == Some(&remote.head_sha);
        findings.block_when(remote.draft || !is_checked, UNCHECKED);
        if !external_checks_passed(&self.profile.required_ci, remote) {
            findings.add(CI_NOT_PASSED);
            if remote.checks.iter().any(|check| check.status == CiCheckStatus::Pending) {
                findings.wait = PullMergeState::CiWaiting;
            }
        }
        if remote.up_to_date.get() == Some(&false) {
            findings.add(BEHIND_TARGET);
            findings.wait = PullMergeState::IntegrationNeeded;
        }
        let is_protected = remote.approvals_satisfied == Some(true)
            && remote.protection_satisfied == Some(true)
            && remote.conflict == Some(false);
        if !is_protected {
            findings.add(UNPROTECTED);
        }
    }

    fn find_unprotected(&self, findings: &mut Findings) {
        let remote = &self.pull.value.remote;
        // A protection count the provider cannot state is unconfirmed, never zero.
        findings.block_when(remote.required_approvals.is_null(), PROTECTION_UNREAD);
        let is_open = |judgment| !is_tier_protected(self.project, judgment, remote);
        findings.block_when(self.judgment.is_some_and(is_open), TIER_UNPROTECTED);
    }
}

/// Whether the provider itself refuses a merge below the approvals the judged tier needs.
///
/// Only the provider can stop the merge of an approval withdrawn after Milo counted it last, so Milo merges nothing its
/// protection asks fewer approvals of than the tier does. A CodeCommit pull request carries Milo's own approval rule for the
/// tier, checked with the approvals; a count the provider could not read blocks by itself.
fn is_tier_protected(project: &Project, judgment: &PullTierJudgment, remote: &RemotePull) -> bool {
    project.connection.provider == Provider::Codecommit
        || remote.required_approvals.get().is_none_or(|protection| *protection >= judgment.required_approvals)
}

/// Merges the pull request for the judgment and approvals the call checked; its outcome is the pull request merged or
/// queued.
struct MergeWrite<'a> {
    connected: &'a Connected<'a>,
    merging: &'a Merging<'a>,
    key: &'a str,
    /// The tier and the approvals it was checked against.
    tier: PullTierLabel,
    needed: f64,
}

impl MergeWrite<'_> {
    fn automation(&self) -> &Automation {
        self.connected.automation
    }

    /// The administrator still applies tiers in the active project.
    async fn ensure_applied(&self, ctx: &Ctx) -> Result<Project> {
        let Merging { actor, project, .. } = self.merging;
        let project = self.automation().context.project(ctx, &actor.id, &project.id, Role::Admin).await?;
        ensure_active(&project)?;
        ensure(review_mode(&project) == ProjectReviewMode::Apply, Code::Conflict)?;
        let capabilities = &project.connection.capabilities;
        let halted = self.automation().apply_halted(ctx, &project, capabilities, false).await?;
        ensure(halted.is_none(), Code::Conflict)?;
        Ok(project)
    }

    /// The judgment still stands as it was checked.
    ///
    /// A person's raise or withdrawn raise keeps the judgment's fingerprint, so the tier and the approval count this merge
    /// was checked against are compared as well: a changed one sends nothing. So is the provider's own count, which a read
    /// since then may have recorded below the tier's.
    async fn ensure_judged(&self, ctx: &Ctx, project: &Project) -> Result<Entry<Pull>> {
        let stored = self.automation().pull(ctx, &self.connected.pull.id).await?;
        ensure(self.automation().is_current(ctx, &stored).await?, Code::Conflict)?;
        let remote = &stored.value.remote;
        let is_same = judged(&stored.value).is_some_and(|judgment| {
            judgment.tier == self.tier
                && approval::required(judgment.required_approvals, remote) == self.needed
                && !remote.required_approvals.is_null()
                && is_tier_protected(project, judgment, remote)
        });
        ensure(is_same, Code::Conflict)?;
        Ok(stored)
    }

    /// The work behind the pull request still stands, and no other merge of the head may still land. A re-analysis, a split,
    /// a hold or a confirmation committed since the final check sends nothing.
    async fn ensure_unstopped(&self, ctx: &Ctx) -> Result<()> {
        let automation = self.automation();
        let store = &*automation.context.store;
        let pull = self.connected.pull;
        let delivered = required::<Run>(ctx, store, &self.merging.delivered.value.id).await?.value;
        ensure(!delivered.cancel_requested, Code::Cancelled)?;
        ensure(!stopped_or_unconfirmed(&delivered), Code::Conflict)?;
        let head = Some(pull.remote.head_sha.as_str());
        let operations = automation.operations_on(ctx, &self.connected.project.id, &pull.id).await?;
        let is_other_unclear = operations
            .iter()
            .any(|operation| operation.value.key != self.key && unclear_merge(&operation.value, &pull.id, head));
        ensure(!is_other_unclear, Code::Conflict)?;
        let stops = pull_work_stops(ctx, store, &*automation.tickets, &delivered, false).await?;
        ensure(!stops.contains(&PullWorkStop::Cancelled), Code::Cancelled)?;
        ensure(stops.is_empty(), Code::Conflict)
    }
}

#[async_trait]
impl ExternalWrite for MergeWrite<'_> {
    type Outcome = RemotePull;

    async fn guard(&self, ctx: &Ctx) -> Result<()> {
        let project = self.ensure_applied(ctx).await?;
        let stored = self.ensure_judged(ctx, &project).await?;
        self.ensure_unstopped(ctx).await?;
        if stored.value.merge_operation_key.as_deref() == Some(self.key) {
            return Ok(());
        }
        let context = &*self.automation().context;
        let next = stored.object().clone();
        let next = next.with("mergeOperationKey", self.key).with("updatedAt", context.now());
        put::<Pull>(ctx, &*context.store, next, stored.value.revision).await.map(drop)
    }

    async fn send(&self, ctx: &Ctx, authority: &dyn Authority) -> Result<RemotePull> {
        let Connected { automation, project, pull, source, credential } = self.connected;
        // Approvals are counted again right before sending; a withdrawn approval stops the merge.
        let latest = automation.pull(ctx, &pull.id).await?.value;
        let count = automation.count(ctx, project, &latest, self.needed).await?;
        let is_approved = count.approvers.len() as f64 >= self.needed;
        ensure(is_approved && count.unattributed.is_empty() && count.reasons.is_empty(), Code::Conflict)?;
        let required_ci = &self.merging.profile.required_ci;
        source.merge(ctx, &project.connection, credential, &pull.remote, required_ci, authority).await?;
        match self.read_back(ctx).await? {
            Some(observed) => Ok(observed),
            None => fail(Code::OutcomeUnknown),
        }
    }

    async fn read_back(&self, ctx: &Ctx) -> Result<Option<RemotePull>> {
        self.connected.merge_outcome(ctx).await
    }

    fn kept(&self, remote: &RemotePull) -> Value {
        remote_value(remote)
    }
}

/// The record with the changes: an existing member keeps its place.
pub(crate) fn with_changes(record: &Object, changes: &Object) -> Object {
    let mut next = record.clone();
    next.extend(changes.iter());
    next
}
