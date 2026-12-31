//! The publication of finished work as the pull request of its logical change.

use std::collections::HashSet;

use async_trait::async_trait;
use base::Result;
use connectors::source::{Authority, PublishInput};
use cstore::{
    Operation, OperationKind, OperationState, Project, Pull, RemotePullState, Role, Run, User, WriteIntent,
    WriteSettlementOutcome,
};
use ctx::Ctx;
use domain::{Code, ensure};
use factory_loop_domain::{batch_pull, improvement_of};
use jsjson::{Value, obj};
use platform::{hash, hash_text};
use projects::{ExternalWrite, Receipt, may_have_applied, perform};
use records::{Entry, listed, put, required};
use store::atomic;

use crate::delivery::Delivery;
use crate::observed::remote_value;
use crate::outcome::confirmed_head;
use crate::repository::{Repository, WrittenHead};
use crate::writes::is_unclear;

/// What a call publishes.
#[derive(Clone, Copy)]
pub(crate) struct Publication<'a> {
    pub run: &'a Entry<Run>,
    /// The file changes as their record keeps them.
    pub changes: &'a [Value],
    pub title: &'a str,
    pub body: &'a str,
    /// Whether a new write of them opens a draft.
    pub draft: bool,
    pub logical_key: &'a str,
    /// What follows the run's id in the commit's task id.
    pub commit_label: Option<&'a str>,
    /// Only an earlier write of exactly these changes is read back; nothing is admitted.
    pub settle_only: bool,
}

/// What Milo records of a logical change when a call sets out to publish it.
struct History {
    pulls: Vec<Entry<Pull>>,
    /// Its open pull requests that belong to an improvement batch that ended: a later run never updates them, and a new
    /// write waits for them.
    ended_pulls: Vec<Entry<Pull>>,
    /// The branches of publications that ended with their improvement batch once a person rewrote the pull request each
    /// made: that pull request and its branch stay the person's.
    left_branches: Vec<String>,
    /// The branches of publications an administrator settled as not applied, which may now carry a pull request a person
    /// opened from Milo's push.
    unapplied_branches: HashSet<String>,
}

impl History {
    /// The open pull request a new write updates.
    fn open_pull(&self) -> Option<&Entry<Pull>> {
        let is_ended = |pull: &Entry<Pull>| self.ended_pulls.iter().any(|ended| ended.value.id == pull.value.id);
        self.pulls.iter().find(|pull| is_open(&pull.value) && !is_ended(pull))
    }

    /// Whether an earlier pull request of the logical change, Milo's or one left to a person, is on the branch.
    fn uses(&self, branch: &str) -> bool {
        self.pulls.iter().any(|pull| pull.value.remote.branch == branch)
            || self.left_branches.iter().any(|left| left == branch)
    }
}

pub(crate) fn is_open(pull: &Pull) -> bool {
    pull.remote.state == RemotePullState::Open
}

/// The write of a publication under its receipt.
struct PublicationWrite<'a> {
    delivery: &'a Delivery,
    actor: &'a User,
    repository: &'a Repository<'a>,
    publication: &'a Publication<'a>,
    draft: bool,
    key: &'a str,
    /// The open pull request it updates; None when it opens one.
    updated: Option<&'a Pull>,
    intent: WriteIntent,
    /// The head the provider confirmed for this very write, when it answered before the record was lost.
    confirmed_head: Option<String>,
}

