//! The commits Milo adds to an open pull request after its publication: the target integrated, a conflict resolution, or a
//! CI repair.

use async_trait::async_trait;
use base::Result;
use connectors::source::{Authority, PublishInput};
use cstore::{
    FileChange, Operation, OperationKind, OperationState, Pull, PullMergeState, RemotePull, Role, Run, User,
    WorkRequest, WriteIntent,
};
use ctx::Ctx;
use domain::{Code, ensure};
use jsjson::{Object, Value, obj};
use platform::{ensure_active, hash};
use projects::{ExternalWrite, Receipt, may_have_applied, perform, read_back, receipt_id};
use records::{Entry, put, required, stored, unique};
use store::atomic;

use crate::delivery::Delivery;
use crate::observed::{ended_merge, remote_value, set_merge_state};
use crate::outcome::{confirmed_head, is_first_merge};
use crate::publication::is_open;
use crate::publication_body::{LaterCommit, LaterCommitKind, publication_body};
use crate::pull_work::pull_work_stops;
use crate::repository::{Repository, WrittenHead};
use crate::trees::repaired_from_tip;
use crate::writes::recorded_heads;

/// A CI repair round's changes.
#[derive(Clone, Copy, Debug)]
pub struct RepairInput<'a> {
    pub changes: &'a [FileChange],
    /// The round that made them.
    pub round: Option<&'a Run>,
}

/// A commit Milo adds onto an open pull request.
#[derive(Clone, Copy, Debug)]
pub struct IntegrateInput<'a> {
    /// The target commit it is published on.
    pub target_sha: &'a str,
    pub changes: &'a [FileChange],
    /// Whether it is a CI repair round's.
    pub is_repair: bool,
    /// The round that made it.
    pub round: Option<&'a Run>,
}

impl IntegrateInput<'_> {
    fn operation(&self) -> OperationKind {
        if self.is_repair { OperationKind::CiRepair } else { OperationKind::Integrate }
    }

    fn commit_kind(&self) -> LaterCommitKind {
        match (self.is_repair, self.round) {
            (true, _) => LaterCommitKind::CiRepair,
            (false, Some(_)) => LaterCommitKind::ConflictResolution,
            (false, None) => LaterCommitKind::Integration,
        }
    }

    /// The commit's task label: the round that made the commit, or the integrated target.
    fn label(&self, delivered: &Run) -> String {
        let delivered = &delivered.id;
        match (self.round, self.is_repair) {
            (Some(round), true) => format!("{} CI repair of {delivered}", round.id),
            (Some(round), false) => format!("{} conflict resolution of {delivered}", round.id),
            (None, true) => format!("{delivered} CI repair"),
            (None, false) => format!("{delivered} integration of {}", self.target_sha),
        }
    }
}

/// The write of an integration or CI repair commit under its receipt.
struct CommitWrite<'a> {
    delivery: &'a Delivery,
    actor: &'a User,
    repository: &'a Repository<'a>,
    /// The pull request as it was when the call read it, with the run that delivered it and that run's request.
    pull: &'a Pull,
    delivered: &'a Run,
    request: &'a WorkRequest,
    input: &'a IntegrateInput<'a>,
    key: &'a str,
    /// The head it is written onto.
    head: &'a str,
    intent: &'a WriteIntent,
}

