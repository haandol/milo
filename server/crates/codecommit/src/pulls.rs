//! Pull requests as the server reads them: their diff, computed from the blobs, and what their merge needs.

use aws_sdk_codecommit::types::{
    BlobMetadata, Difference, MergeOptionTypeEnum, PullRequest, PullRequestStatusEnum, PullRequestTarget,
};
use base::Result;
use connectors::linediff::unified_patch;
use connectors::source::BranchPull;
use connectors::values::{is_binary, is_generated_path, js_number, provider_url};
use cstore::{CiCheck, CiCheckStatus, DiffFile, FileKind, Nullable, RemotePull, RemotePullState};
use ctx::Ctx;
use domain::{Code, ensure, fail};

use crate::approval_rules::protected_approvals;
use crate::builds::{CommitTime, build_check};
use crate::calls::read;
use crate::session::{MAX_FILE_BYTES, MAX_PAGES, Session, branch_name, commit_id, is_commit_id, relative_path};

/// What stands before the title of a pull request that is a draft, for CodeCommit has none.
pub const DRAFT_PREFIX: &str = "Draft: ";

/// The first target of a pull request. CodeCommit gives it exactly one.
pub fn first_target(pull: &PullRequest) -> Option<&PullRequestTarget> {
    pull.pull_request_targets().first()
}

/// The commit a pull request's diff starts at.
pub fn merge_base(target: &PullRequestTarget) -> Result<&str> {
    commit_id(target.merge_base().or(target.destination_commit()))
}

fn is_regular(blob: Option<&BlobMetadata>) -> bool {
    blob.and_then(BlobMetadata::mode).is_none_or(|mode| matches!(mode, "100644" | "100755"))
}

