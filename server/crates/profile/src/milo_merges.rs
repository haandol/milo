//! Which of Milo's own pull requests explain the difference between two versions of a repository.

use std::collections::{HashMap, HashSet};

use base::Result;
use cruntime::{RuntimeSnapshot, RuntimeSnapshotFile};
use cstore::{FileChange, Operation, OperationKind, OperationState, Pull, RemotePullState, Run, RunKind};
use ctx::Ctx;
use platform::StateStore;
use records::{listed, stored};
use workscope::baseline::{change_keeps_source, changes_between, same_source_file, tree_is_source_plus_changes};
use workscope::scope::snapshot_files_by_path;

use crate::repository::Repository;

/// Two versions of a repository, the earlier one adopted as a baseline, with their trees.
pub(crate) struct Interval<'a> {
    pub repository: &'a Repository<'a>,
    pub from_sha: &'a str,
    pub to_sha: &'a str,
    pub before: &'a RuntimeSnapshot,
    pub after: &'a RuntimeSnapshot,
}

/// A Milo change pull request that may explain a difference between two versions.
struct Proposal {
    pull: Pull,
    /// The run that delivered it.
    run: Run,
    /// Whether Milo itself pushed commits to it after delivering it: CI repairs and target integrations.
    pushed: bool,
}

/// A pull request the provider confirmed merged in the interval, with the changes it brought.
struct Merged {
    pull_id: String,
    changes: Vec<FileChange>,
    commit: String,
    /// The target version it last integrated, when Milo integrated one that nobody has reviewed yet.
    target: Option<String>,
}

/// Where a proposal was merged.
enum Merge {
    Inside(Merged),
    /// Not merged, or not in this interval.
    Outside,
    /// The provider cannot say, or the merge holds more than Milo's own changes.
    Unclear,
}

type Files<'a> = HashMap<&'a str, &'a RuntimeSnapshotFile>;

impl Interval<'_> {
    /// The pull requests of Milo that together explain every difference between the two versions, by id. None when the
    /// difference also contains anything else or cannot be attributed: it then waits for an administrator.
    ///
    /// The changes of a pull request are its delivered run's or, once Milo itself pushed CI repairs or target
    /// integrations to it, the content of the last head Milo published there against the target it last integrated. One is
    /// considered when it touches a path that differs between the versions (for a delivered run, with a change the
    /// earlier version does not already hold), and takes part only when the provider reports it merged in this interval:
    /// its merge commit is in the later version's history and not in the earlier one's. One merged before the earlier
    /// version takes no part, so a later commit restoring its content is not its merge.
    ///
    /// One merged in the interval contributes only when the later version holds every one of its changes; otherwise it
    /// was overwritten in part, as when two of them change the same path. One with Milo's own commits also needs its
    /// merged head to be the last one Milo published, so a person's later commit is never Milo's, and a target Milo
    /// integrated after the earlier version must itself be that version plus the other pull requests merged into it, so a
    /// person's change Milo merged in is never Milo's.
    pub async fn milo_merges(
        &self,
        ctx: &Ctx,
        store: &dyn StateStore,
        project_id: &str,
    ) -> Result<Option<Vec<String>>> {
        let proposals = proposals(ctx, store, project_id).await?;
        if proposals.is_empty() || !self.before.complete || !self.after.complete {
            return Ok(None);
        }
        let earlier = snapshot_files_by_path(self.before);
        let later = snapshot_files_by_path(self.after);
        let mut merged = Vec::new();
        for proposal in proposals.into_iter().filter(|proposal| proposal.touches(&earlier, &later)) {
            match self.merge(ctx, proposal, &later).await? {
                Merge::Inside(pull) => merged.push(pull),
                Merge::Outside => {}
                Merge::Unclear => return Ok(None),
            }
        }
        for (index, pull) in merged.iter().enumerate() {
            let Some(target) = &pull.target else { continue };
            let others = merged.iter().enumerate().filter(|(other, _)| *other != index).map(|(_, other)| other);
            if !self.is_milos_target(ctx, target, others).await? {
                return Ok(None);
            }
        }
        // Pull requests that change the same path repeat it, which the comparison of the trees never accepts.
        let changes: Vec<FileChange> = merged.iter().flat_map(|pull| pull.changes.iter().cloned()).collect();
        if merged.is_empty() || !tree_is_source_plus_changes(self.before, &changes, self.after) {
            return Ok(None);
        }
        Ok(Some(merged.into_iter().map(|pull| pull.pull_id).collect()))
    }

    /// Whether and where the proposal was merged. The provider confirms the merge; the stored state of the pull request
    /// is not taken for it.
    async fn merge(&self, ctx: &Ctx, proposal: Proposal, later: &Files<'_>) -> Result<Merge> {
        let remote = self.repository.pull(ctx, &proposal.pull.remote.remote_id).await?;
        if remote.state != RemotePullState::Merged {
            return Ok(Merge::Outside);
        }
        let Some(commit) = remote.merge_commit_sha.filter(|commit| !commit.is_empty()) else {
            return Ok(Merge::Unclear);
        };
        match self.repository.contains(ctx, self.to_sha, &commit).await? {
            Some(true) => {}
            Some(false) => return Ok(Merge::Outside),
            None => return Ok(Merge::Unclear),
        }
        match self.repository.contains(ctx, self.from_sha, &commit).await? {
            Some(false) => {}
            Some(true) => return Ok(Merge::Outside),
            None => return Ok(Merge::Unclear),
        }
        let pull_id = proposal.pull.id.clone();
        let brought = if proposal.pushed {
            self.published_changes(ctx, &proposal, &remote.head_sha).await?
        } else {
            Some((proposal.run.changes, None))
        };
        let Some((changes, target)) = brought else { return Ok(Merge::Unclear) };
        if !changes.iter().all(|change| change_keeps_source(change, file(later, &change.path))) {
            return Ok(Merge::Unclear);
        }
        Ok(Merge::Inside(Merged { pull_id, changes, commit, target }))
    }

    /// The content Milo last published to the pull request against the target it last integrated, and that target while
    /// it still has to be checked: the delivered run's own version was adopted when its work was admitted. None when the
    /// merged head is not the one Milo published, or when the difference cannot be stated.
    async fn published_changes(
        &self,
        ctx: &Ctx,
        proposal: &Proposal,
        merged_head: &str,
    ) -> Result<Option<(Vec<FileChange>, Option<String>)>> {
        let Proposal { pull, run, .. } = proposal;
        let published = pull.published_head_sha.as_deref().filter(|sha| !sha.is_empty() && *sha == merged_head);
        let Some(published) = published else { return Ok(None) };
        let integrated = pull.integrated_base.get().unwrap_or(&run.source_sha);
        let base = self.repository.snapshot(ctx, integrated).await?;
        let head = self.repository.snapshot(ctx, published).await?;
        let Some(changes) = changes_between(&base, &head, &HashSet::new()) else { return Ok(None) };
        let is_adopted = *integrated == run.source_sha || integrated == self.from_sha;
        Ok(Some((changes, (!is_adopted).then(|| integrated.clone()))))
    }

    /// Whether an integrated target was reviewed with the earlier version, or holds exactly that version plus the other
    /// pull requests merged into it.
    async fn is_milos_target(
        &self,
        ctx: &Ctx,
        target: &str,
        others: impl Iterator<Item = &Merged>,
    ) -> Result<bool> {
        match self.repository.contains(ctx, self.from_sha, target).await? {
            Some(true) => return Ok(true),
            Some(false) => {}
            None => return Ok(false),
        }
        let mut changes = Vec::new();
        for other in others {
            match self.repository.contains(ctx, target, &other.commit).await? {
                Some(true) => changes.extend(other.changes.iter().cloned()),
                Some(false) => {}
                None => return Ok(false),
            }
        }
        let tree = self.repository.snapshot(ctx, target).await?;
        Ok(tree.complete && tree_is_source_plus_changes(self.before, &changes, &tree))
    }
}