#[async_trait]
impl ExternalWrite for PublicationWrite<'_> {
    type Outcome = WrittenHead;

    async fn guard(&self, ctx: &Ctx) -> Result<()> {
        let project_id = &self.repository.project.id;
        let logical_key = self.publication.logical_key;
        self.delivery.guard(ctx, self.actor, &self.publication.run.value, self.draft).await?;
        self.delivery.assert_settled(ctx, project_id, logical_key, OperationKind::Publish, self.key).await?;
        // One logical change has at most one open pull request: a write that would leave another one open beside the pull
        // request it updates or opens is refused before it is sent.
        let pulls = listed::<Pull>(ctx, &*self.delivery.context.store, Some(project_id)).await?;
        let is_other = |pull: &Pull| self.updated.is_none_or(|updated| pull.id != updated.id);
        let has_other = pulls
            .iter()
            .any(|pull| pull.value.logical_key == logical_key && is_open(&pull.value) && is_other(&pull.value));
        ensure(!has_other, Code::Conflict)
    }

    async fn may_begin(&self, ctx: &Ctx) -> Result<()> {
        self.delivery.assert_may_begin(ctx, &self.publication.run.value).await
    }

    async fn send(&self, ctx: &Ctx, authority: &dyn Authority) -> Result<WrittenHead> {
        let Repository { source, project, credential } = self.repository;
        let Publication { run, title, body, commit_label, .. } = *self.publication;
        let body = self.delivery.context.store.redact(ctx, &project.id, body).await?;
        let task_id = match commit_label {
            Some(label) => format!("{} {label}", run.value.id),
            None => run.value.id.clone(),
        };
        let input = PublishInput {
            task_id,
            branch: self.intent.branch.clone(),
            base_sha: run.value.source_sha.clone(),
            expected_head: self.updated.and_then(|pull| pull.published_head_sha.clone()),
            expected_pull: self.updated.map(|pull| pull.remote.remote_id.clone()),
            changes: self.intent.changes.clone(),
            title: title.to_owned(),
            body,
            draft: self.draft,
        };
        let written = source.publish(ctx, &project.connection, credential, &input, authority).await?;
        Ok(WrittenHead { written, shown: None, is_unchanged: false })
    }

    /// Only the pull request this write was made on counts (see [`Delivery::own_pull`]), and only a commit that holds
    /// exactly the tree the write intended is its result.
    async fn read_back(&self, ctx: &Ctx) -> Result<Option<WrittenHead>> {
        let (delivery, repository, intent) = (self.delivery, self.repository, &self.intent);
        let run = &self.publication.run.value;
        let Some(shown) = repository.find_pull(ctx, &intent.branch).await? else { return Ok(None) };
        let own = delivery.own_pull(ctx, repository, OperationKind::Publish, &run.id, intent, shown).await?;
        if !own.is_own {
            return Ok(None);
        }
        let remote = own.remote;
        // A new pull request is created in the requested draft state by one write, and a finished one no longer changes: a
        // different draft state there is a person's later decision. Converting an existing open pull request is a separate
        // write that may have been lost, so a difference there stays unknown.
        if remote.draft != self.draft && remote.state == RemotePullState::Open && self.updated.is_some() {
            return Ok(None);
        }
        let tree = repository.intended_tree(ctx, intent).await?;
        let recorded = own.record.iter().flat_map(|own| {
            own.value.published_heads.iter().flatten().chain(own.value.published_head_sha.as_ref()).cloned()
        });
        let mut known: Vec<String> = recorded.filter(|head| !head.is_empty()).collect();
        // A head Milo recorded for the pull request before this write, which the provider did not confirm as this write's
        // answer, is the result of that earlier write. The lost write settles on it only when that head already holds
        // exactly the tree the write intended, as a Git provider answers an identical candidate with the unchanged head;
        // the head keeps what was established for it and gains no proof.
        let is_unchanged =
            known.contains(&remote.head_sha) && self.confirmed_head.as_ref() != Some(&remote.head_sha);
        if tree.is_at(ctx, &remote.head_sha).await? {
            return Ok(Some(WrittenHead { written: remote, shown: None, is_unchanged }));
        }
        if is_unchanged {
            return Ok(None);
        }
        // A person may have committed on top of the write before it was read back. The pull request as this write left it
        // ends at its own commit, and the commits above it stay the person's.
        known.push(run.source_sha.clone());
        repository.written_below(ctx, remote, &known, &tree).await
    }

    fn kept(&self, outcome: &WrittenHead) -> Value {
        remote_value(&outcome.written)
    }
}

