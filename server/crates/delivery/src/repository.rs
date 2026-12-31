//! What the project's repository shows of a write whose answer was lost.

use base::Result;
use connectors::source::{self, BranchPull, Credential, Target};
use cruntime::RuntimeSnapshot;
use cstore::{OperationKind, Project, Pull, RemotePull, RemotePullState, WriteIntent};
use ctx::Ctx;
use domain::PullCommit;
use indexmap::IndexMap;
use records::{Entry, listed, stored};
use workscope::baseline::tree_is_source_plus_changes;

use crate::delivery::Delivery;

/// A project's repository, read and written with the project's own credential.
pub(crate) struct Repository<'a> {
    pub source: &'a dyn source::Port,
    pub project: &'a Project,
    pub credential: Credential,
}

/// What a write left on its pull request, as its answer or a read-back shows it.
#[derive(Clone, Debug)]
pub(crate) struct WrittenHead {
    /// The pull request as the write left it: its head is the write's commit.
    pub written: RemotePull,
    /// The pull request as the provider shows it now, when a person's commits are above the write's.
    pub shown: Option<RemotePull>,
    /// Whether the head did not move, because it already held what the write would have carried.
    pub is_unchanged: bool,
}

impl WrittenHead {
    /// The pull request as the provider shows it now.
    pub(crate) fn now(&self) -> &RemotePull {
        self.shown.as_ref().unwrap_or(&self.written)
    }
}

/// The pull request a write is judged on (see [`Delivery::own_pull`]).
pub(crate) struct OwnPull {
    /// Milo's record of its own pull request; None while it has none.
    pub record: Option<Entry<Pull>>,
    /// The provider's id of Milo's own; None when none is known.
    pub remote_id: Option<String>,
    /// The pull request to judge the write on: Milo's own while it is open, the shown one otherwise.
    pub remote: RemotePull,
    /// Whether `remote` is Milo's own.
    pub is_own: bool,
    /// Milo's own as the provider shows it now, when it is no longer open and the shown one is another.
    pub closed: Option<RemotePull>,
}

/// What a pull request's commits above the heads Milo recorded show of a lost write (see [`Repository::below`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Below {
    /// Exactly one of them holds the write's tree: its own commit.
    Commit(String),
    /// None of them holds the tree.
    Nothing,
    /// Several of them hold the tree, so the write's own cannot be singled out.
    Unidentified,
    /// The provider's listing limit cut the commits short, so the write's own may lie past what it listed.
    Unreached,
    /// The pull request moved while it was read.
    Moved,
}

/// The exact tree a write intended: its base with its changes.
pub(crate) struct IntendedTree<'a> {
    repository: &'a Repository<'a>,
    pub intent: &'a WriteIntent,
    base: RuntimeSnapshot,
}

impl IntendedTree<'_> {
    /// Whether the commit holds exactly this tree. Comparing some paths or the pull request's diff would take a person's
    /// later commit, such as merging the moved target into the branch, for the head Milo wrote and checked.
    pub(crate) async fn is_at(&self, ctx: &Ctx, sha: &str) -> Result<bool> {
        let tree = self.repository.snapshot(ctx, sha).await?;
        Ok(tree_is_source_plus_changes(&self.base, &self.intent.changes, &tree))
    }
}

impl Repository<'_> {
    pub(crate) async fn pull(&self, ctx: &Ctx, remote_id: &str) -> Result<RemotePull> {
        self.source.pull(ctx, Target::from(&self.project.connection), &self.credential, remote_id).await
    }

    pub(crate) async fn find_pull(&self, ctx: &Ctx, branch: &str) -> Result<Option<RemotePull>> {
        self.source.find_pull(ctx, Target::from(&self.project.connection), &self.credential, branch).await
    }

    pub(crate) async fn branch_pulls(&self, ctx: &Ctx, branch: &str) -> Result<Vec<BranchPull>> {
        self.source.branch_pulls(ctx, &self.project.connection, &self.credential, branch).await
    }

    pub(crate) async fn snapshot(&self, ctx: &Ctx, sha: &str) -> Result<RuntimeSnapshot> {
        self.source.snapshot(ctx, &self.project.connection, &self.credential, sha).await
    }

    pub(crate) async fn intended_tree<'a>(
        &'a self,
        ctx: &Ctx,
        intent: &'a WriteIntent,
    ) -> Result<IntendedTree<'a>> {
        Ok(IntendedTree { repository: self, intent, base: self.snapshot(ctx, &intent.base).await? })
    }

    /// What the commits of the pull request above `known` (the tested base and the heads Milo recorded), as the provider
    /// lists them, show of the lost write that intended the tree.
    ///
    /// Only a commit written onto the head the write was made onto (its base for a new branch) can be the write's own: its
    /// first parent is that head, or Milo's own merge of the write's base into that head, as CodeCommit writes onto a
    /// branch that lacks the base, as far as the provider names parents. So a person's commits stacked above it, or a
    /// person's commit that returns to the same tree, are never taken for it, however many there are. A complete list is
    /// read whole, every such commit by its tree, so only the provider's own listing limit leaves the write's commit unread.
    pub(crate) async fn below(
        &self,
        ctx: &Ctx,
        remote: &RemotePull,
        known: &[String],
        tree: &IntendedTree<'_>,
    ) -> Result<Below> {
        let state =
            self.source.review_state(ctx, &self.project.connection, &self.credential, remote, known).await?;
        if state.head_sha != remote.head_sha {
            return Ok(Below::Moved);
        }
        if !state.complete {
            return Ok(Below::Unreached);
        }
        // A commit listed twice counts once, at its first place and as it was listed last.
        let commits: IndexMap<&str, &PullCommit> =
            state.commits.iter().map(|commit| (commit.sha.as_str(), commit)).collect();
        let mut found = None;
        for (sha, commit) in &commits {
            let is_known = *sha == remote.head_sha || known.iter().any(|head| head == sha);
            if is_known || !may_be_write(commit, &commits, tree.intent) || !tree.is_at(ctx, sha).await? {
                continue;
            }
            if found.replace((*sha).to_owned()).is_some() {
                return Ok(Below::Unidentified);
            }
        }
        Ok(found.map_or(Below::Nothing, Below::Commit))
    }

    /// The pull request as the write left it, when its own commit is singled out below the current head (see
    /// [`below`](Self::below)). A commit is never guessed.
    pub(crate) async fn written_below(
        &self,
        ctx: &Ctx,
        remote: RemotePull,
        known: &[String],
        tree: &IntendedTree<'_>,
    ) -> Result<Option<WrittenHead>> {
        let Below::Commit(sha) = self.below(ctx, &remote, known, tree).await? else { return Ok(None) };
        let written = RemotePull { head_sha: sha, ..remote.clone() };
        Ok(Some(WrittenHead { written, shown: Some(remote), is_unchanged: false }))
    }
}

