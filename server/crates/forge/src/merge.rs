//! Merging a pull request.

use base::Result;
use connectors::source::Authority;
use cstore::{Provider, RemotePull, RemotePullState};
use domain::{Code, ensure, external_checks_passed};
use http::Method;
use jsjson::obj;

use crate::api::Api;

impl Api<'_> {
    /// Squash-merges the checked head on GitHub, or puts the merge request on its merge train on GitLab, once everything
    /// that was observed still holds.
    ///
    /// A `conflict` is another repository, target branch, target tip or head, a protection or approvals that are not
    /// satisfied, fewer required approvals than `pull` states, a merge conflict, and a pull request that is not open, is a
    /// draft or is queued already. A required external check that has not passed for exactly this head and target is
    /// `not_ready`.
    pub async fn merge(&self, pull: &RemotePull, required_ci: &[String], authority: &dyn Authority) -> Result<()> {
        ensure(pull.base_branch == self.connection.branch, Code::Conflict)?;
        let probe = self.probe().await?;
        ensure(probe.repository_id == self.connection.repository_id, Code::Conflict)?;
        let current = self.pull(&pull.remote_id).await?;
        let is_the_checked_one = probe.branch_sha == pull.base_sha
            && current.head_sha == pull.head_sha
            && current.base_sha == pull.base_sha
            && current.base_branch == pull.base_branch;
        let is_mergeable = probe.capabilities.merge == Some(true)
            && current.protection_satisfied == Some(true)
            && current.approvals_satisfied == Some(true)
            && current.conflict != Some(true)
            && current.state == RemotePullState::Open
            && !current.merge_queued
            && !current.draft;
        ensure(is_the_checked_one && is_mergeable, Code::Conflict)?;
        // The protection must still require the approvals the merge was decided on.
        if let Some(decided) = pull.required_approvals.get() {
            let now = current.required_approvals.get();
            ensure(now.is_some_and(|now| now >= decided), Code::Conflict)?;
        }
        ensure(external_checks_passed(required_ci, &current), Code::NotReady)?;

        authority.check(self.ctx).await?;
        let (repository, id) = (self.repository(), &pull.remote_id);
        let (method, path, body) = if self.is_github() {
            let body = obj! { "sha" => &pull.head_sha, "merge_method" => "squash" };
            (Method::PUT, format!("{repository}/pulls/{id}/merge"), body)
        } else {
            let body = obj! { "sha" => &pull.head_sha, "auto_merge" => true };
            (Method::POST, format!("{repository}/merge_trains/merge_requests/{id}"), body)
        };
        self.write(method, &path, Some(body), authority).await?;
        Ok(())
    }

    /// Takes a queued GitLab merge request off its automatic merge; GitHub has nothing to cancel.
    pub async fn cancel_merge(&self, pull: &RemotePull, authority: &dyn Authority) -> Result<()> {
        if self.connection.provider != Provider::Gitlab || !pull.merge_queued {
            return Ok(());
        }
        let request = format!("{}/merge_requests/{}", self.repository(), pull.remote_id);
        authority.check(self.ctx).await?;
        let path = format!("{request}/cancel_merge_when_pipeline_succeeds");
        self.write(Method::POST, &path, None, authority).await?;
        Ok(())
    }
}