impl Proposal {
    /// Whether it touches a path that differs between the two versions. A change of a delivered run that the earlier
    /// version already holds does not count.
    fn touches(&self, earlier: &Files<'_>, later: &Files<'_>) -> bool {
        let differs = |path: &str| !same_source_file(file(earlier, path), file(later, path));
        let changes = &self.run.changes;
        if self.pushed {
            changes.iter().any(|change| differs(&change.path))
                || self.pull.remote.files.iter().any(|file| differs(&file.path))
        } else {
            changes
                .iter()
                .any(|change| differs(&change.path) && !change_keeps_source(change, file(earlier, &change.path)))
        }
    }
}

fn file<'a>(files: &Files<'a>, path: &str) -> Option<&'a RuntimeSnapshotFile> {
    files.get(path).copied()
}

/// The project's pull requests with Milo's own changes: delivered request work and factory improvement batches.
async fn proposals(ctx: &Ctx, store: &dyn StateStore, project_id: &str) -> Result<Vec<Proposal>> {
    let operations = listed::<Operation>(ctx, store, Some(project_id)).await?;
    let pushes = operations.into_iter().map(|operation| operation.value).filter(|operation| {
        matches!(operation.kind, OperationKind::CiRepair | OperationKind::Integrate)
            && operation.state == OperationState::Confirmed
    });
    let pushed: HashSet<String> = pushes.map(|operation| operation.target_id).collect();
    let mut proposals = Vec::new();
    for pull in listed::<Pull>(ctx, store, Some(project_id)).await? {
        let pull = pull.value;
        let run = stored::<Run>(ctx, store, &pull.run_id).await?.map(|run| run.value);
        let is_change =
            |run: &Run| run.kind == RunKind::Change && run.project_id == project_id && !run.changes.is_empty();
        if let Some(run) = run.filter(is_change) {
            proposals.push(Proposal { pushed: pushed.contains(&pull.id), pull, run });
        }
    }
    Ok(proposals)
}