impl Delivery {
    /// Writes the changes as the pull request of the logical change.
    ///
    /// One logical change has at most one open pull request: an earlier one a later one superseded is never recorded open
    /// again, even once a person reopens it (see [`refresh`](Self::refresh)), and a write while Milo records another one
    /// open beside the pull request it updates or opens is refused (`conflict`) before anything is sent. An open one is
    /// updated in place on its branch, and only while its head is still the one Milo published and the provider, reading
    /// that pull request by its id right before, still shows it open. One a person closed meanwhile is recorded so, its
    /// branch gets nothing, and the write goes to a new branch, so a person's pull request opened from that branch is never
    /// updated.
    ///
    /// Otherwise the branch is named after the logical change and the number of its finished (merged or closed) pull
    /// requests: a merged pull request is never reused, and every run of the same delivery shares one branch, so a rerun
    /// after a lost response finds the earlier remote result instead of opening a second pull request. A branch an earlier
    /// pull request of the logical change is on, or a person's that a publication ended with its improvement batch left, is
    /// skipped, and so is the branch of a publication settled as not applied while the provider lists any pull request
    /// there. An ended improvement batch's own open pull request is never updated by a later run, and a new write waits
    /// while it or such a person's pull request is open.
    ///
    /// The branch and the draft decision are recorded on the run before each attempt. Once a write of exactly these changes
    /// may have reached the provider, they stay fixed: reading a lost result back uses the receipt that write was admitted
    /// under, even if the rule deciding drafts changes later. Different changes of the same run are a new write: they wait
    /// while an earlier write of the run is still unsettled, and otherwise get their own draft decision and a fresh
    /// admission check. Any new write also waits while a write of another run of the same logical change, or a Milo commit
    /// on its pull request, is unsettled.
    ///
    /// A lost write is settled only by a commit holding exactly the tree it intended that no other run's publication
    /// produced (below a later head, the single such commit written onto the head the write was made onto), and a person's
    /// commit read back above that commit stays the pull request's head without becoming Milo's. The pull request counts as
    /// development-checked only when it is an ordinary one, the run's own verification proves its changes and its head is
    /// the one Milo wrote.
    ///
    /// A call that found a write of exactly these changes to read back, and every `settle_only` call, stays a read: should an
    /// administrator settle that write as not applied, or restart recovery release it, before it is read, the call answers
    /// `conflict` and admits and sends nothing, since none of the checks of a new write ran for it.
    pub(crate) async fn publish(
        &self,
        ctx: &Ctx,
        actor: &User,
        publication: &Publication<'_>,
    ) -> Result<Entry<Pull>> {
        loop {
            // An attempt is a large future, and every publication of the service holds this one.
            if let Some(pull) = Box::pin(self.publish_once(ctx, actor, publication)).await? {
                return Ok(pull);
            }
        }
    }

