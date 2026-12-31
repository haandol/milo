//! The source provider of the fixture.

#[cfg(test)]
#[path = "source_tests.rs"]
mod source_tests;

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use base::Result;
use connectors::source::{
    Authority, BranchPull, CiFailure, Credential, Port, ProbeResult, PublishInput, ReviewRequest, ReviewerCheck,
    Target, TierComment,
};
use cruntime::RuntimeSnapshot;
use cstore::{
    Capabilities, CapabilitiesMergeStrategy, CiCheck, CiCheckStatus, DiffFile, FileChange, FileKind, RemotePull,
    RemotePullState, SourceConnection,
};
use ctx::Ctx;
use domain::{Code, PullCommit, PullReview, PullReviewState, ReviewStatus, ensure};
use reviewtier::{TIER_COMMENT_MARKER, Tier, is_tier_label, tier_label_name};

use crate::repository::{BASE, Files, base_files, commit, files_of, snapshot};

/// A deterministic provider: every repository exists with the same files and is at the same head until something moves
/// it, and a publication or a merge changes only what this value holds. It checks a write as the real connectors do:
/// what it depends on first, then Milo's authority, then it writes.
#[derive(Default)]
pub struct Source(Mutex<State>);

struct State {
    /// What every repository holds at its base.
    files: Files,
    /// The heads of the default branches that moved, by repository in lower case.
    branches: HashMap<String, String>,
    /// In the order they were opened.
    pulls: Vec<RemotePull>,
    snapshots: HashMap<String, RuntimeSnapshot>,
    /// The parents of each commit; a commit without them has a history the provider cannot answer.
    parents: HashMap<String, Vec<String>>,
    /// The identities of the people who made a commit; Milo's have none.
    authors: HashMap<String, String>,
    /// These three are by the pull request's id.
    reviews: HashMap<String, Vec<PullReview>>,
    requested: HashMap<String, Vec<String>>,
    comments: HashMap<String, TierComment>,
    written: Written,
    /// Whether a repository has no conditional merge.
    refuses_merges: bool,
    moves_target: bool,
}

/// What Milo wrote so far.
#[derive(Clone, Default)]
pub struct Written {
    pub publications: usize,
    pub merges: usize,
    pub last_publication: Option<PublishInput>,
}

impl Default for State {
    fn default() -> State {
        let files = base_files();
        State {
            branches: HashMap::new(),
            pulls: Vec::new(),
            snapshots: HashMap::from([(BASE.clone(), snapshot(&files, &BASE))]),
            parents: HashMap::from([(BASE.clone(), Vec::new())]),
            authors: HashMap::new(),
            reviews: HashMap::new(),
            requested: HashMap::new(),
            comments: HashMap::new(),
            written: Written::default(),
            refuses_merges: false,
            moves_target: false,
            files,
        }
    }
}

impl State {
    /// The head of the repository's default branch.
    fn head(&self, repository: &str) -> &str {
        self.branches.get(&repository.to_lowercase()).unwrap_or(&BASE)
    }

    fn move_head(&mut self, repository: &str, head: String) {
        self.branches.insert(repository.to_lowercase(), head);
    }

    fn pull(&self, id: &str) -> Option<&RemotePull> {
        self.pulls.iter().find(|pull| pull.remote_id == id)
    }

    fn pull_mut(&mut self, id: &str) -> Option<&mut RemotePull> {
        self.pulls.iter_mut().find(|pull| pull.remote_id == id)
    }

    /// The pull request while it is still at the head that `seen` has.
    fn current(&mut self, seen: &RemotePull) -> Result<&mut RemotePull> {
        let current = self.pull_mut(&seen.remote_id).filter(|pull| pull.head_sha == seen.head_sha);
        Ok(current.ok_or(Code::Conflict)?)
    }

