//! How a pull request ends: by Milo's fast-forward merge, or closed without one.

use aws_sdk_codecommit::types::{MergeOptionTypeEnum, PullRequestStatusEnum};
use base::Result;
use connectors::source::Authority;
use cstore::{RemotePull, RemotePullState};
use ctx::Ctx;
use domain::{Code, ensure, external_checks_passed, fail};

use crate::calls::{find, write};
use crate::pulls::first_target;
use crate::session::{Session, branch_name};

impl Session<'_> {
    /// Whether `commit` is in the history of `version`: exactly then CodeCommit can fast-forward from one to the other. None
    /// when the repository does not know one of them.
    pub async fn contains_commit(&self, ctx: &Ctx, version: &str, commit: &str) -> Result<Option<bool>> {
        let call = self.merge_conflicts(version, commit, MergeOptionTypeEnum::FastForwardMerge);
        let answer = find(ctx, &["CommitDoesNotExistException"], || call.clone().send()).await?;
        Ok(answer.map(|answer| answer.mergeable))
    }

    /// Fast-forwards the target to exactly the checked head once every condition is observed to hold. The provider refuses
    /// it when either branch moved meanwhile.
    pub async fn merge(&self, ctx: &Ctx, pull: &RemotePull, authority: &dyn Authority) -> Result<()> {
        let probe = self.probe(ctx).await?;
        ensure(probe.repository_id == self.target.connection.repository_id, Code::Conflict)?;
        let current = self.read_pull(ctx, &pull.remote_id).await?;
        let as_checked = probe.branch_sha == pull.base_sha
            && current.head_sha == pull.head_sha
            && current.base_sha == pull.base_sha
            && current.base_branch == pull.base_branch;
        let mergeable = current.state == RemotePullState::Open
            && current.conflict == Some(false)
            && current.up_to_date.get() == Some(&true)
            && !current.draft;
        ensure(as_checked && mergeable, Code::Conflict)?;
        let permitted = probe.capabilities.merge == Some(true)
            && current.protection_satisfied == Some(true)
            && current.approvals_satisfied == Some(true)
            && external_checks_passed(self.target.required_ci, &current);
        ensure(permitted, Code::NotReady)?;
        let call = self
            .codecommit
            .merge_pull_request_by_fast_forward()
            .pull_request_id(&pull.remote_id)
            .repository_name(self.repository())
            .source_commit_id(&pull.head_sha);
        write(ctx, authority, call.send()).await?;
        Ok(())
    }

    /// Closes the open pull request, and deletes its branch while that still points at the pull request's head. One that is
    /// closed already stays as it is, for CodeCommit reopens none, and a merged one is refused. Answers whether the branch
    /// is gone.
    pub async fn close_pull(&self, ctx: &Ctx, pull: &RemotePull, authority: &dyn Authority) -> Result<bool> {
        let current = self.pull_request(ctx, &pull.remote_id).await?.ok_or(Code::NotFound)?;
        let target = first_target(&current).filter(|target| self.is_own(target)).ok_or(Code::NotFound)?;
        if target.merge_metadata().is_some_and(|merge| merge.is_merged) {
            return fail(Code::Conflict);
        }
        if current.pull_request_status() == Some(&PullRequestStatusEnum::Open) {
            let call = self
                .codecommit
                .update_pull_request_status()
                .pull_request_id(&pull.remote_id)
                .pull_request_status(PullRequestStatusEnum::Closed);
            write(ctx, authority, call.send()).await?;
        }
        let branch = branch_name(target.source_reference())?;
        let Some(head) = self.branch_head(ctx, branch).await? else { return Ok(true) };
        if head != pull.head_sha {
            return Ok(false);
        }
        let call = self.codecommit.delete_branch().repository_name(self.repository()).branch_name(branch);
        write(ctx, authority, call.send()).await?;
        Ok(true)
    }
}