#[async_trait]
impl ExternalWrite for CommitWrite<'_> {
    type Outcome = WrittenHead;

    /// Like a publication, a new commit is admitted and sent only under the committer's current authority on an active
    /// project, onto the head Milo itself published; reading an admitted one back needs neither.
    async fn guard(&self, ctx: &Ctx) -> Result<()> {
        let context = &*self.delivery.context;
        let store = &*context.store;
        let project_id = &self.repository.project.id;
        let project = context.project(ctx, &self.actor.id, project_id, Role::Contributor).await?;
        ensure_active(&project)?;
        let current = required::<Pull>(ctx, store, &self.pull.id).await?.value;
        ensure(current.remote.head_sha == self.head, Code::Conflict)?;
        ensure(current.published_head_sha.as_deref() == Some(self.head), Code::Conflict)?;
        // Only a change its request still stands behind gets Milo's commit; a hold pauses it.
        let delivered = required::<Run>(ctx, store, &current.run_id).await?.value;
        let stops = pull_work_stops(ctx, store, &*self.delivery.tickets, &delivered, false).await?;
        ensure(stops.is_empty(), Code::Conflict)?;
        let kind = self.input.operation();
        self.delivery.assert_settled(ctx, project_id, &self.pull.logical_key, kind, self.key).await
    }

    async fn send(&self, ctx: &Ctx, authority: &dyn Authority) -> Result<WrittenHead> {
        let Repository { source, project, credential } = self.repository;
        let label = self.input.label(self.delivered);
        let later = LaterCommit {
            kind: self.input.commit_kind(),
            label: &label,
            evidence_head: self.pull.proved_head_sha.as_deref(),
            target_sha: (!self.input.is_repair).then_some(self.input.target_sha),
            round: self.input.round,
        };
        let body = publication_body(self.request, self.delivered, Some(&later));
        let body = self.delivery.context.store.redact(ctx, &project.id, &body).await?;
        let input = PublishInput {
            task_id: label,
            branch: self.pull.remote.branch.clone(),
            base_sha: self.input.target_sha.to_owned(),
            expected_head: Some(self.head.to_owned()),
            expected_pull: Some(self.pull.remote.remote_id.clone()),
            changes: self.input.changes.to_vec(),
            title: self.request.title.clone(),
            body,
            draft: self.pull.remote.draft,
        };
        let written = source.publish(ctx, &project.connection, credential, &input, authority).await?;
        let is_unchanged = written.head_sha == self.head;
        Ok(WrittenHead { written, shown: None, is_unchanged })
    }

    async fn read_back(&self, ctx: &Ctx) -> Result<Option<WrittenHead>> {
        let kind = self.input.operation();
        self.delivery.find_commit(ctx, self.repository, kind, &self.pull.id, self.intent).await
    }

    fn kept(&self, outcome: &WrittenHead) -> Value {
        remote_value(&outcome.written)
    }
}

impl Delivery {
    /// Publishes a CI repair round's changes as one new commit on the verified head.
    ///
    /// Publication is expressed against the current target tip, so the changes are the difference from the tip to the head
    /// with the repair applied. The pull request contains the tip, so the commit's only parent is the head, and the
    /// integration base it records stays as it was.
    pub async fn repair(
        &self,
        ctx: &Ctx,
        actor: &User,
        project_id: &str,
        pull_id: &str,
        input: RepairInput<'_>,
    ) -> Result<Entry<Pull>> {
        let context = &*self.context;
        let project = context.project(ctx, &actor.id, project_id, Role::Contributor).await?;
        let pull = required::<Pull>(ctx, &*context.store, pull_id).await?.value;
        let is_behind = pull.remote.up_to_date.get() == Some(&false);
        ensure(pull.project_id == project_id && !is_behind, Code::Conflict)?;
        let repository = self.repository(ctx, &project).await?;
        let tip = context.current_source(ctx, &actor.id, project_id).await?.branch_sha;
        // Both trees are read; either failing fails the repair.
        let head = repository.snapshot(ctx, &pull.remote.head_sha).await;
        let target = repository.snapshot(ctx, &tip).await;
        let (head, target) = (head?, target?);
        ensure(head.complete && target.complete, Code::NotReady)?;
        let changes = &repaired_from_tip(&target, &head, input.changes)?;
        let input = IntegrateInput { target_sha: &tip, changes, is_repair: true, round: input.round };
        Box::pin(self.integrate(ctx, actor, project_id, pull_id, input)).await
    }