    fn of_branch<'a>(&'a self, branch: &str) -> impl Iterator<Item = &'a RemotePull> {
        self.pulls.iter().filter(move |pull| pull.branch == branch)
    }

    fn files_at(&self, commit: &str) -> Files {
        self.snapshots.get(commit).map_or_else(|| self.files.clone(), files_of)
    }

    /// The id of the pull request a publication updates, None when it opens the branch's first one.
    fn updated_pull(&self, repository: &str, input: &PublishInput) -> Result<Option<String>> {
        ensure(input.base_sha == self.head(repository), Code::Conflict)?;
        let updated = match &input.expected_pull {
            Some(id) => {
                let expected = self.pull(id).filter(|pull| pull.branch == input.branch);
                Some(expected.ok_or(Code::Conflict)?)
            }
            None => self.of_branch(&input.branch).next(),
        };
        ensure(updated.is_none_or(|pull| pull.state == RemotePullState::Open), Code::Conflict)?;
        ensure(updated.map(|pull| &pull.head_sha) == input.expected_head.as_ref(), Code::Conflict)?;
        Ok(updated.map(|pull| pull.remote_id.clone()))
    }

    /// Puts the changes on the base as a new head and opens or updates the branch's pull request with it.
    fn publish(
        &mut self,
        connection: &SourceConnection,
        input: &PublishInput,
        updated: Option<String>,
    ) -> Result<RemotePull> {
        self.written.publications += 1;
        self.written.last_publication = Some(input.clone());
        let head = commit(&format!("{}{}", jsjson::encode(&input.changes)?, self.written.publications));
        let mut files = self.files_at(&input.base_sha);
        for change in &input.changes {
            match &change.content {
                Some(content) => files.insert(change.path.clone(), content.clone()),
                None => files.remove(&change.path),
            };
        }
        self.snapshots.insert(head.clone(), snapshot(&files, &head));
        let updated = updated.and_then(|id| self.pull(&id));
        let previous_head = updated.map(|pull| pull.head_sha.clone());
        let id = updated.map_or_else(|| (self.pulls.len() + 1).to_string(), |pull| pull.remote_id.clone());
        let pull = RemotePull {
            url: format!("https://example.test/repository/pull/{id}"),
            branch: input.branch.clone(),
            base_branch: connection.branch.clone(),
            base_sha: input.base_sha.clone(),
            title: input.title.clone(),
            draft: input.draft,
            files: input.changes.iter().map(diff_of).collect(),
            complete: true,
            labels: updated.map(|pull| pull.labels.clone()).unwrap_or_default(),
            checks: vec![CiCheck {
                name: "test".to_owned(),
                head_sha: head.clone(),
                base_sha: Some(input.base_sha.clone()),
                trusted: true,
                enforced: true,
                ..CiCheck::new(CiCheckStatus::Passed)
            }],
            approvals_satisfied: Some(true),
            protection_satisfied: Some(true),
            conflict: Some(false),
            head_sha: head.clone(),
            remote_id: id.clone(),
            ..RemotePull::new(RemotePullState::Open)
        };
        self.parents.insert(head, previous_head.into_iter().chain([input.base_sha.clone()]).collect());
        match self.pull_mut(&id) {
            Some(current) => *current = pull.clone(),
            None => self.pulls.push(pull.clone()),
        }
        Ok(pull)
    }

    /// The commits of the pull request down to the first that Milo made, the newest first.
    fn commits(&self, pull: &RemotePull, milo_heads: &[String]) -> Vec<PullCommit> {
        let mut commits = Vec::new();
        let mut next = Some(&pull.head_sha);
        while let Some(sha) = next.filter(|sha| !milo_heads.contains(sha) && **sha != *BASE) {
            let parents = self.parents.get(sha);
            commits.push(PullCommit {
                sha: sha.clone(),
                author_identity: self.authors.get(sha).cloned(),
                parents: parents.cloned(),
                ..PullCommit::default()
            });
            next = parents.and_then(|parents| parents.first());
        }
        commits
    }

    /// Whether everything a merge of the pull request as it was seen depends on holds.
    fn allows_merge(&self, repository: &str, seen: &RemotePull) -> bool {
        let holds = |pull: &RemotePull| {
            pull.head_sha == seen.head_sha
                && pull.base_sha == seen.base_sha
                && pull.protection_satisfied == Some(true)
                && pull.approvals_satisfied == Some(true)
                && pull.conflict != Some(true)
        };
        !self.refuses_merges
            && self.pull(&seen.remote_id).is_some_and(holds)
            && self.head(repository) == seen.base_sha
    }
}

fn diff_of(change: &FileChange) -> DiffFile {
    DiffFile {
        path: change.path.clone(),
        additions: if change.content.is_some() { 1.0 } else { 0.0 },
        deletions: 1.0,
        patch: Some("-old\n+new".to_owned()),
        ..DiffFile::new(FileKind::Text)
    }
}