    /// One attempt of [`publish`](Self::publish). None when the pull request it set out to update turned out closed: what
    /// Milo records of the logical change changed, so the write has to find its branch again.
    async fn publish_once(
        &self,
        ctx: &Ctx,
        actor: &User,
        publication: &Publication<'_>,
    ) -> Result<Option<Entry<Pull>>> {
        let context = &*self.context;
        let Publication { run, logical_key, .. } = *publication;
        let project = &context.project(ctx, &actor.id, &run.value.project_id, Role::Viewer).await?;
        let submissions = self.submissions(ctx, &project.id, &run.value.id).await?;
        let history = self.history(ctx, project, run, logical_key).await?;
        let repository = &self.repository(ctx, project).await?;
        let derived_branch = match history.open_pull() {
            Some(open) => open.value.remote.branch.clone(),
            None => new_branch(ctx, repository, logical_key, &history).await?,
        };
        let fixed_branch = run.value.publication_branch.clone().unwrap_or_else(|| derived_branch.clone());

        // The draft decision a receipt of exactly these changes was admitted under. A run published before its draft
        // decision was kept settles under the decision its receipt was made with.
        let submission = |print: &str| submissions.iter().find(|receipt| receipt.value.fingerprint == print);
        let candidates = match run.value.publication_draft {
            Some(draft) => vec![draft],
            None => vec![publication.draft, !publication.draft],
        };
        let admitted = candidates
            .into_iter()
            .find(|draft| submission(&fingerprint(publication, *draft, &fixed_branch)).is_some());
        let is_settling = admitted.is_some();
        // A new write never overtakes an earlier one of the same run whose outcome is still unknown.
        let is_clear = submissions.iter().all(|receipt| receipt.value.state == OperationState::Confirmed);
        ensure(is_settling || (is_clear && !publication.settle_only), Code::OutcomeUnknown)?;
        // Without a write of these changes that may have reached the provider nothing is fixed yet, so a stale earlier
        // choice, such as the branch of a pull request that has merged since, is derived again.
        let (branch, draft) = match admitted {
            Some(draft) => (fixed_branch, draft),
            None => (derived_branch, publication.draft),
        };
        let print = &fingerprint(publication, draft, &branch);
        let earlier = submission(print);

        let mut updated = history.open_pull().cloned();
        if is_settling {
            // An outcome that is recorded already is only read back, so an unchanged diff keeps its judged tier, approvals,
            // review request and tier label, and a head Milo or another run added since is never taken as this run's
            // checked result.
            if let Some(recorded) = self.recorded_result(ctx, &run.value, earlier).await? {
                return self.refresh(ctx, actor, &project.id, &recorded.value.id).await.map(Some);
            }
        } else {
            self.guard(ctx, actor, &run.value, draft).await?;
            self.assert_may_begin(ctx, &run.value).await?;
            assert_batch_pull_open(&run.value, &history)?;
            // Before Milo writes onto its open pull request's branch again, that pull request is read by its id.
            if let Some(open) = updated {
                let read = self.refresh(ctx, actor, &project.id, &open.value.id).await?;
                if !is_open(&read.value) {
                    // An improvement batch's later commit is not delivered at all then.
                    ensure(improvement_of(&run.value).is_none(), Code::Conflict)?;
                    return Ok(None);
                }
                updated = Some(read);
            }
            if !history.left_branches.is_empty() || !history.ended_pulls.is_empty() {
                let History { left_branches, ended_pulls, .. } = &history;
                self.await_ended_pulls(ctx, actor, repository, &run.value.id, left_branches, ended_pulls).await?;
            }
        }
        self.record_choice(ctx, &run.value, &branch, draft).await?;
        if !is_settling && let Some(open) = &updated {
            let published = open.value.published_head_sha.as_ref();
            ensure(published == Some(&open.value.remote.head_sha), Code::Conflict)?;
        }

        // A write of exactly these changes admitted earlier keeps what it intended then.
        let admitted_intent = earlier.and_then(|earlier| earlier.object().object("intent"));
        let intent = &admitted_intent.cloned().unwrap_or_else(|| {
            let head = updated.as_ref().and_then(|open| open.value.published_head_sha.as_deref());
            obj! {
                "logicalKey" => logical_key,
                "branch" => &branch,
                "head" => Value::or_null(head),
                "base" => &run.value.source_sha,
                "changes" => publication.changes,
            }
        });
        let key = &format!("{}:{print}", run.value.id);
        let write = PublicationWrite {
            delivery: self,
            actor,
            repository,
            publication,
            draft,
            key,
            updated: updated.as_ref().map(|open| &open.value),
            intent: jsjson::from_value(intent.into())?,
            confirmed_head: earlier.map(|earlier| confirmed_head(&earlier.value)).transpose()?.flatten(),
        };
        let receipt = Receipt {
            actor_id: &actor.id,
            project_id: &project.id,
            kind: OperationKind::Publish,
            key,
            target_id: &run.value.id,
            fingerprint: print,
            intent: Some(intent),
            tier_write: None,
            // A call that set out to read an earlier receipt back stays a read, whatever happened to that receipt since:
            // none of the checks above ran for a new write.
            read_only: is_settling,
        };
        let written = perform(ctx, context, &receipt, &write).await?;
        let recorded = if written.is_unchanged {
            self.settle_on_unchanged(ctx, actor, project, publication, draft, &written.written).await
        } else {
            self.record_publication(ctx, actor, project, publication, draft, &written).await
        };
        recorded.map(Some)
    }

    /// The run's publish receipts that may have reached the provider; only these make a repeated call read-only.
    pub(crate) async fn submissions(
        &self,
        ctx: &Ctx,
        project_id: &str,
        run_id: &str,
    ) -> Result<Vec<Entry<Operation>>> {
        let mut operations = listed::<Operation>(ctx, &*self.context.store, Some(project_id)).await?;
        operations.retain(|operation| {
            let operation = &operation.value;
            operation.kind == OperationKind::Publish && operation.target_id == run_id && may_have_applied(operation)
        });
        Ok(operations)
    }

    async fn history(&self, ctx: &Ctx, project: &Project, run: &Entry<Run>, logical_key: &str) -> Result<History> {
        let store = &*self.context.store;
        let mut pulls = listed::<Pull>(ctx, store, Some(&project.id)).await?;
        pulls.retain(|pull| pull.value.logical_key == logical_key);
        let ended_pulls = self.ended_batch_pulls(ctx, &project.id, &pulls, &run.value).await?;
        let (mut left_branches, mut unapplied_branches) = (Vec::new(), HashSet::new());
        for operation in listed::<Operation>(ctx, store, Some(&project.id)).await? {
            let Operation { kind: OperationKind::Publish, settlement, intent, .. } = operation.value else {
                continue;
            };
            let (Some(settlement), Some(intent)) = (settlement.into_option(), intent.into_option()) else {
                continue;
            };
            if intent.logical_key != logical_key {
                continue;
            }
            match settlement.outcome {
                WriteSettlementOutcome::EndedWithBatch => left_branches.push(intent.branch),
                WriteSettlementOutcome::NotApplied => {
                    unapplied_branches.insert(intent.branch);
                }
                WriteSettlementOutcome::Rewritten | WriteSettlementOutcome::Unidentified => {}
            }
        }
        Ok(History { pulls, ended_pulls, left_branches, unapplied_branches })
    }

