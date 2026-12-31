//! The publication of an improvement batch as its one pull request, and what the pull requests of batches that ended hold
//! back.

use base::Result;
use cstore::{Evolution, Operation, OperationKind, Pull, RemotePullState, Role, Run, RunStatus, User};
use ctx::Ctx;
use domain::{Code, ensure};
use factory_loop_domain::{BatchState, improvement_of, state_of_batch};
use jsjson::Value;
use records::{Entry, listed, put, required, stored, unique};
use store::atomic;

use crate::delivery::Delivery;
use crate::publication::{Publication, is_open};
use crate::publication_body::improvement_body;
use crate::repository::Repository;
use crate::settlement::LastRead;
use crate::writes::stopped_write;

const IMPROVEMENT_TITLE: &str = "팩토리 개선 요청";

/// How the reason starts that a batch run waits to publish while a pull request of a publication that ended with its
/// batch, which stays a person's, is open.
pub(crate) const PERSONS_PULL_OPEN: &str = "사람의 PR로 남은 개선 묶음 PR이 열려 있어 게시를 기다립니다";
/// How it starts while an ended batch's own pull request is open.
pub(crate) const ENDED_PULL_OPEN: &str = "끝난 개선 묶음의 PR이 열려 있어 게시를 기다립니다";

impl Delivery {
    /// Publishes a decided improvement request as one pull request: its final change as one commit, a draft unless its
    /// evaluation passed with nothing only a person can judge. Answers the request's pull request; None while it has none.
    ///
    /// A commit already published is not sent again, so a restart continues where the request stopped. A request an
    /// administrator or Milo ended is published no further; the pull request it made stays as it is. The request is
    /// presented as that one pull request only: once a person closed or merged it, read right before the commit is
    /// admitted, nothing more of it is sent, to it or to any other pull request (`conflict`). A commit admitted earlier is
    /// only read back.
    pub async fn publish_improvement(
        &self,
        ctx: &Ctx,
        actor: &User,
        project_id: &str,
        run_id: &str,
    ) -> Result<Option<Entry<Pull>>> {
        let store = &*self.context.store;
        let run = required::<Run>(ctx, store, run_id).await?;
        let improvement = improvement_of(&run.value).filter(|_| run.value.project_id == project_id);
        let improvement = improvement.ok_or(Code::NotFound)?;
        ensure(matches!(run.value.status, RunStatus::Completed | RunStatus::Failed), Code::NotReady)?;
        let is_published = improvement.published == Some(true);
        if improvement.commit.is_some() && improvement.ended.is_none() && !is_published {
            return self.publish_commit(ctx, actor, &run, false).await.map(Some);
        }
        let pulls = listed::<Pull>(ctx, store, Some(project_id)).await?;
        Ok(pulls.into_iter().find(|pull| pull.value.run_id == run_id))
    }

    /// Reads back the commit of the improvement request whose answer was lost by its receipt alone, whatever its pull
    /// request shows now, open, closed or merged, and in a project that is active or not: nothing is admitted or sent.
    ///
    /// Only a receipt no invocation can still be sending is read (see [`stopped_write`]). Once the read confirms the
    /// commit, the request counts it as published, as [`publish_improvement`](Self::publish_improvement) does. Answers the
    /// pull request the read settled the commit on, or None, reading nothing, while the request has no such receipt. A
    /// read that cannot establish the outcome fails (`outcome_unknown`) and leaves the receipt as it was, for the next read
    /// or an administrator.
    pub async fn settle_improvement(
        &self,
        ctx: &Ctx,
        actor: &User,
        project_id: &str,
        run_id: &str,
    ) -> Result<Option<Entry<Pull>>> {
        self.context.project(ctx, &actor.id, project_id, Role::Viewer).await?;
        let run = required::<Run>(ctx, &*self.context.store, run_id).await?;
        let improvement = improvement_of(&run.value).filter(|_| run.value.project_id == project_id);
        let improvement = improvement.ok_or(Code::NotFound)?;
        let now = self.context.now();
        let submissions = self.submissions(ctx, project_id, run_id).await?;
        let is_stopped = submissions.iter().any(|receipt| stopped_write(&receipt.value, now));
        if !is_stopped || improvement.published == Some(true) || improvement.commit.is_none() {
            return Ok(None);
        }
        self.publish_commit(ctx, actor, &run, true).await.map(Some)
    }

    /// Publishes the commit of the batch run onto its one pull request (with `settle_only`, only reads an earlier receipt
    /// of exactly that commit back) and then counts it as published.
    async fn publish_commit(
        &self,
        ctx: &Ctx,
        actor: &User,
        run: &Entry<Run>,
        settle_only: bool,
    ) -> Result<Entry<Pull>> {
        let store = &*self.context.store;
        let improvement = improvement_of(&run.value).ok_or(Code::NotFound)?;
        let commit = run.object().member("improvement").member("commit");
        let publication = Publication {
            run,
            changes: commit.as_array().unwrap_or_default(),
            title: IMPROVEMENT_TITLE,
            body: &improvement_body(&run.value, improvement),
            draft: improvement.draft_reason.as_deref().is_some_and(|reason| !reason.is_empty()),
            logical_key: &run.value.logical_key,
            commit_label: Some(&format!("improvement {}", run.value.id)),
            settle_only,
        };
        let pull = self.publish(ctx, actor, &publication).await?;
        let transaction = atomic(store, ctx, |ctx| async move {
            let latest = required::<Run>(&ctx, store, &run.value.id).await?;
            let mut next = latest.object().clone();
            if let Some(improvement) = next.object_mut("improvement").filter(|batch| !batch.truthy("published")) {
                improvement.set("published", true);
                put::<Run>(&ctx, store, next, latest.value.revision).await?;
            }
            Ok(())
        });
        transaction.await?;
        Ok(pull)
    }