/// What people and tests do at the provider.
impl Source {
    /// A provider whose merge moves the target branch to the merged head, as a real one's does.
    pub fn moving_targets() -> Source {
        Source(Mutex::new(State { moves_target: true, ..State::default() }))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds these files to the base of every repository, or replaces them there.
    pub fn set_base_files(&self, files: Files) {
        let mut state = self.state();
        state.files.extend(files);
        let base = snapshot(&state.files, &BASE);
        state.snapshots.insert(BASE.clone(), base);
    }

    /// Says whether the repositories have the conditional merge. Without it a merge is refused.
    pub fn allow_merges(&self, are_allowed: bool) {
        self.state().refuses_merges = !are_allowed;
    }

    pub fn written(&self) -> Written {
        self.state().written.clone()
    }

    /// The repository's file on its default branch.
    pub fn file(&self, repository: &str, path: &str) -> Option<String> {
        let state = self.state();
        state.files_at(state.head(repository)).remove(path)
    }

    /// Approves the pull request at the commit as each of these people.
    pub fn approve(&self, id: &str, commit: &str, identities: &[String]) {
        let reviews = identities.iter().map(|identity| PullReview {
            identity: identity.clone(),
            state: ReviewStatus::Approved,
            sha: Some(commit.to_owned()),
            bot: false,
        });
        self.state().reviews.entry(id.to_owned()).or_default().extend(reviews);
    }

    /// Puts a person's commit on top of the pull request and answers it. `edit` changes the files of the head and
    /// answers what the pull request then shows of its change; None when there is no such pull request.
    pub fn push(&self, id: &str, author: &str, edit: impl FnOnce(&mut Files) -> DiffFile) -> Option<String> {
        let mut state = self.state();
        let parent = state.pull(id)?.head_sha.clone();
        let head = commit(&format!("human-{parent}"));
        let mut files = state.files_at(&parent);
        let shown = edit(&mut files);
        state.snapshots.insert(head.clone(), snapshot(&files, &head));
        state.parents.insert(head.clone(), vec![parent]);
        state.authors.insert(head.clone(), author.to_owned());
        let pull = state.pull_mut(id)?;
        pull.files.push(shown);
        pull.head_sha = head.clone();
        for check in &mut pull.checks {
            check.head_sha = head.clone();
        }
        Some(head)
    }

    /// Merges the pull request as a person does at the provider, whatever Milo made of it: the default branch is then at
    /// its head. Answers whether there is such a pull request.
    pub fn merge_by_hand(&self, repository: &str, id: &str) -> bool {
        let mut state = self.state();
        let Some(pull) = state.pull_mut(id) else { return false };
        pull.state = RemotePullState::Merged;
        let head = pull.head_sha.clone();
        state.move_head(repository, head);
        true
    }
}

#[async_trait]
impl Port for Source {
    async fn probe(&self, _: &Ctx, target: Target<'_>, _: &Credential) -> Result<ProbeResult> {
        let state = self.state();
        let repository = target.connection.repository.to_lowercase();
        Ok(ProbeResult {
            repository_id: format!("{}:fixture:{repository}", target.connection.provider),
            branch_sha: state.head(&repository).to_owned(),
            repository,
            clone_url: "https://example.test/repository.git".to_owned(),
            capabilities: Capabilities {
                checks: Some(true),
                merge: Some(!state.refuses_merges),
                merge_strategy: (!state.refuses_merges).then_some(CapabilitiesMergeStrategy::ProtectedHead),
                publish: Some(true),
                read: Some(true),
                reasons: Vec::new(),
                review: true.into(),
            },
            enforced_checks: vec!["test".to_owned()],
        })
    }

    /// Every name is one person who reaches the repository.
    async fn verify_reviewer(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        identity: &str,
    ) -> Result<ReviewerCheck> {
        let name = identity.trim();
        Ok(ReviewerCheck {
            identity: format!("user:{}", name.to_lowercase()),
            display_name: name.to_owned(),
            person: Some(true),
            access: Some(true),
            reasons: Vec::new(),
        })
    }

    async fn snapshot(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        commit: &str,
    ) -> Result<RuntimeSnapshot> {
        let state = self.state();
        Ok(state.snapshots.get(commit).cloned().unwrap_or_else(|| snapshot(&state.files, commit)))
    }

    async fn pull(&self, _: &Ctx, _: Target<'_>, _: &Credential, id: &str) -> Result<RemotePull> {
        Ok(self.state().pull(id).cloned().ok_or(Code::NotFound)?)
    }

    async fn find_pull(&self, _: &Ctx, _: Target<'_>, _: &Credential, branch: &str) -> Result<Option<RemotePull>> {
        Ok(self.state().of_branch(branch).next().cloned())
    }

    /// The connection's own identity opened every pull request.
    async fn branch_pulls(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        branch: &str,
    ) -> Result<Vec<BranchPull>> {
        let state = self.state();
        let pulls = state.of_branch(branch);
        Ok(pulls.map(|pull| BranchPull { remote_id: pull.remote_id.clone(), milo: true }).collect())
    }

    async fn read_branch(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        branch: &str,
    ) -> Result<Option<String>> {
        Ok(self.state().of_branch(branch).next().map(|pull| pull.head_sha.clone()))
    }

