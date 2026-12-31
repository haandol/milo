//! A source provider that holds one repository.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard};

use async_trait::async_trait;
use base::Result;
use connectors::source::{
    Authority, BranchPull, CiFailure, Credential, Port, ProbeResult, PublishInput, ReviewRequest, ReviewerCheck,
    Target, TierComment,
};
use cruntime::{EEncoding, RuntimeSnapshot, RuntimeSnapshotFile, RuntimeSnapshotFileKind};
use cstore::{RemotePull, SourceConnection};
use ctx::Ctx;
use domain::{Code, FACTORY_PATH, PullReviewState, fail};
use futures::future::BoxFuture;
use platform::hash_text;
use reviewtier::Tier;

/// A question to the provider that another process may act before the answer of.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Question {
    Probe,
    History,
}

/// What the provider holds, and what it was asked.
#[derive(Default)]
pub struct Repository {
    pub probe: ProbeResult,
    pub snapshots: HashMap<String, RuntimeSnapshot>,
    pub pulls: HashMap<String, RemotePull>,
    /// The parents of each commit; those of a commit it does not name cannot be answered.
    pub parents: HashMap<String, Vec<String>>,
    /// Fails every snapshot.
    pub snapshot_failure: Option<Code>,
    /// Runs once, before the question is first answered.
    pub before: Option<(Question, BoxFuture<'static, ()>)>,
    pub probes: usize,
    /// The commits whose snapshot was asked for.
    pub reads: Vec<String>,
}

#[derive(Default)]
pub struct Provider(Mutex<Repository>);

impl Provider {
    pub fn of(repository: Repository) -> Provider {
        Provider(Mutex::new(repository))
    }

    pub fn repository(&self) -> MutexGuard<'_, Repository> {
        self.0.lock().unwrap()
    }

    /// The text of `MILO.md` at the head of the default branch.
    pub fn definition(&self) -> String {
        let repository = self.repository();
        let head = &repository.snapshots[&repository.probe.branch_sha];
        let file = head.files.iter().find(|file| file.path == FACTORY_PATH).expect("a definition");
        file.content.clone().expect("a text")
    }

    /// Moves the default branch to a new commit that differs from its head in `MILO.md` alone; None removes it.
    pub fn commit(&self, sha: &str, definition: Option<&str>) {
        let mut repository = self.repository();
        let mut head = repository.snapshots[&repository.probe.branch_sha].clone();
        head.files.retain(|file| file.path != FACTORY_PATH);
        head.files.extend(definition.map(|text| RuntimeSnapshotFile {
            path: FACTORY_PATH.to_owned(),
            digest: hash_text(text),
            content: Some(text.to_owned()),
            ..RuntimeSnapshotFile::new(EEncoding::Utf8, RuntimeSnapshotFileKind::Text)
        }));
        sha.clone_into(&mut head.sha);
        repository.snapshots.insert(sha.to_owned(), head);
        sha.clone_into(&mut repository.probe.branch_sha);
    }

    async fn interrupted_before(&self, question: Question) {
        let interruption = self.repository().before.take_if(|(at, _)| *at == question);
        if let Some((_, interruption)) = interruption {
            interruption.await;
        }
    }
}

impl Repository {
    /// Whether the version is the commit or has it in its history; None when a commit on the way is unknown.
    fn contains(&self, version: &str, commit: &str) -> Option<bool> {
        let mut seen = HashSet::new();
        let mut pending = vec![version];
        let mut is_known = true;
        while let Some(current) = pending.pop() {
            if current == commit {
                return Some(true);
            }
            if seen.insert(current) {
                match self.parents.get(current) {
                    Some(parents) => pending.extend(parents.iter().map(String::as_str)),
                    None => is_known = false,
                }
            }
        }
        is_known.then_some(false)
    }
}

#[async_trait]
impl Port for Provider {
    async fn probe(&self, _: &Ctx, _: Target<'_>, _: &Credential) -> Result<ProbeResult> {
        self.interrupted_before(Question::Probe).await;
        let mut repository = self.repository();
        repository.probes += 1;
        Ok(repository.probe.clone())
    }

    async fn snapshot(&self, _: &Ctx, _: &SourceConnection, _: &Credential, sha: &str) -> Result<RuntimeSnapshot> {
        let mut repository = self.repository();
        repository.reads.push(sha.to_owned());
        if let Some(code) = repository.snapshot_failure {
            return fail(code);
        }
        Ok(repository.snapshots.get(sha).cloned().ok_or(Code::NotFound)?)
    }

    async fn pull(&self, _: &Ctx, _: Target<'_>, _: &Credential, remote_id: &str) -> Result<RemotePull> {
        Ok(self.repository().pulls.get(remote_id).cloned().ok_or(Code::NotFound)?)
    }

    async fn contains_commit(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        version: &str,
        commit: &str,
    ) -> Result<Option<bool>> {
        self.interrupted_before(Question::History).await;
        Ok(self.repository().contains(version, commit))
    }

    // Nothing here asks the others.

    async fn find_pull(&self, _: &Ctx, _: Target<'_>, _: &Credential, _: &str) -> Result<Option<RemotePull>> {
        unreachable!("a branch's pull request")
    }

    async fn branch_pulls(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &str,
    ) -> Result<Vec<BranchPull>> {
        unreachable!("a branch's pull requests")
    }

    async fn read_branch(&self, _: &Ctx, _: &SourceConnection, _: &Credential, _: &str) -> Result<Option<String>> {
        unreachable!("a branch")
    }

    async fn verify_reviewer(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &str,
    ) -> Result<ReviewerCheck> {
        unreachable!("a reviewer")
    }

    async fn publish(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &PublishInput,
        _: &dyn Authority,
    ) -> Result<RemotePull> {
        unreachable!("a publication")
    }

    async fn rerun_checks(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &RemotePull,
        _: &[String],
        _: &dyn Authority,
    ) -> Result<Vec<String>> {
        unreachable!("a rerun")
    }

    async fn ci_failures(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &RemotePull,
        _: &[String],
    ) -> Result<Vec<CiFailure>> {
        unreachable!("CI failures")
    }

    async fn set_tier_label(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &RemotePull,
        _: Option<Tier>,
        _: &dyn Authority,
    ) -> Result<()> {
        unreachable!("a label")
    }

    async fn upsert_tier_comment(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &RemotePull,
        _: Option<&str>,
        _: &str,
        _: &dyn Authority,
    ) -> Result<String> {
        unreachable!("a comment")
    }

    async fn review_state(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &RemotePull,
        _: &[String],
    ) -> Result<PullReviewState> {
        unreachable!("the reviews")
    }

    async fn request_review(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &RemotePull,
        _: &ReviewRequest,
        _: &dyn Authority,
    ) -> Result<()> {
        unreachable!("a review request")
    }

    async fn withdraw_review(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &RemotePull,
        _: &[String],
        _: &dyn Authority,
    ) -> Result<()> {
        unreachable!("a withdrawn request")
    }

    async fn tier_comment(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &RemotePull,
    ) -> Result<Option<TierComment>> {
        unreachable!("a comment")
    }

    async fn merge(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &RemotePull,
        _: &[String],
        _: &dyn Authority,
    ) -> Result<()> {
        unreachable!("a merge")
    }

    async fn cancel_merge(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &RemotePull,
        _: &dyn Authority,
    ) -> Result<()> {
        unreachable!("a cancelled merge")
    }
}
