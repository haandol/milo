//! Which factory definitions only an improvement batch's bundle may activate.

use std::collections::HashMap;

use base::Result;
use cstore::{
    Evolution, EvolutionStatus, EvolutionTargetKind, FactoryDefinitionRecord, FactorySource, Profile, Pull,
    RemotePullState, Run, RunImprovement,
};
use ctx::Ctx;
use domain::FACTORY_PATH;
use factory_loop_domain::{
    BatchState, CommitAncestry, batch_pull, changes_definition, improvement_of, lacks_merges, state_of_batch,
    written_definitions,
};
use indexmap::IndexMap;
use platform::StateStore;
use profile::{HeldDefinition, factory_definition_record_id};
use records::{listed, stored};

/// Whether a profile holding this `MILO.md` may not become the active profile outside an improvement batch's bundle; the
/// reason people read is [`BATCH_DEFINITION_HELD_REASON`](factory_loop_domain::BATCH_DEFINITION_HELD_REASON).
///
/// A definition an improvement batch changed activates only through that batch's bundle, which needs the comparison of
/// exactly that definition against the profile active then, without regression or weakening. No other candidate of it,
/// built over whichever profile, stands in for that.
///
/// So a batch whose commits change `MILO.md`, together with the other batches of its pattern review, holds what it
/// changed, whatever became of it and whether or not Milo has recorded its merge yet:
/// - every `MILO.md` its commits wrote, compared or not, and every definition a bundle of its review compared;
/// - what the default branch holds (`branch_digest`) while its pull request is merged and its decision still waits, since
///   that is the merged definition, compared again before its bundle activates;
/// - what an observation once recorded held, after the decision too.
///
/// It holds nothing the project had before it started: a definition a profile stored then held, or the one its work
/// started from, stays selectable, also when the batch wrote it again or a person restored it. Nor is a person's
/// definition from before its merge the merged one when a person restores it while the decision waits: a candidate Milo
/// stored of it from a commit whose history, as `ancestry` answers, lacks the merge commit the provider named for every
/// such merged pull request keeps it selectable, unless the batch's commits wrote it or a bundle of its review compared
/// it. While the provider names no merge commit or cannot answer the history, every candidate is held; a failed read
/// fails the judgement.
///
/// The exact profile a bundle activated (`profile_id`) is selected again like any profile that was active before.
pub async fn is_definition_held(
    ctx: &Ctx,
    store: &dyn StateStore,
    project_id: &str,
    definition: &HeldDefinition,
    ancestry: &dyn CommitAncestry,
) -> Result<bool> {
    let project = Some(project_id);
    let runs = listed::<Run>(ctx, store, project).await?;
    let batches: Vec<Batch<'_>> = runs
        .iter()
        .filter_map(|run| Some(Batch { run: &run.value, improvement: improvement_of(&run.value)? }))
        .collect();
    // A first batch and its redos without some points answer for one pattern review's definitions together.
    let mut reviews: IndexMap<&str, Vec<Batch<'_>>> = IndexMap::new();
    for batch in batches.iter().filter(|batch| changes_definition(batch.run)) {
        reviews.entry(&batch.improvement.review_id).or_default().push(*batch);
    }
    if reviews.is_empty() {
        return Ok(false);
    }

    let bundles = listed::<Evolution>(ctx, store, project).await?;
    let bundles: Vec<&Evolution> = bundles.iter().map(|bundle| &bundle.value).collect();
    let is_activated = |bundle: &&Evolution| {
        bundle.status == EvolutionStatus::Adopted
            && bundle.targets.iter().any(|target| {
                target.kind == EvolutionTargetKind::Profile && Some(&target.id) == definition.profile_id.as_ref()
            })
    };
    if bundles.iter().any(is_activated) {
        return Ok(false);
    }
    let observed = stored::<FactoryDefinitionRecord>(ctx, store, &factory_definition_record_id(project_id)).await?;
    let held_before = observed.and_then(|record| record.value.held_digests).unwrap_or_default();
    if held_before.contains(&definition.digest) {
        return Ok(true);
    }

    let profiles = listed::<Profile>(ctx, store, project).await?;
    let pulls = listed::<Pull>(ctx, store, project).await?;
    let project = ProjectRecords {
        definition,
        profiles: profiles.iter().map(|profile| &profile.value).collect(),
        pulls: pulls.iter().map(|pull| &pull.value).collect(),
        bundle_owners: batches
            .iter()
            .filter_map(|batch| Some((batch.improvement.evolution_id.as_deref()?, batch.run.id.as_str())))
            .collect(),
        bundles,
    };
    for (review_id, batches) in &reviews {
        if project.had_before(batches) {
            continue;
        }
        if project.was_written(batches)
            || project.was_compared(review_id, batches)
            || project.is_merged_and_waiting(batches, ancestry).await?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

#[derive(Clone, Copy)]
struct Batch<'a> {
    run: &'a Run,
    improvement: &'a RunImprovement,
}

/// A definition and the project's records it is judged by. The batches its methods take are those of one pattern review.
struct ProjectRecords<'a> {
    definition: &'a HeldDefinition,
    profiles: Vec<&'a Profile>,
    pulls: Vec<&'a Pull>,
    bundles: Vec<&'a Evolution>,
    /// The run of the batch that names each bundle now, by the bundle's id.
    bundle_owners: HashMap<&'a str, &'a str>,
}