    /// Integrates the target tip into an open Milo pull request: the pull request's changes are published again on the tip
    /// as a new commit whose parents are the current head and the tip, so the branch keeps every commit and nothing is
    /// force-pushed. A repair's commit is a CI repair round's instead, and the integration base stays as it was.
    ///
    /// Only a head Milo itself published is integrated; a person's later commit leaves integration to people. The new head
    /// is Milo's and needs checks, a review tier and approvals again. Like a merge, it is sent only while the request still
    /// stands behind the change (see [`pull_work_stops`]). A lost response is settled by reading the branch, never by writing
    /// again: the receipt keeps what it intended, so a later pass reads it back by itself (see
    /// [`settle_commit`](Self::settle_commit)).
    ///
    /// The committer's current role, the project's active state and the head are checked again right before anything is
    /// sent. The commit message names the round that made the commit or the integrated target, and the description sent
    /// with it ties the delivered run's evidence to the head it proved. Before a new commit is admitted, the pull request is
    /// read by its id: one a person closed meanwhile is recorded so and gets nothing (`conflict`), and the connector writes
    /// only while that pull request is open on the branch at the expected head, so nothing is ever recorded on or written to
    /// a person's pull request opened from the branch.
    pub async fn integrate(
        &self,
        ctx: &Ctx,
        actor: &User,
        project_id: &str,
        pull_id: &str,
        input: IntegrateInput<'_>,
    ) -> Result<Entry<Pull>> {
        let context = &*self.context;
        let store = &*context.store;
        let project = &context.project(ctx, &actor.id, project_id, Role::Contributor).await?;
        let mut pull = required::<Pull>(ctx, store, pull_id).await?.value;
        ensure(pull.project_id == project_id && is_open(&pull), Code::NotFound)?;
        ensure(pull.published_head_sha.as_ref() == Some(&pull.remote.head_sha), Code::Conflict)?;
        ensure(!input.changes.is_empty(), Code::NotReady)?;
        let (head, target_sha, kind) = (&pull.remote.head_sha.clone(), input.target_sha, input.operation());
        let of_head = format!("{pull_id}:{head}:{target_sha}");
        let key = &if input.is_repair { format!("repair:{of_head}") } else { of_head };
        // Before Milo pushes a new commit onto its pull request's branch, that pull request is read by its id, and a head
        // that moved is not integrated. A commit admitted earlier is only read back.
        let earlier = stored::<Operation>(ctx, store, &receipt_id(project_id, kind, key)).await?;
        if !earlier.is_some_and(|earlier| may_have_applied(&earlier.value)) {
            pull = self.refresh(ctx, actor, project_id, pull_id).await?.value;
            ensure(is_open(&pull) && pull.remote.head_sha == *head, Code::Conflict)?;
        }
        let delivered = &required::<Run>(ctx, store, &pull.run_id).await?.value;
        let request_id = delivered.request_id.as_deref().ok_or(Code::NotFound)?;
        let request = &required::<WorkRequest>(ctx, store, request_id).await?.value;
        let repository = &self.repository(ctx, project).await?;

        let intent = &WriteIntent {
            logical_key: pull.logical_key.clone(),
            branch: pull.remote.branch.clone(),
            head: Some(head.clone()),
            base: target_sha.to_owned(),
            changes: input.changes.to_vec(),
        };
        let changes: Vec<Object> = input.changes.iter().map(change_object).collect();
        let print = &hash(obj! {
            "integrate" => &pull.id,
            "head" => head,
            "target" => target_sha,
            "changes" => &*changes,
        });
        let recorded_intent = &obj! {
            "logicalKey" => &intent.logical_key,
            "branch" => &intent.branch,
            "head" => head,
            "base" => target_sha,
            "changes" => changes,
        };
        let receipt = Receipt {
            actor_id: &actor.id,
            project_id,
            kind,
            key,
            target_id: &pull.id,
            fingerprint: print,
            intent: Some(recorded_intent),
            tier_write: None,
            read_only: false,
        };
        let write = CommitWrite {
            delivery: self,
            actor,
            repository,
            pull: &pull,
            delivered,
            request,
            input: &input,
            key,
            head,
            intent,
        };
        let written = perform(ctx, context, &receipt, &write).await?;
        self.record_commit(ctx, actor, &pull.id, kind, target_sha, &written).await
    }

