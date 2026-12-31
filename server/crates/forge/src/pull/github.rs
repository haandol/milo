use base::Result;
use connectors::source::is_sha;
use connectors::values::{WrongShape, child, is_generated_path, js_number, number, provider_url, string, text};
use cstore::{CiCheck, DiffFile, FileKind, RemotePull, RemotePullState};
use domain::{Code, PullReview, ReviewStatus};
use js::strict_equal;
use jsjson::{Object, Value};
use schemaset::Nullable;

use crate::api::{Api, count, id as provider_id, listed, listed_if_any, word};
use crate::checks::check_run_status;
use crate::comments::human_comments;
use crate::reviews::latest_reviews;

impl Api<'_> {
    pub(super) async fn github_pull(&self, id: &str) -> Result<RemotePull> {
        let repository = self.repository();
        let path = format!("{repository}/pulls/{id}");
        let pull = self.read(&path).await?.ok_or(Code::NotFound)?;
        let (head, target) = (child(&pull, "head")?, child(&pull, "base")?);
        let head_sha = text(head.member("sha"))?;
        let base_branch = string(target.member("ref"))?;

        // The pull request names the target it was opened on; the branch has the one it would be merged into now.
        let branch_path = self.branch_path(base_branch)?;
        let branch = self.read(&branch_path).await?.ok_or(Code::ProviderUnavailable)?;
        let base_sha = self.tip(&branch)?;
        let files = self.pages(&format!("{path}/files")).await?;

        let runs_path = format!("{repository}/commits/{head_sha}/check-runs?per_page=100");
        let run_list = self.read(&runs_path).await?.unwrap_or_default();
        let runs = listed(run_list.member("check_runs"))?;
        let has_every_run = count(run_list.member("total_count")) <= runs.len() as f64;

        // Without a protection that can be read, nothing of it is known, and nothing is satisfied.
        let protection = self.find_readable(&format!("{branch_path}/protection")).await?;
        let is_protected = protection.is_some();
        let protection = protection.unwrap_or_default();
        let required_checks = RequiredChecks::of(&protection)?;
        // GitHub reports clean, or unstable when only checks its protection does not require are failing or pending. Either
        // way the protection admits the merge into the current target, so required checks that passed attest that target.
        // Every other state (behind, blocked, dirty, draft, unknown) attests nothing.
        let is_admitted = matches!(word(pull.member("mergeable_state")), "clean" | "unstable");

        let reviews = self.pages(&format!("{path}/reviews")).await?;
        let latest = latest_reviews(&reviews)?;
        let review_rule = child(&protection, "required_pull_request_reviews")?;
        let required_approvals = count(review_rule.member("required_approving_review_count"));
        let approves_head =
            |review: &&PullReview| review.state == ReviewStatus::Approved && review.sha.as_ref() == Some(&head_sha);
        let approvals = latest.iter().filter(approves_head).count();
        let are_changes_requested = latest.iter().any(|review| review.state == ReviewStatus::ChangesRequested);

        // Comments are optional feedback: a list that cannot be read stays unknown and never blocks the pull request.
        let conversation = self.pages(&format!("{repository}/issues/{id}/comments")).await.ok();
        let attested_base = is_admitted.then_some(&base_sha);
        let checks = runs.iter().map(|run| check(run, &required_checks, attested_base));
        let checks = checks.collect::<Result<Vec<_>, _>>()?;

        let is_merged = pull.truthy("merged_at");
        let is_open = word(pull.member("state")) == "open" && !is_merged;
        let up_to_date = if is_open { self.has_target_tip(&base_sha, &head_sha).await } else { None };

        let url = provider_url(pull.member("html_url"))?;
        let mergeable = pull.member("mergeable");
        Ok(RemotePull {
            remote_id: id.into(),
            url,
            branch: text(head.member("ref"))?,
            base_branch: base_branch.well_formed().into_owned(),
            up_to_date: Nullable::or_null(up_to_date),
            draft: pull.bool("draft") == Some(true),
            title: text(pull.member("title"))?,
            complete: files.len() as f64 == js_number(pull.member("changed_files")) && has_every_run,
            files: files.iter().map(diff_file).collect::<Result<_, _>>()?,
            labels: listed(pull.member("labels"))?
                .into_iter()
                .map(|label| text(label.member("name")))
                .collect::<Result<_, _>>()?,
            checks,
            approvals_satisfied: Some(approvals as f64 >= required_approvals && !are_changes_requested),
            protection_satisfied: Some(is_protected && is_admitted),
            merge_queued: !pull.member("auto_merge").is_nullish(),
            // An unmerged pull request names a test merge commit; only a merged one names what landed.
            merge_commit_sha: Some(word(pull.member("merge_commit_sha")))
                .filter(|sha| is_merged && is_sha(sha))
                .map(Into::into),
            required_approvals: Nullable::or_null(
                Some(required_approvals)
                    .filter(|required| is_protected && required.is_finite() && required.fract() == 0.0),
            ),
            // GitHub answers null while it does not know.
            conflict: (!mergeable.is_null()).then(|| mergeable.as_bool() != Some(true)),
            comments: conversation.map(|conversation| human_comments(&reviews, &conversation)).transpose()?,
            head_sha,
            base_sha,
            ..RemotePull::new(match word(pull.member("state")) {
                _ if is_merged => RemotePullState::Merged,
                "closed" => RemotePullState::Closed,
                _ => RemotePullState::Open,
            })
        })
    }

    /// Whether the head has the tip of its target in its history: an open pull request behind its target needs that
    /// integrated. None when the comparison cannot be read.
    async fn has_target_tip(&self, base: &str, head: &str) -> Option<bool> {
        let path = format!("{}/compare/{base}...{head}", self.repository());
        let comparison = self.find_readable(&path).await.ok()??;
        Some(comparison.number("behind_by")? == 0.0)
    }
}