/// Whether the commit, among the listed ones, was written onto the head the write was made onto.
fn may_be_write(commit: &PullCommit, commits: &IndexMap<&str, &PullCommit>, intent: &WriteIntent) -> bool {
    let onto = intent.head.as_ref().unwrap_or(&intent.base);
    let is_base_merge = |sha: &str| {
        let parents = commits.get(sha).and_then(|commit| commit.parents.as_deref());
        parents
            .is_some_and(|parents| parents.len() == 2 && parents.contains(onto) && parents.contains(&intent.base))
    };
    match commit.parents.as_deref() {
        None => true,
        Some([first, ..]) => first == onto || is_base_merge(first),
        Some([]) => false,
    }
}

impl Delivery {
    pub(crate) async fn repository<'a>(&'a self, ctx: &Ctx, project: &'a Project) -> Result<Repository<'a>> {
        Ok(Repository { source: self.source()?, project, credential: self.credential(ctx, project).await? })
    }

    /// The one rule every read-back and settlement of a lost write follows: only the pull request Milo made the write on
    /// counts, by its provider id, never another one its branch shows.
    ///
    /// That is an integration or CI repair commit's own recorded pull request (`target_id`), and for a publication the
    /// logical change's recorded pull request on the write's branch, which an update was made on: a new pull request never
    /// goes onto a branch an earlier one of the logical change is on, so a branch carries at most one of Milo's. A
    /// publication that makes its branch's first pull request has none recorded: its own is the single pull request on that
    /// branch the connection's own identity opened, as the provider lists them, and none when no such pull request or
    /// several exist, so nothing is read back for it.
    ///
    /// `shown` is the pull request the provider answers the branch with. When it is not Milo's own, Milo's own is read by
    /// its id: a person may open their own pull request from Milo's branch, into another base while Milo's stays open, and
    /// a provider may list theirs first, also once it is closed. While Milo's own is open on the branch it is the pull
    /// request the write is judged on, so another one the branch shows never hides the write.
    pub(crate) async fn own_pull(
        &self,
        ctx: &Ctx,
        repository: &Repository<'_>,
        kind: OperationKind,
        target_id: &str,
        intent: &WriteIntent,
        shown: RemotePull,
    ) -> Result<OwnPull> {
        let store = &*self.context.store;
        let record = if kind == OperationKind::Publish {
            let pulls = listed::<Pull>(ctx, store, Some(&repository.project.id)).await?;
            pulls.into_iter().find(|pull| {
                pull.value.logical_key == intent.logical_key && pull.value.remote.branch == intent.branch
            })
        } else {
            stored::<Pull>(ctx, store, target_id).await?
        };
        let remote_id = match &record {
            Some(own) => Some(own.value.remote.remote_id.clone()),
            None if kind == OperationKind::Publish => {
                let opened = repository.branch_pulls(ctx, &intent.branch).await?;
                let mut own = opened.into_iter().filter(|pull| pull.milo).map(|pull| pull.remote_id);
                own.next().filter(|_| own.next().is_none())
            }
            None => None,
        };
        let mut own = OwnPull { record, remote_id, remote: shown, is_own: false, closed: None };
        let Some(id) = own.remote_id.as_deref() else { return Ok(own) };
        if own.remote.remote_id == id {
            own.is_own = true;
            return Ok(own);
        }
        let current = repository.pull(ctx, id).await?;
        if current.remote_id != id || current.branch != own.remote.branch {
            return Ok(own);
        }
        if current.state == RemotePullState::Open {
            (own.remote, own.is_own) = (current, true);
        } else {
            own.closed = Some(current);
        }
        Ok(own)
    }
}