    /// Reads an integration or CI repair commit back by its receipt alone, sending nothing: one whose answer and immediate
    /// read were lost (unknown, or sent by an invocation that has surely ended), or one confirmed whose head its pull
    /// request does not record yet.
    ///
    /// Whatever the pull request record, its landing or the project's processing mode now show, the commit is found on its
    /// branch by exactly the tree it intended, also below a person's later commit, and recorded on its pull request as
    /// Milo's head, which frees its logical change. Answers the pull request, or None while reads cannot establish the
    /// commit; an administrator may then settle it (see [`settle_write`](Self::settle_write)).
    pub async fn settle_commit(
        &self,
        ctx: &Ctx,
        actor: &User,
        project_id: &str,
        id: &str,
    ) -> Result<Option<Entry<Pull>>> {
        let context = &*self.context;
        let store = &*context.store;
        let project = context.project(ctx, &actor.id, project_id, Role::Viewer).await?;
        let receipt = &required::<Operation>(ctx, store, id).await?.value;
        let Operation { kind, target_id, .. } = receipt;
        let is_commit = matches!(kind, OperationKind::Integrate | OperationKind::CiRepair);
        let intent = receipt.intent.get().filter(|_| receipt.project_id == project_id && is_commit);
        let intent = intent.ok_or(Code::NotFound)?;
        let repository = &self.repository(ctx, &project).await?;
        let found = Box::pin(self.find_commit(ctx, repository, *kind, target_id, intent));
        let found = if receipt.state == OperationState::Confirmed {
            // An administrator's settlement is the outcome; there is no commit of it to record.
            if receipt.settlement.is_value() {
                return Ok(None);
            }
            let confirmed = confirmed_head(receipt)?.filter(|head| !head.is_empty());
            let pull = required::<Pull>(ctx, store, target_id).await?.value;
            let is_unrecorded =
                |head: &String| Some(head) != intent.head.as_ref() && !recorded_heads(&pull).contains(head);
            let Some(confirmed) = confirmed.filter(is_unrecorded) else { return Ok(None) };
            found.await?.filter(|found| found.written.head_sha == confirmed)
        } else {
            read_back(ctx, context, &receipt.id, found, |found| remote_value(&found.written)).await?
        };
        let Some(found) = found else { return Ok(None) };
        self.record_commit(ctx, actor, target_id, *kind, &intent.base, &found).await.map(Some)
    }

    /// The Milo commit the intent describes on the pull request's branch, read from the provider only. None while no read
    /// establishes it.
    ///
    /// A head that did not move settles it only when it already holds exactly that tree, as a Git provider answers a commit
    /// that would change nothing; the head then keeps everything established for it. A moved head is Milo's commit only when
    /// its tree is exactly the target tip with the changes, so a person's push in the meantime is never recorded as Milo's.
    /// A person may also have committed on top of it before it was read back (see [`Repository::below`]); the commits above
    /// it stay the person's. Only the pull request the commit was made on counts (see [`own_pull`](Self::own_pull)).
    async fn find_commit(
        &self,
        ctx: &Ctx,
        repository: &Repository<'_>,
        kind: OperationKind,
        pull_id: &str,
        intent: &WriteIntent,
    ) -> Result<Option<WrittenHead>> {
        let Some(shown) = repository.find_pull(ctx, &intent.branch).await? else { return Ok(None) };
        let own = self.own_pull(ctx, repository, kind, pull_id, intent, shown).await?;
        let Some(record) = own.record.filter(|_| own.is_own) else { return Ok(None) };
        let remote = own.remote;
        let tree = repository.intended_tree(ctx, intent).await?;
        let is_unchanged = intent.head.as_ref() == Some(&remote.head_sha);
        if is_unchanged && remote.up_to_date.get() == Some(&false) {
            return Ok(None);
        }
        if tree.is_at(ctx, &remote.head_sha).await? {
            return Ok(Some(WrittenHead { written: remote, shown: None, is_unchanged }));
        }
        if is_unchanged {
            return Ok(None);
        }
        let written_onto = intent.head.iter().filter(|head| !head.is_empty()).cloned();
        let known = unique(recorded_heads(&record.value).into_iter().chain(written_onto));
        repository.written_below(ctx, remote, &known, &tree).await
    }