impl ProjectRecords<'_> {
    /// Whether the digest is the definition's, as the provider or as the text itself gives it.
    fn is_definition(&self, digest: &str) -> bool {
        self.definition.digest == digest || self.definition.content_digest.as_deref() == Some(digest)
    }

    /// Where the profile has the definition from; None when it holds another one or a person wrote it.
    fn source_of<'p>(&self, profile: &'p Profile) -> Option<&'p FactorySource> {
        let source = profile.source.get().filter(|source| source.path == FACTORY_PATH)?;
        let content = source.content_digest.as_deref();
        let is_same =
            self.is_definition(&source.digest) || content.is_some_and(|digest| self.is_definition(digest));
        is_same.then_some(source)
    }

    fn had_before(&self, batches: &[Batch<'_>]) -> bool {
        let digest = &self.definition.digest;
        let started = batches.iter().map(|batch| batch.run.created_at).fold(f64::INFINITY, f64::min);
        batches.iter().any(|batch| batch.improvement.base_definition.get() == Some(digest))
            || self.profiles.iter().any(|profile| profile.created_at < started && self.source_of(profile).is_some())
    }

    fn was_written(&self, batches: &[Batch<'_>]) -> bool {
        batches.iter().flat_map(|batch| written_definitions(batch.run)).any(|digest| self.is_definition(&digest))
    }

    /// A bundle that a batch names now is that batch's; one it replaced counts with its pattern review's.
    fn was_compared(&self, review_id: &str, batches: &[Batch<'_>]) -> bool {
        let is_of_review = |bundle: &&&Evolution| match self.bundle_owners.get(bundle.id.as_str()) {
            Some(owner) => batches.iter().any(|batch| batch.run.id == *owner),
            None => bundle.review_id == review_id,
        };
        self.bundles.iter().filter(is_of_review).any(|bundle| {
            let target = bundle.targets.iter().find(|target| target.kind == EvolutionTargetKind::Profile);
            let compared = target.and_then(|target| self.profiles.iter().find(|profile| profile.id == target.id));
            compared.is_some_and(|profile| self.source_of(profile).is_some())
        })
    }

    /// Whether the default branch holds the definition because a batch that is still to be decided was merged. It does not
    /// when Milo stored a candidate of it from a commit without the merge: a person's definition from before the merge,
    /// restored. A candidate of the merge itself, read before the provider showed it merged, holds the merge commit.
    async fn is_merged_and_waiting(&self, batches: &[Batch<'_>], ancestry: &dyn CommitAncestry) -> Result<bool> {
        if self.definition.branch_digest.as_ref() != Some(&self.definition.digest) {
            return Ok(false);
        }
        let pulls = self.pulls.iter().copied();
        let merges: Vec<Option<&str>> = batches
            .iter()
            .filter(|batch| {
                state_of_batch(batch.run, pulls.clone(), self.bundles.iter().copied()) == BatchState::Open
            })
            .filter_map(|batch| batch_pull(batch.run, pulls.clone()))
            .filter(|pull| pull.remote.state == RemotePullState::Merged)
            .map(|pull| pull.remote.merge_commit_sha.as_deref())
            .collect();
        if merges.is_empty() {
            return Ok(false);
        }
        for source in self.profiles.iter().filter_map(|profile| self.source_of(profile)) {
            if lacks_merges(&source.commit, &merges, ancestry).await? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