    async fn contains_commit(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        version: &str,
        commit: &str,
    ) -> Result<Option<bool>> {
        let state = self.state();
        let (mut seen, mut pending, mut is_known) = (HashSet::new(), vec![version], true);
        while let Some(current) = pending.pop() {
            if current == commit {
                return Ok(Some(true));
            }
            if !seen.insert(current) {
                continue;
            }
            match state.parents.get(current) {
                Some(parents) => pending.extend(parents.iter().map(String::as_str)),
                None => is_known = false,
            }
        }
        Ok(is_known.then_some(false))
    }

    async fn ci_failures(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &RemotePull,
        _: &[String],
    ) -> Result<Vec<CiFailure>> {
        Ok(Vec::new())
    }

    async fn rerun_checks(
        &self,
        ctx: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &RemotePull,
        names: &[String],
        authority: &dyn Authority,
    ) -> Result<Vec<String>> {
        authority.check(ctx).await?;
        Ok(names.to_vec())
    }

    async fn publish(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        _: &Credential,
        input: &PublishInput,
        authority: &dyn Authority,
    ) -> Result<RemotePull> {
        let updated = self.state().updated_pull(&connection.repository, input)?;
        authority.check(ctx).await?;
        self.state().publish(connection, input, updated)
    }

    async fn set_tier_label(
        &self,
        ctx: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        pull: &RemotePull,
        tier: Option<Tier>,
        authority: &dyn Authority,
    ) -> Result<()> {
        self.state().current(pull)?;
        authority.check(ctx).await?;
        let mut state = self.state();
        let labels = &mut state.current(pull)?.labels;
        labels.retain(|label| !is_tier_label(label));
        labels.extend(tier.map(tier_label_name));
        Ok(())
    }

    async fn upsert_tier_comment(
        &self,
        ctx: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        pull: &RemotePull,
        comment_id: Option<&str>,
        body: &str,
        authority: &dyn Authority,
    ) -> Result<String> {
        ensure(body.contains(TIER_COMMENT_MARKER), Code::InvalidInput)?;
        authority.check(ctx).await?;
        let id = comment_id.map_or_else(|| format!("comment-{}", pull.remote_id), str::to_owned);
        let comment = TierComment { id: id.clone(), body: body.to_owned() };
        self.state().comments.insert(pull.remote_id.clone(), comment);
        Ok(id)
    }

    async fn tier_comment(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        pull: &RemotePull,
    ) -> Result<Option<TierComment>> {
        Ok(self.state().comments.get(&pull.remote_id).cloned())
    }

    async fn review_state(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        pull: &RemotePull,
        milo_heads: &[String],
    ) -> Result<PullReviewState> {
        let state = self.state();
        let current = state.pull(&pull.remote_id).ok_or(Code::NotFound)?;
        Ok(PullReviewState {
            head_sha: current.head_sha.clone(),
            reviews: state.reviews.get(&pull.remote_id).cloned().unwrap_or_default(),
            commits: state.commits(current, milo_heads),
            requested: state.requested.get(&pull.remote_id).cloned().unwrap_or_default(),
            rule: None,
            complete: true,
        })
    }

    async fn request_review(
        &self,
        ctx: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        pull: &RemotePull,
        request: &ReviewRequest,
        authority: &dyn Authority,
    ) -> Result<()> {
        authority.check(ctx).await?;
        let mut state = self.state();
        let asked = state.requested.entry(pull.remote_id.clone()).or_default();
        for reviewer in &request.reviewers {
            if !asked.contains(&reviewer.identity) {
                asked.push(reviewer.identity.clone());
            }
        }
        Ok(())
    }

    async fn withdraw_review(
        &self,
        ctx: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        pull: &RemotePull,
        identities: &[String],
        authority: &dyn Authority,
    ) -> Result<()> {
        self.state().current(pull)?;
        authority.check(ctx).await?;
        if let Some(asked) = self.state().requested.get_mut(&pull.remote_id) {
            asked.retain(|identity| !identities.contains(identity));
        }
        Ok(())
    }

    async fn merge(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        _: &Credential,
        pull: &RemotePull,
        _: &[String],
        authority: &dyn Authority,
    ) -> Result<()> {
        authority.check(ctx).await?;
        let mut state = self.state();
        ensure(state.allows_merge(&connection.repository, pull), Code::Conflict)?;
        state.written.merges += 1;
        state.current(pull)?.state = RemotePullState::Merged;
        if state.moves_target {
            state.move_head(&connection.repository, pull.head_sha.clone());
        }
        Ok(())
    }

    async fn cancel_merge(
        &self,
        ctx: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        pull: &RemotePull,
        authority: &dyn Authority,
    ) -> Result<()> {
        authority.check(ctx).await?;
        if let Some(current) = self.state().pull_mut(&pull.remote_id) {
            current.merge_queued = false;
        }
        Ok(())
    }
}