    /// Records on the run the branch and draft decision of the attempt about to be made.
    async fn record_choice(&self, ctx: &Ctx, run: &Run, branch: &str, draft: bool) -> Result<()> {
        if run.publication_branch.as_deref() == Some(branch) && run.publication_draft == Some(draft) {
            return Ok(());
        }
        let store = &*self.context.store;
        let transaction = atomic(store, ctx, |ctx| async move {
            let current = required::<Run>(&ctx, store, &run.id).await?;
            let next = current.object().clone().with("publicationBranch", branch).with("publicationDraft", draft);
            put::<Run>(&ctx, store, next, current.value.revision).await
        });
        transaction.await?;
        Ok(())
    }

    /// Holds a new write of a logical change while another write of it may have reached the provider without a confirmed
    /// outcome (`outcome_unknown`): a publication of any of its runs, or an integration or CI repair commit on its pull
    /// request. Only reading that write back settles it. `kind` and `key` name the receipt being admitted, which never
    /// blocks itself.
    pub(crate) async fn assert_settled(
        &self,
        ctx: &Ctx,
        project_id: &str,
        logical_key: &str,
        kind: OperationKind,
        key: &str,
    ) -> Result<()> {
        let store = &*self.context.store;
        let mut runs = listed::<Run>(ctx, store, Some(project_id)).await?;
        runs.retain(|run| run.value.logical_key == logical_key);
        let mut pulls = listed::<Pull>(ctx, store, Some(project_id)).await?;
        pulls.retain(|pull| pull.value.logical_key == logical_key);
        let operations = listed::<Operation>(ctx, store, Some(project_id)).await?;
        let is_of_change = |operation: &Operation| match operation.kind {
            OperationKind::Publish => runs.iter().any(|run| run.value.id == operation.target_id),
            OperationKind::Integrate | OperationKind::CiRepair => {
                pulls.iter().any(|pull| pull.value.id == operation.target_id)
            }
            _ => false,
        };
        let is_admitted = |operation: &Operation| operation.kind == kind && operation.key == key;
        let holds = operations
            .iter()
            .any(|Entry { value, .. }| is_unclear(value) && !is_admitted(value) && is_of_change(value));
        ensure(!holds, Code::OutcomeUnknown)
    }
}

/// The branch of a new pull request of the logical change: named after it and a number, the count of its finished pull
/// requests or the first after that whose branch is free. A branch an earlier pull request of the logical change is on,
/// Milo's or one left to a person, is not, nor is one of a publication settled as not applied while the provider lists any
/// pull request there, whoever opened it.
async fn new_branch(
    ctx: &Ctx,
    repository: &Repository<'_>,
    logical_key: &str,
    history: &History,
) -> Result<String> {
    let mut number = history.pulls.iter().filter(|pull| !is_open(&pull.value)).count();
    loop {
        let name = if number == 0 { logical_key.to_owned() } else { format!("{logical_key}:{number}") };
        let branch = format!("milo/{:.32}", hash_text(name));
        let may_be_used = history.unapplied_branches.contains(&branch);
        let is_free =
            !history.uses(&branch) && (!may_be_used || repository.branch_pulls(ctx, &branch).await?.is_empty());
        if is_free {
            return Ok(branch);
        }
        number += 1;
    }
}

/// What names one write of the changes: other changes, another branch or another draft state are another write.
fn fingerprint(publication: &Publication<'_>, draft: bool, branch: &str) -> String {
    let run = &publication.run.value;
    hash(obj! {
        "run" => &run.id,
        "source" => &run.source_sha,
        "changes" => publication.changes,
        "draft" => draft,
        "branch" => branch,
    })
}

/// An improvement batch is presented as its one pull request: once a person closed or merged it, no later commit of the
/// batch is sent, to it or to a new one (`conflict`).
fn assert_batch_pull_open(run: &Run, history: &History) -> Result<()> {
    let presented = improvement_of(run).and_then(|_| batch_pull(run, history.pulls.iter().map(|pull| &pull.value)));
    ensure(presented.is_none_or(is_open), Code::Conflict)
}