    /// Whether an improvement batch may end together with its publication, whose outcome reads could not establish.
    ///
    /// No invocation can still be sending it, and the read right before the end shows either that a person rewrote the pull
    /// request it made, or that the publication's tree shows (on its pull request, or on a person's that replaced Milo's
    /// closed one on its branch) in a commit no read can single out, or that the provider's listing limit keeps the read
    /// from its commit. Neither can be matched to the batch's improvement points, so the publication ends with the batch
    /// instead of being settled. A read that fails fails, so the end is refused and nothing changes.
    pub async fn ends_with_batch(&self, ctx: &Ctx, receipt: &Operation) -> Result<bool> {
        let is_publication = receipt.kind == OperationKind::Publish && receipt.intent.is_value();
        let is_stopped = stopped_write(receipt, self.context.now());
        if !is_publication || self.is_publishing(&receipt.target_id) || !is_stopped {
            return Ok(false);
        }
        Ok(matches!(self.last_read(ctx, receipt).await?, LastRead::Rewritten(_) | LastRead::Unidentified(_)))
    }

    /// Holds a new write of the run while a pull request of an improvement batch that ended stays open: the pull request on
    /// the branch of a publication of the same logical change that ended with its batch (`left_branches`), which stays the
    /// person's, or Milo's own draft of a batch that ended (`ended_pulls`), which no later run writes to. So the logical
    /// change never gets a second open improvement pull request beside it.
    ///
    /// The run then shows why it waits, and the write is refused (`not_ready`). Once the provider shows each of them closed
    /// or merged (a recorded one is refreshed so), the write goes on, on a branch of its own, and the reason is cleared.
    pub(crate) async fn await_ended_pulls(
        &self,
        ctx: &Ctx,
        actor: &User,
        repository: &Repository<'_>,
        run_id: &str,
        left_branches: &[String],
        ended_pulls: &[Entry<Pull>],
    ) -> Result<()> {
        let waiting = self.open_ended_pull(ctx, actor, repository, left_branches, ended_pulls).await?;
        let reason = waiting.map(|waiting| format!("{waiting}. 그 PR이 닫히거나 병합되면 게시합니다."));
        let reason = reason.as_deref();
        let store = &*self.context.store;
        let current = required::<Run>(ctx, store, run_id).await?.value;
        let is_wait =
            |shown: &&str| [PERSONS_PULL_OPEN, ENDED_PULL_OPEN].iter().any(|start| shown.starts_with(start));
        if current.reason.as_deref().filter(is_wait) != reason {
            let transaction = atomic(store, ctx, |ctx| async move {
                let latest = required::<Run>(&ctx, store, run_id).await?;
                let next = latest.object().clone();
                let next = next.with("reason", Value::or_null(reason)).with("updatedAt", self.context.now());
                put::<Run>(&ctx, store, next, latest.value.revision).await
            });
            transaction.await?;
        }
        ensure(reason.is_none(), Code::NotReady)
    }

    /// Which pull request of an ended batch is still open, as the start of the reason a write waits for it.
    async fn open_ended_pull(
        &self,
        ctx: &Ctx,
        actor: &User,
        repository: &Repository<'_>,
        left_branches: &[String],
        ended_pulls: &[Entry<Pull>],
    ) -> Result<Option<String>> {
        for pull in ended_pulls {
            let current = self.refresh(ctx, actor, &repository.project.id, &pull.value.id).await?;
            if is_open(&current.value) {
                return Ok(Some(format!("{ENDED_PULL_OPEN}: {}", current.value.remote.url)));
            }
        }
        for branch in unique(left_branches.iter().cloned()) {
            let shown = repository.find_pull(ctx, &branch).await?;
            if let Some(remote) = shown.filter(|remote| remote.state == RemotePullState::Open) {
                return Ok(Some(format!("{PERSONS_PULL_OPEN}: {}", remote.url)));
            }
        }
        Ok(None)
    }

    /// The open pull requests of the logical change (`pulls`) that belong to an improvement batch that ended (an
    /// administrator or Milo ended it, or its bundle was rejected), other than the one the run continues as the redo of its
    /// own batch. Milo writes to none of them again. Only an improvement batch's write has any.
    pub(crate) async fn ended_batch_pulls(
        &self,
        ctx: &Ctx,
        project_id: &str,
        pulls: &[Entry<Pull>],
        run: &Run,
    ) -> Result<Vec<Entry<Pull>>> {
        if improvement_of(run).is_none() {
            return Ok(Vec::new());
        }
        let is_foreign = |pull: &Pull| pull.run_id != run.id && Some(&pull.run_id) != run.predecessor_id.as_ref();
        let open: Vec<_> = pulls.iter().filter(|pull| is_open(&pull.value) && is_foreign(&pull.value)).collect();
        if open.is_empty() {
            return Ok(Vec::new());
        }
        let store = &*self.context.store;
        let bundles = listed::<Evolution>(ctx, store, Some(project_id)).await?;
        let mut ended = Vec::new();
        for pull in open {
            let owner = stored::<Run>(ctx, store, &pull.value.run_id).await?;
            let has_ended = owner.is_some_and(|Entry { value: owner, .. }| {
                let pulls = pulls.iter().map(|pull| &pull.value);
                let bundles = bundles.iter().map(|bundle| &bundle.value);
                improvement_of(&owner).is_some() && state_of_batch(&owner, pulls, bundles) == BatchState::Ended
            });
            if has_ended {
                ended.push(pull.clone());
            }
        }
        Ok(ended)
    }
}