/// The status checks a branch protection requires.
struct RequiredChecks<'a> {
    /// Checks by name.
    contexts: &'a [Value],
    /// Checks by name, each with the app it has to come from.
    checks: Vec<&'a Object>,
}

impl RequiredChecks<'_> {
    fn of(protection: &Object) -> Result<RequiredChecks<'_>, WrongShape> {
        let required = child(protection, "required_status_checks")?;
        Ok(RequiredChecks {
            contexts: required.array("contexts").unwrap_or_default(),
            checks: listed_if_any(required.member("checks"))?,
        })
    }
}

/// A check run of the head. It attests `base` when there is one.
fn check(run: &Object, required: &RequiredChecks<'_>, base: Option<&String>) -> Result<CiCheck, WrongShape> {
    let app = child(run, "app")?;
    let app_id = app.member("id");
    let name = string(run.member("name"))?;
    let bound = required.checks.iter().find(|check| check.string("context") == Some(name));
    let bound = bound.map(|check| check.member("app_id"));
    let is_from_bound_app = bound.is_some_and(|bound| strict_equal(bound, app_id));
    // null and -1 let every app give the check.
    let is_bound_to_no_app = bound.is_some_and(|bound| bound.is_null() || bound.as_number() == Some(-1.0));
    let is_required_by_name = required.contexts.iter().any(|context| context.as_js() == Some(name));
    let is_github_actions = word(app.member("slug")) == "github-actions";
    Ok(CiCheck {
        name: name.well_formed().into_owned(),
        head_sha: text(run.member("head_sha"))?,
        base_sha: base.cloned(),
        trusted: js_number(app_id) > 0.0 && (is_github_actions || is_from_bound_app),
        enforced: is_from_bound_app || is_bound_to_no_app || is_required_by_name,
        // A re-run is a new check run with an id of its own.
        execution: Nullable::or_absent(provider_id(run.member("id"))),
        ..CiCheck::new(check_run_status(run.member("status"), run.member("conclusion")))
    })
}

fn diff_file(file: &Value) -> Result<DiffFile, WrongShape> {
    let path = text(file.member("filename"))?;
    let patch = file.member("patch");
    let kind = if word(file.member("status")) == "renamed" {
        FileKind::Renamed
    } else if !patch.truthy() {
        FileKind::Binary
    } else if is_generated_path(&path) {
        FileKind::Generated
    } else {
        FileKind::Text
    };
    Ok(DiffFile {
        path,
        previous_path: text(file.member("previous_filename")).ok(),
        additions: number(file.member("additions"))?,
        deletions: number(file.member("deletions"))?,
        patch: text(patch).ok(),
        ..DiffFile::new(kind)
    })
}