impl Session<'_> {
    /// Whether the target is of the connection's repository.
    pub fn is_own(&self, target: &PullRequestTarget) -> bool {
        target.repository_name() == Some(self.repository())
    }

    /// Reads a pull request with its diff, its approval state and the registered CI of its head.
    pub async fn read_pull(&self, ctx: &Ctx, id: &str) -> Result<RemotePull> {
        let pull = self.pull_request(ctx, id).await?.ok_or(Code::NotFound)?;
        ensure(pull.pull_request_id() == Some(id), Code::NotFound)?;
        let [target] = pull.pull_request_targets() else { return fail(Code::NotFound) };
        ensure(self.is_own(target), Code::NotFound)?;
        let head_sha = commit_id(target.source_commit())?;
        let base_branch = branch_name(target.destination_reference())?;
        let base_sha = self.branch_head(ctx, base_branch).await?.ok_or(Code::ProviderUnavailable)?;

        let mut files = Vec::new();
        let mut complete = true;
        for difference in self.differences(ctx, merge_base(target)?, head_sha).await? {
            let (file, whole) = self.diff_file(ctx, &difference).await?;
            files.push(file);
            complete &= whole;
        }

        let merge = target.merge_metadata().filter(|merge| merge.is_merged);
        let state = if merge.is_some() {
            RemotePullState::Merged
        } else if pull.pull_request_status() == Some(&PullRequestStatusEnum::Closed) {
            RemotePullState::Closed
        } else {
            RemotePullState::Open
        };
        let merging = match state {
            RemotePullState::Open => self.merging(ctx, &pull, id, head_sha, &base_sha).await,
            _ => Merging::default(),
        };
        let checked_base = merging.up_to_date.is_some_and(|up_to_date| up_to_date).then_some(&*base_sha);
        let checks = self.checks(ctx, state, head_sha, checked_base).await;

        let url = self.console_url(id)?;
        let title = pull.title().unwrap_or_default();
        Ok(RemotePull {
            remote_id: id.into(),
            url,
            branch: branch_name(target.source_reference())?.into(),
            base_branch: base_branch.into(),
            head_sha: head_sha.into(),
            base_sha,
            title: title.into(),
            draft: title.starts_with(DRAFT_PREFIX),
            files,
            complete,
            checks,
            required_approvals: Nullable::or_null(protected_approvals(pull.approval_rules())),
            merge_commit_sha: merge
                .and_then(|merge| merge.merge_commit_id())
                .filter(|id| is_commit_id(id))
                .map(str::to_owned),
            approvals_satisfied: merging.approved,
            // Approval rules, those of templates included, are the only merge protection CodeCommit has.
            protection_satisfied: merging.approved,
            conflict: merging.conflict,
            up_to_date: Nullable::or_null(merging.up_to_date),
            ..RemotePull::new(state)
        })
    }

    /// What decides on the merge of an open pull request. What cannot be observed stays unknown and never satisfies a
    /// condition of a merge.
    async fn merging(&self, ctx: &Ctx, pull: &PullRequest, id: &str, head: &str, base: &str) -> Merging {
        let evaluation = self.evaluation(ctx, id, pull).await.ok().flatten();
        let mergeable = async |option| {
            let call = self.merge_conflicts(head, base, option);
            read(ctx, || call.clone().send()).await.ok().map(|answer| answer.mergeable)
        };
        Merging {
            // Rules that were overridden are no approval: Milo never merges on someone else's override.
            approved: evaluation.map(|evaluation| evaluation.approved && !evaluation.overridden),
            conflict: mergeable(MergeOptionTypeEnum::SquashMerge).await.map(|mergeable| !mergeable),
            up_to_date: mergeable(MergeOptionTypeEnum::FastForwardMerge).await,
        }
    }

    /// The registered CI of the head. `base` is the target's tip when the head contains it.
    async fn checks(&self, ctx: &Ctx, state: RemotePullState, head: &str, base: Option<&str>) -> Vec<CiCheck> {
        let builds = self.codebuild.as_ref().filter(|_| state == RemotePullState::Open);
        let committed = CommitTime::of(self, head);
        let mut checks = Vec::new();
        for project in unique(self.target.required_ci) {
            checks.push(match builds {
                Some(builds) => build_check(ctx, builds, project, head, base, &committed).await,
                None => {
                    CiCheck { name: project.into(), head_sha: head.into(), ..CiCheck::new(CiCheckStatus::Unknown) }
                }
            });
        }
        checks
    }

    /// A file of a diff, computed from its blobs, and whether it is complete.
    async fn diff_file(&self, ctx: &Ctx, difference: &Difference) -> Result<(DiffFile, bool)> {
        let (before, after) = (difference.before_blob(), difference.after_blob());
        let path = relative_path(after.or(before).and_then(BlobMetadata::path))?;
        let previous = before.zip(after).and_then(|(before, after)| renamed_from(before, after));
        let previous_path = previous.map(|path| relative_path(Some(path))).transpose()?;
        let file =
            |kind| DiffFile { path: path.clone(), previous_path: previous_path.clone(), ..DiffFile::new(kind) };
        if previous_path.is_some() {
            return Ok((file(FileKind::Renamed), true));
        }
        if !is_regular(before) || !is_regular(after) {
            return Ok((file(FileKind::Unknown), true));
        }
        let old = self.version_of(ctx, before).await?;
        let new = self.version_of(ctx, after).await?;
        if old.len().max(new.len()) > MAX_FILE_BYTES {
            return Ok((file(FileKind::Unknown), false));
        }
        let (Some(old), Some(new)) = (as_text(&old), as_text(&new)) else {
            return Ok((file(FileKind::Binary), true));
        };
        let Some(patch) = unified_patch(old, new) else { return Ok((file(FileKind::Unknown), false)) };
        let kind = if is_generated_path(&path) { FileKind::Generated } else { FileKind::Text };
        let diff = DiffFile {
            additions: patch.additions as f64,
            deletions: patch.deletions as f64,
            patch: Some(patch.patch),
            ..file(kind)
        };
        Ok((diff, true))
    }

    /// The content of one side of a difference, which is empty when the file is not there.
    async fn version_of(&self, ctx: &Ctx, blob: Option<&BlobMetadata>) -> Result<Vec<u8>> {
        match blob {
            Some(blob) => Ok(self.blob(ctx, blob.blob_id()).await?.into_inner()),
            None => Ok(Vec::new()),
        }
    }

    /// Where a person finds the pull request in the AWS console.
    fn console_url(&self, id: &str) -> Result<String> {
        let (region, repository) = (self.region, self.repository());
        let url = format!(
            "https://{region}.console.aws.amazon.com/codesuite/codecommit/repositories/{repository}/pull-requests/{id}/details?region={region}"
        );
        provider_url(&url.into())
    }

    /// The branch's newest open pull request, or else its newest closed one.
    pub async fn newest_pull(&self, ctx: &Ctx, branch: &str) -> Result<Option<String>> {
        for status in STATUSES {
            for id in self.pull_ids(ctx, status).await? {
                if self.pull_from(ctx, &id, branch).await?.is_some() {
                    return Ok(Some(id));
                }
            }
        }
        Ok(None)
    }

    /// Every pull request whose source is `branch`, open ones first and newer ones before older ones.
    pub async fn branch_pulls(&self, ctx: &Ctx, branch: &str) -> Result<Vec<BranchPull>> {
        let mut pulls = Vec::new();
        for status in STATUSES {
            for id in self.pull_ids(ctx, status).await? {
                if let Some(pull) = self.pull_from(ctx, &id, branch).await? {
                    pulls.push(BranchPull { remote_id: id, milo: self.is_milo(pull.author_arn()) });
                }
            }
        }
        Ok(pulls)
    }

    /// The pull request when its source is `branch` in this repository.
    async fn pull_from(&self, ctx: &Ctx, id: &str, branch: &str) -> Result<Option<PullRequest>> {
        let Some(pull) = self.pull_request(ctx, id).await? else { return Ok(None) };
        let target = first_target(&pull).filter(|target| self.is_own(target));
        let Some(source) = target.and_then(PullRequestTarget::source_reference) else { return Ok(None) };
        Ok((branch_name(Some(source))? == branch).then_some(pull))
    }

    /// The ids of every pull request of the status, newest first.
    async fn pull_ids(&self, ctx: &Ctx, status: PullRequestStatusEnum) -> Result<Vec<String>> {
        let call = self
            .codecommit
            .list_pull_requests()
            .repository_name(self.repository())
            .pull_request_status(status)
            .max_results(100);
        let mut ids = Vec::new();
        let mut token = None;
        for _ in 0..MAX_PAGES {
            let page = read(ctx, || call.clone().set_next_token(token.clone()).send()).await?;
            ids.extend(page.pull_request_ids.into_iter().map(|id| (js_number(&id.as_str().into()), id)));
            token = page.next_token.filter(|token| !token.is_empty());
            if token.is_none() {
                ids.sort_by(|(a, _), (b, _)| b.total_cmp(a));
                return Ok(ids.into_iter().map(|(_, id)| id).collect());
            }
        }
        fail(Code::ProviderUnavailable)
    }
}

/// In which order pull requests are looked for.
const STATUSES: [PullRequestStatusEnum; 2] = [PullRequestStatusEnum::Open, PullRequestStatusEnum::Closed];

/// What decides on the merge of a pull request; None is unknown.
#[derive(Default)]
struct Merging {
    approved: Option<bool>,
    conflict: Option<bool>,
    up_to_date: Option<bool>,
}

/// The path a file had before the change when that moved it.
fn renamed_from<'a>(before: &'a BlobMetadata, after: &BlobMetadata) -> Option<&'a str> {
    let stated = |path: &&str| !path.is_empty();
    let (old, new) = (before.path().filter(stated)?, after.path().filter(stated)?);
    (old != new).then_some(old)
}

fn as_text(content: &[u8]) -> Option<&str> {
    if is_binary(content) { None } else { std::str::from_utf8(content).ok() }
}

/// The names without their repetitions, in their order.
pub fn unique(names: &[String]) -> Vec<&str> {
    let mut unique = Vec::new();
    for name in names {
        if !unique.contains(&name.as_str()) {
            unique.push(name);
        }
    }
    unique
}
