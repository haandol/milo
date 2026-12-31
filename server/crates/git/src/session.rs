//! One temporary repository and what was fetched into it.

use std::collections::HashSet;
use std::fs::Permissions;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use base::Result;
use ctx::Ctx;
use jsjson::{JsStr, decode_utf8};
use tempfile::TempDir;

use crate::command::{Git, Login, Refused};

/// The repository's name in the directory of its own.
const REPOSITORY: &str = "repository.git";

/// A bare repository of the server's own whose origin is a connection's remote.
pub(crate) struct Session<'a> {
    git: &'a Git,
    deepening: &'a Deepening,
    pub ctx: &'a Ctx,
    login: Login<'a>,
    root: TempDir,
    pub dir: PathBuf,
    /// Whether it holds only the history its operation fetched. A full clone holds all of it.
    pub shallow: bool,
    /// The refspecs of the shallow fetch, which are fetched again deeper when an answer needs more history.
    wants: Vec<String>,
}

/// What an operation needs of a remote.
pub(crate) enum Wanted<'a> {
    /// A commit alone: its tree and files are all a snapshot reads.
    Commit(&'a str),
    /// The branch, when it exists, and the tested base, one commit each; [`Session::behind`] fetches as much more of both
    /// histories as telling whether the base moved needs.
    Publication { branch: &'a str, base: &'a str },
}

/// How many commits of a history are fetched when one does not do: `first`, then `factor` times as many each time, and
/// all of them once that is more than `most`.
pub(crate) struct Deepening {
    pub first: usize,
    pub factor: usize,
    pub most: usize,
}

impl Default for Deepening {
    fn default() -> Deepening {
        Deepening { first: 32, factor: 8, most: 2048 }
    }
}

impl<'a> Session<'a> {
    pub fn new(git: &'a Git, deepening: &'a Deepening, ctx: &'a Ctx, login: Login<'a>) -> Result<Session<'a>> {
        // Only the server's own user may read the repository's objects.
        let private = Permissions::from_mode(0o700);
        let root = tempfile::Builder::new().prefix("milo-source-").permissions(private).tempdir()?;
        let dir = root.path().join(REPOSITORY);
        Ok(Session { git, deepening, ctx, login, root, dir, shallow: true, wants: Vec::new() })
    }

    /// Removes the repository.
    pub async fn close(self) {
        // What could not be removed is left to the system's temporary directory.
        let _ = tokio::task::spawn_blocking(|| self.root.close()).await;
    }

    /// Fetches what is wanted. A server that refuses the shallow fetch, as it does not let a commit no branch points to be
    /// fetched or serves no shallow history, gets the full clone instead, so the operation sees the same commits either
    /// way; any other failure is final after the one attempt.
    pub async fn fill(&mut self, remote: &str, wanted: Wanted<'_>) -> Result<()> {
        match self.fetch_shallow(remote, wanted).await {
            Err(error) if error.has::<Refused>() => self.clone_whole(remote).await,
            fetched => fetched,
        }
    }

    async fn fetch_shallow(&mut self, remote: &str, wanted: Wanted<'_>) -> Result<()> {
        self.git
            .run(self.ctx, self.root.path(), &["init", "--bare", "--quiet", "--", REPOSITORY], None, b"")
            .await?;
        self.text(&["config", "remote.origin.url", remote]).await?;
        self.wants = match wanted {
            Wanted::Commit(sha) => vec![format!("{sha}:refs/milo/snapshot")],
            Wanted::Publication { branch, base } => {
                let mut wants = vec![format!("{base}:refs/milo/base")];
                wants.extend(self.remote_head(branch).await?);
                wants
            }
        };
        self.fetch(Some(1)).await
    }

    /// The refspec of the remote's branch at the commit it points to now; None when it has no such branch.
    async fn remote_head(&self, branch: &str) -> Result<Option<String>> {
        let branch = format!("refs/heads/{branch}");
        let listed = trimmed(&self.remote(&["ls-remote", "origin", &branch]).await?);
        let head = listed.split('\n').filter_map(|line| line.split_once('\t')).find(|(_, name)| *name == branch);
        Ok(head.map(|(sha, _)| format!("{sha}:{branch}")))
    }

    async fn clone_whole(&mut self, remote: &str) -> Result<()> {
        tokio::fs::remove_dir_all(&self.dir).await?;
        let args = ["clone", "--bare", "--no-local", "--no-hardlinks", "--", remote, REPOSITORY];
        self.git.run(self.ctx, self.root.path(), &args, Some(&self.login), b"").await?;
        self.shallow = false;
        Ok(())
    }

    /// Fetches the wanted commits and `depth` commits of each one's history, or all of it.
    async fn fetch(&mut self, depth: Option<usize>) -> Result<()> {
        let depth = depth.map_or("--unshallow".into(), |depth| format!("--depth={depth}"));
        let mut args = vec!["fetch", "--quiet", "--no-tags", "--no-auto-maintenance", &depth, "origin"];
        args.extend(self.wants.iter().map(String::as_str));
        self.remote(&args).await?;
        Ok(())
    }

    /// Runs a command that talks to the remote.
    pub async fn remote(&self, args: &[&str]) -> Result<Vec<u8>> {
        self.git.run(self.ctx, &self.dir, args, Some(&self.login), b"").await
    }

    /// Runs a local command: it sends nothing and carries no credential.
    pub async fn local(&self, args: &[&str], input: &[u8]) -> Result<Vec<u8>> {
        self.git.run(self.ctx, &self.dir, args, None, input).await
    }

    /// The trimmed output of a local command as text.
    pub async fn text(&self, args: &[&str]) -> Result<String> {
        Ok(trimmed(&self.local(args, b"").await?))
    }

    /// Whether `base` is neither `head` nor in its history.
    ///
    /// Commits found in fetched history are real, so a base found from the head answers false at once; true needs every
    /// path from the head checked, which a shallow boundary cuts. The walk from the head may stop at any ancestor of the
    /// base other than the base, which cannot lead back to it, so only boundaries reached from the head before the base's
    /// own history leave the answer open, and both histories are fetched deeper until none is left.
    pub async fn behind(&mut self, base: &str, head: &str) -> Result<bool> {
        let mut depth = self.deepening.first;
        loop {
            let ahead = self.text(&["rev-list", "--max-count=1", base, &format!("^{head}")]).await?;
            if ahead.is_empty() || !self.shallow {
                return Ok(!ahead.is_empty());
            }
            let boundaries = self.boundaries().await?;
            let walked = self.text(&["rev-list", head, &format!("^{base}")]).await?;
            if !walked.split_whitespace().any(|commit| boundaries.contains(commit)) {
                return Ok(true);
            }
            let bounded = (depth <= self.deepening.most).then_some(depth);
            self.fetch(bounded).await?;
            self.shallow = bounded.is_some();
            depth *= self.deepening.factor;
        }
    }

    /// The commits whose parents were not fetched. A bare repository lists them in its `shallow` file, which a complete one
    /// lacks.
    async fn boundaries(&self) -> Result<HashSet<String>> {
        match tokio::fs::read_to_string(self.dir.join("shallow")).await {
            Ok(listed) => Ok(listed.split_whitespace().map(Into::into).collect()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(HashSet::new()),
            Err(error) => Err(error.into()),
        }
    }
}

fn trimmed(output: &[u8]) -> String {
    JsStr::new(&decode_utf8(output)).trim().lossy().into_owned()
}
