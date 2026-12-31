//! GitHub's check runs: how Milo reads one, what a failed one says, and running it again.

use std::sync::LazyLock;

use base::Result;
use connectors::providerhttp::Options;
use connectors::source::{Authority, CiFailure};
use connectors::values::{child, object, objects, text};
use cstore::{CiCheckStatus, RemotePull};
use domain::{Code, ensure};
use http::Method;
use indexmap::IndexMap;
use js::ascii_pattern;
use jsjson::{Object, Value, format_number};
use regex::Regex;

use crate::api::{Api, word, written};

/// The most annotations of one check run that are read.
const MAX_ANNOTATIONS: usize = 20;

/// How Milo reads a GitHub check run: pending until it completed, then passed or failed as branch protection judges its
/// conclusion. The values are those of its `status` and `conclusion` as GitHub answers them.
pub fn check_run_status(status: &Value, conclusion: &Value) -> CiCheckStatus {
    if word(status) != "completed" {
        CiCheckStatus::Pending
    } else if is_passing(word(conclusion)) {
        CiCheckStatus::Passed
    } else {
        CiCheckStatus::Failed
    }
}

/// Whether branch protection takes a required check with this conclusion as satisfied: one that succeeded, was skipped by
/// its condition or ended neutral. Every other conclusion fails it (failure, cancelled, timed_out, action_required, stale,
/// startup_failure, and any GitHub adds).
fn is_passing(conclusion: &str) -> bool {
    matches!(conclusion, "success" | "skipped" | "neutral")
}

impl Api<'_> {
    /// Runs the failed jobs of the GitHub Actions runs behind the named failed check runs of the head again, with the
    /// authority checked before each, and answers the checks' names. Milo cannot run another app's checks again and leaves
    /// them alone.
    pub async fn rerun_checks(
        &self,
        pull: &RemotePull,
        names: &[String],
        authority: &dyn Authority,
    ) -> Result<Vec<String>> {
        static ACTIONS_RUN: LazyLock<Regex> = LazyLock::new(|| ascii_pattern(r"/actions/runs/(\d+)(?:/|$)"));

        ensure(self.is_github() && is_sha1(&pull.head_sha), Code::NotReady)?;
        // Several jobs can be of one workflow run, which is run again once.
        let mut runs = IndexMap::new();
        for (name, check) in self.failed_check_runs(pull, names).await? {
            if word(child(&check, "app")?.member("slug")) == "github-actions"
                && let Some(found) = ACTIONS_RUN.captures(&written(check.member("details_url")))
            {
                runs.insert(found[1].to_owned(), name);
            }
        }
        for run in runs.keys() {
            let path = format!("{}/actions/runs/{run}/rerun-failed-jobs", self.repository());
            authority.check(self.ctx).await?;
            let body = Some(Object::new().into());
            self.request(&path, Options { method: Method::POST, body, ..Options::default() }).await?;
        }
        Ok(runs.into_values().collect())
    }

    /// What GitHub keeps of why the named check runs of the head failed: a run's title, summary and text, then its first
    /// failure annotations. It is output of the provider and the repository as it was read; nobody sees it before it is
    /// redacted and bounded.
    pub async fn ci_failures(&self, pull: &RemotePull, names: &[String]) -> Result<Vec<CiFailure>> {
        let mut failures = Vec::new();
        if !self.is_github() || !is_sha1(&pull.head_sha) {
            return Ok(failures);
        }
        for (name, check) in self.failed_check_runs(pull, names).await? {
            let output = child(&check, "output")?;
            let stated = ["title", "summary", "text"].iter().filter_map(|key| text(output.member(key)).ok());
            let mut parts: Vec<String> = stated.filter(|part| !part.is_empty()).collect();
            let has_annotations = output.number("annotations_count").is_some_and(|count| count > 0.0);
            if let Some(id) = check.number("id").filter(|_| has_annotations) {
                parts.extend(self.failure_annotations(id).await?);
            }
            failures.push(CiFailure { name, text: parts.join("\n") });
        }
        Ok(failures)
    }

    /// The failures among a check run's first annotations, each as `path:line message`.
    async fn failure_annotations(&self, check_run: f64) -> Result<Vec<String>> {
        let (repository, id) = (self.repository(), format_number(check_run));
        let path = format!("{repository}/check-runs/{id}/annotations?per_page={MAX_ANNOTATIONS}");
        let answer = self.request(&path, Options::default()).await?;
        let mut failures = Vec::new();
        for annotation in objects(&answer)?.into_iter().take(MAX_ANNOTATIONS) {
            if word(annotation.member("annotation_level")) == "failure" {
                let (path, message) = (text(annotation.member("path"))?, text(annotation.member("message"))?);
                let line = annotation.member("start_line");
                let line = if line.is_nullish() { String::new() } else { written(line) };
                failures.push(format!("{path}:{line} {message}"));
            }
        }
        Ok(failures)
    }

    /// The check runs of the head among `names` whose conclusion fails a required check, each with its name. One that has
    /// not ended has no conclusion.
    async fn failed_check_runs(&self, pull: &RemotePull, names: &[String]) -> Result<Vec<(String, Object)>> {
        let path = format!("{}/commits/{}/check-runs?per_page=100", self.repository(), pull.head_sha);
        let answer = self.request(&path, Options::default()).await?;
        let mut failed = Vec::new();
        for run in objects(object(&answer)?.member("check_runs"))? {
            let name = text(run.member("name"))?;
            let conclusion = run.member("conclusion");
            let has_failed = conclusion.truthy() && conclusion.as_js().is_some() && !is_passing(word(conclusion));
            if names.contains(&name) && has_failed {
                failed.push((name, run.clone()));
            }
        }
        Ok(failed)
    }
}

fn is_sha1(head: &str) -> bool {
    head.len() == 40 && connectors::source::is_sha(head)
}
