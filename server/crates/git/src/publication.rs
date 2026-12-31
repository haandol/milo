//! A candidate as a commit on its branch.

use base::Result;
use connectors::source::{Authority, PublishInput, check_path};
use connectors::values::content_bytes;
use cstore::FileChange;
use domain::{Code, ensure};

use crate::session::Session;

impl Session<'_> {
    /// Commits the candidate and pushes it (see [`Repository::publish`](crate::Repository::publish)).
    pub async fn publish(&mut self, input: &PublishInput, authority: &dyn Authority) -> Result<String> {
        let base = input.base_sha.as_str();
        let existing = self.head(&input.branch).await?;
        ensure(existing == input.expected_head, Code::Conflict)?;
        // Commits reachable from the tested base but not from the branch mean the base moved since then.
        let behind = match &existing {
            Some(head) => self.behind(base, head).await?,
            None => false,
        };
        let parent = existing.as_deref().unwrap_or(base);
        let tree = self.candidate_tree(base, &input.changes).await?;
        if !behind && tree == self.text(&["rev-parse", &format!("{parent}^{{tree}}")]).await? {
            return Ok(existing.ok_or(Code::NotReady)?);
        }

        let mut parents = vec!["-p", parent];
        if behind {
            parents.extend(["-p", base]);
        }
        let commit = self.commit(&tree, &parents, &format!("Milo task {}", input.task_id)).await?;
        let branch = format!("refs/heads/{}", input.branch);
        let old = existing.unwrap_or_else(|| "0".repeat(40));
        self.text(&["update-ref", &branch, &commit, &old]).await?;
        authority.check(self.ctx).await?;
        let pushed = self.remote(&["push", "origin", &format!("{commit}:{branch}")]).await;
        pushed.map_err(|_| Code::OutcomeUnknown)?;
        Ok(commit)
    }

    /// The commit the branch was fetched at; None when the remote has no such branch.
    async fn head(&self, branch: &str) -> Result<Option<String>> {
        let refs = self.text(&["for-each-ref", "--format=%(refname) %(objectname)"]).await?;
        let branch = format!("refs/heads/{branch}");
        let head = refs.split('\n').filter_map(|line| line.split_once(' ')).find(|(name, _)| *name == branch);
        Ok(head.map(|(_, commit)| commit.into()))
    }

    /// The tree of `base` with the changes. They describe that tree and are no patch over what the branch held before.
    async fn candidate_tree(&self, base: &str, changes: &[FileChange]) -> Result<String> {
        self.text(&["read-tree", base]).await?;
        // Deletions go first: a path is free for a file only once the files below it are gone, and the other way round.
        let (deleted, written): (Vec<_>, Vec<_>) = changes.iter().partition(|change| change.content.is_none());
        for change in deleted.into_iter().chain(written) {
            check_path(&change.path)?;
            ensure(!change.path.starts_with(".git/"), Code::InvalidInput)?;
            self.stage(base, change).await?;
        }
        self.text(&["write-tree"]).await
    }

    async fn stage(&self, base: &str, change: &FileChange) -> Result<()> {
        let path = change.path.as_str();
        let Some(content) = content_bytes(change) else {
            // Mode 0 takes a path out of the index. `--force-remove` does too, but only in a work tree, which this
            // repository has none of.
            let entry = format!("0 {}\t{path}\0", "0".repeat(base.len()));
            self.local(&["update-index", "-z", "--index-info"], entry.as_bytes()).await?;
            return Ok(());
        };
        let object = self.local(&["hash-object", "-w", "--stdin"], &content).await?;
        let object = String::from_utf8_lossy(&object);
        let executable = match change.executable {
            Some(executable) => executable,
            // A change that does not state the mode keeps the base's.
            None => self.text(&["ls-tree", base, "--", path]).await?.starts_with("100755"),
        };
        let mode = if executable { "100755" } else { "100644" };
        self.text(&["update-index", "--add", "--cacheinfo", mode, object.trim(), path]).await?;
        Ok(())
    }

    async fn commit(&self, tree: &str, parents: &[&str], message: &str) -> Result<String> {
        self.text(&["config", "user.name", "Milo"]).await?;
        self.text(&["config", "user.email", "milo@localhost"]).await?;
        self.text(&[&["commit-tree", tree], parents, &["-m", message]].concat()).await
    }
}
