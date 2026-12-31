//! Branches, their history and their pull requests.

use base::Result;
use connectors::source::{BranchPull, is_sha};
use connectors::values::{item_child, item_member};
use cstore::RemotePull;
use domain::{Code, ensure};
use js::encode_uri_component;
use jsjson::Value;

use crate::api::{Api, id, word, written};

impl Api<'_> {
    pub async fn read_branch(&self, branch: &str) -> Result<Option<String>> {
        let Some(branch) = self.find(&self.branch_path(branch)?).await? else { return Ok(None) };
        let sha = self.tip(&branch)?;
        ensure(is_sha(&sha), Code::ProviderUnavailable)?;
        Ok(Some(sha))
    }

    /// Whether `commit` is `version` or in its history, from GitHub's comparison of the two: `version` is then ahead of or
    /// identical to `commit`. A commit GitHub does not know, or another comparison status, is unknown; GitLab's history is
    /// not read.
    pub async fn contains_commit(&self, version: &str, commit: &str) -> Result<Option<bool>> {
        ensure(is_sha(version) && is_sha(commit), Code::InvalidInput)?;
        if !self.is_github() {
            return Ok(None);
        }
        if version == commit {
            return Ok(Some(true));
        }
        let path = format!("{}/compare/{commit}...{version}?per_page=1", self.repository());
        let Some(comparison) = self.find(&path).await? else { return Ok(None) };
        Ok(match word(comparison.member("status")) {
            "ahead" | "identical" => Some(true),
            "behind" | "diverged" => Some(false),
            _ => None,
        })
    }

    /// The first pull request the provider lists for the branch, read in full.
    pub async fn find_pull(&self, branch: &str) -> Result<Option<RemotePull>> {
        for pull in self.pages(&self.pulls_path(branch)).await? {
            if self.is_from(&pull, branch)? {
                return Ok(Some(self.pull(&self.number(&pull)).await?));
            }
        }
        Ok(None)
    }

    /// Every pull request of the branch, open or finished, with whether the connection's own account opened it. Accounts
    /// are told apart by their id, never by their login, which its owner can give up.
    pub async fn branch_pulls(&self, branch: &str) -> Result<Vec<BranchPull>> {
        let viewer = self.viewer().await?;
        let author = if self.is_github() { "user" } else { "author" };
        let mut pulls = Vec::new();
        for pull in self.pages(&self.pulls_path(branch)).await? {
            if self.is_from(&pull, branch)? {
                let milo = id(item_child(&pull, author)?.member("id")).is_some_and(|author| author == viewer);
                pulls.push(BranchPull { remote_id: self.number(&pull), milo });
            }
        }
        Ok(pulls)
    }

    /// The path that lists the pull requests whose source is the branch, open or finished.
    fn pulls_path(&self, branch: &str) -> String {
        let repository = self.repository();
        if self.is_github() {
            let owner = self.connection.repository.split('/').next().unwrap_or_default();
            format!("{repository}/pulls?state=all&head={}", encode_uri_component(&format!("{owner}:{branch}")))
        } else {
            format!("{repository}/merge_requests?scope=all&source_branch={}", encode_uri_component(branch))
        }
    }

    /// Whether a listed pull request's source is the branch, which the provider's own filter is not trusted to say.
    fn is_from(&self, pull: &Value, branch: &str) -> Result<bool> {
        let source = if self.is_github() {
            item_child(pull, "head")?.member("ref")
        } else {
            item_member(pull, "source_branch")?
        };
        Ok(source.as_js().is_some_and(|source| source == branch))
    }

    /// The number of a pull request the provider answered, by which it is read and written.
    pub fn number(&self, pull: &Value) -> String {
        written(pull.member(if self.is_github() { "number" } else { "iid" }))
    }
}