    /// Records an established integration or CI repair commit on its pull request.
    ///
    /// A head the read-back found unchanged already holds what the commit would have carried: it keeps its checks, tier,
    /// approvals and labels, and only the integration base moves with an integration. Otherwise the commit is Milo's new
    /// published head, which is checked, reviewed and approved again; a person's commit read back above it stays the pull
    /// request's current head. A head recorded already, by an earlier read, is not recorded again.
    ///
    /// The read-back may find the pull request already ended, as a person merged or closed it meanwhile: its merge state is
    /// then recorded as any read records it, and a merge recorded here for the first time is followed up like every other
    /// observed merge, so a person's merge keeps who merged it.
    async fn record_commit(
        &self,
        ctx: &Ctx,
        actor: &User,
        pull_id: &str,
        kind: OperationKind,
        target_sha: &str,
        commit: &WrittenHead,
    ) -> Result<Entry<Pull>> {
        let context = &*self.context;
        let store = &*context.store;
        let transaction = atomic(store, ctx, |ctx| async move {
            let current = required::<Pull>(&ctx, store, pull_id).await?;
            let mut heads = recorded_heads(&current.value);
            if !commit.is_unchanged && heads.contains(&commit.written.head_sha) {
                return Ok(None);
            }
            heads.push(commit.written.head_sha.clone());
            let next = current.object().clone();
            let next = committed_record(next, kind, target_sha, commit, unique(heads));
            let recorded =
                put::<Pull>(&ctx, store, next.with("updatedAt", context.now()), current.value.revision).await?;
            let is_repair = kind == OperationKind::CiRepair;
            let action = if is_repair { "pull.ci_repaired" } else { "pull.integrated" };
            store.audit(&ctx, &current.value.project_id, &actor.id, action, pull_id, context.now())?;
            Ok(Some((recorded, is_first_merge(commit.now(), Some(&current.value)))))
        });
        if let Some((recorded, is_merge)) = transaction.await? {
            if is_merge {
                self.follow_merge(ctx, &recorded, true).await;
            }
            // The new head has no review tier yet, so the previous head's tier label must not stay on it.
            if !commit.is_unchanged {
                self.release_tier_label(ctx, actor, &recorded).await;
            }
        }
        required(ctx, store, pull_id).await
    }
}

/// The record of a pull request that got the commit, with every head Milo published on it.
fn committed_record(
    mut pull: Object,
    kind: OperationKind,
    target_sha: &str,
    commit: &WrittenHead,
    heads: Vec<String>,
) -> Object {
    let now: &RemotePull = commit.now();
    // A repair commit sits on the head; the target the branch last integrated is unchanged.
    let integrated_base = match (kind, pull.member("integratedBase")) {
        (OperationKind::CiRepair, Value::Undefined) => Value::Null,
        (OperationKind::CiRepair, base) => base.clone(),
        _ => target_sha.into(),
    };
    pull.set("remote", remote_value(now));
    if commit.is_unchanged {
        pull.set("integratedBase", integrated_base);
    } else {
        pull.set("publishedHeadSha", &commit.written.head_sha)
            .set("publishedHeads", heads)
            .set("integratedBase", integrated_base)
            .set("testedHeadSha", Value::Null)
            .set("developmentPassed", false);
        // A new head is checked, reviewed and approved again.
        for key in ["tierJudgment", "tierBasis", "reviewRequest", "approvals", "landing", "ciRepair"] {
            pull.set(key, Value::Null);
        }
    }
    let fresh = (!commit.is_unchanged).then_some(PullMergeState::NotRequested);
    if let Some(state) = ended_merge(now.state).or(fresh) {
        set_merge_state(&mut pull, state);
    }
    pull
}

/// A file change as Milo writes one: path, content, encoding and, when stated, executable.
fn change_object(change: &FileChange) -> Object {
    let mut object = obj! {
        "path" => &change.path,
        "content" => Value::or_null(change.content.as_deref()),
        "encoding" => change.encoding.as_str(),
    };
    if let Some(executable) = change.executable {
        object.set("executable", executable);
    }
    object
}
