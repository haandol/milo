use std::sync::LazyLock;

use base::Result;
use connectors::values::{
    WrongShape, child, item_child, item_member, js_number, provider_url, string, text, texts,
};
use cstore::{CiCheck, CiCheckStatus, DiffFile, FileKind, RemotePull, RemotePullState};
use domain::Code;
use js::ascii_pattern;
use jsjson::{JsStr, Value};
use regex::Regex;

use crate::api::{Api, word, written};

impl Api<'_> {
    pub(super) async fn gitlab_pull(&self, id: &str) -> Result<RemotePull> {
        let repository = self.repository();
        let path = format!("{repository}/merge_requests/{id}");
        let request = self.read(&path).await?.ok_or(Code::NotFound)?;
        let base_branch = string(request.member("target_branch"))?;
        let branch = self.read(&self.branch_path(base_branch)?).await?.ok_or(Code::ProviderUnavailable)?;
        let head_sha = text(request.member("sha"))?;
        let base_sha = self.tip(&branch)?;
        let diffs = self.pages(&format!("{path}/diffs")).await?;

        let pipeline = child(&request, "head_pipeline")?;
        let pipeline_id = pipeline.member("id");
        let jobs = if pipeline_id.truthy() {
            self.pages(&format!("{repository}/pipelines/{}/jobs", written(pipeline_id))).await?
        } else {
            Vec::new()
        };
        // The pipeline of a merged result runs on a commit GitLab made of the head and the target. Only that one attests
        // the head on the current target.
        let pipeline_sha = pipeline.string("sha");
        let is_integrated = match pipeline_sha {
            Some(sha) => self.has_parents(sha, [&head_sha, &base_sha]).await?,
            None => false,
        };
        let approval = self.find_readable(&format!("{path}/approvals")).await?;
        let train = self.find_readable(&format!("{repository}/merge_trains/merge_requests/{id}")).await?;

        let files = diffs.iter().map(diff_file).collect::<Result<Vec<_>, _>>()?;
        let are_diffs_whole = !diffs.iter().any(is_cut);
        let url = provider_url(request.member("web_url"))?;
        let branch = text(request.member("source_branch"))?;
        let title = text(request.member("title"))?;
        let labels = request.member("labels");
        let labels = if labels.is_nullish() { Vec::new() } else { texts(labels)? };
        let attested =
            pipeline_sha.filter(|_| is_integrated).map(|pipeline| Attested { pipeline, base: &base_sha });
        let checks = jobs.iter().map(|job| check(job, &head_sha, attested.as_ref()));

        let is_on = |setting: &str| request.bool(setting) == Some(true);
        let is_on_train = train
            .is_some_and(|train| matches!(word(train.member("status")), "idle" | "fresh" | "stale" | "merging"));
        Ok(RemotePull {
            remote_id: id.into(),
            url,
            branch,
            base_branch: base_branch.well_formed().into_owned(),
            draft: is_on("draft") || title.starts_with("Draft:"),
            title,
            files,
            // A count that ends in `+` is one GitLab stopped counting at.
            complete: are_diffs_whole && !written(request.member("changes_count")).ends_with('+'),
            labels,
            checks: checks.collect::<Result<_, _>>()?,
            approvals_satisfied: approval.map(|approval| js_number(approval.member("approvals_left")) == 0.0),
            protection_satisfied: Some(
                word(request.member("detailed_merge_status")) == "mergeable" && is_integrated,
            ),
            conflict: Some(is_on("has_conflicts")),
            merge_queued: is_on("auto_merge_enabled") || is_on("merge_when_pipeline_succeeds") || is_on_train,
            head_sha,
            base_sha,
            ..RemotePull::new(match word(request.member("state")) {
                "merged" => RemotePullState::Merged,
                "closed" => RemotePullState::Closed,
                _ => RemotePullState::Open,
            })
        })
    }

    /// Whether the commit has both others as its parents.
    async fn has_parents(&self, commit: &JsStr, parents: [&String; 2]) -> Result<bool> {
        let commit = self.read(&format!("{}/repository/commits/{commit}", self.repository())).await?;
        let commit = commit.unwrap_or_default();
        let found = commit.array("parent_ids").unwrap_or_default();
        Ok(parents.iter().all(|parent| found.iter().any(|id| id.as_js().is_some_and(|id| id == parent.as_str()))))
    }
}

/// What a pipeline that ran on the integrated commit attests.
struct Attested<'a> {
    pipeline: &'a JsStr,
    base: &'a String,
}

fn check(job: &Value, head: &str, attested: Option<&Attested<'_>>) -> Result<CiCheck, WrongShape> {
    let name = text(item_member(job, "name")?)?;
    let status = match word(job.member("status")) {
        "success" => CiCheckStatus::Passed,
        "failed" | "canceled" => CiCheckStatus::Failed,
        _ => CiCheckStatus::Pending,
    };
    let trusted = match attested {
        Some(attested) => item_child(job, "commit")?.string("id") == Some(attested.pipeline),
        None => false,
    };
    Ok(CiCheck {
        name,
        head_sha: head.into(),
        base_sha: attested.map(|attested| attested.base.clone()),
        trusted,
        enforced: job.member("allow_failure").as_bool() == Some(false),
        ..CiCheck::new(status)
    })
}

/// Whether GitLab left out some of a file's diff.
fn is_cut(diff: &Value) -> bool {
    diff.member("too_large").truthy() || diff.member("collapsed").truthy()
}

fn diff_file(diff: &Value) -> Result<DiffFile, WrongShape> {
    let patch = text(item_member(diff, "diff")?).ok();
    let lines = LineCount::of(patch.as_deref().unwrap_or_default());
    let is_renamed = diff.member("renamed_file").truthy();
    let kind = if is_renamed {
        FileKind::Renamed
    } else if diff.member("generated_file").truthy() {
        FileKind::Generated
    } else if !lines.ends_in_hunk || is_cut(diff) {
        FileKind::Unknown
    } else {
        FileKind::Text
    };
    Ok(DiffFile {
        path: text(diff.member("new_path"))?,
        previous_path: if is_renamed { Some(text(diff.member("old_path"))?) } else { None },
        additions: lines.additions as f64,
        deletions: lines.deletions as f64,
        patch,
        ..DiffFile::new(kind)
    })
}

/// The lines a patch adds and removes. GitLab does not count them.
#[derive(Default)]
struct LineCount {
    additions: usize,
    deletions: usize,
    /// Whether the patch has a hunk that its last line belongs to; without one it is no diff that can be read.
    ends_in_hunk: bool,
}

impl LineCount {
    fn of(patch: &str) -> LineCount {
        static HUNK: LazyLock<Regex> = LazyLock::new(|| ascii_pattern(r"^@@ -\d+(?:,\d+)? \+\d+(?:,\d+)? @@"));
        let mut lines = LineCount::default();
        for line in patch.split('\n') {
            if HUNK.is_match(line) {
                lines.ends_in_hunk = true;
            } else if line.starts_with("diff --git ") {
                lines.ends_in_hunk = false;
            } else if lines.ends_in_hunk && line.starts_with('+') {
                lines.additions += 1;
            } else if lines.ends_in_hunk && line.starts_with('-') {
                lines.deletions += 1;
            }
        }
        lines
    }
}
