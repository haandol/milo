//! The improvement batches of a project: the runs that work the points of one pattern review, each published as one pull
//! request and activated through one bundle.

use base::Result;
use cstore::{Evolution, EvolutionStatus, Operation, OperationKind, OperationState, Pull, RemotePullState, Run};
use ctx::Ctx;
use factory_loop_domain::{BatchState, batch_pull, changes_definition, improvement_of, state_of_batch};
use jsjson::obj;
use platform::{Context, StateStore};
use records::{Entry, listed, put, unique};

/// The improvement batch whose pull request head the bundle was prepared from; None when there is none.
pub async fn improvement_batch_of(
    ctx: &Ctx,
    store: &dyn StateStore,
    project_id: &str,
    evolution_id: &str,
) -> Result<Option<Entry<Run>>> {
    let runs = listed::<Run>(ctx, store, Some(project_id)).await?;
    let is_batch = |run: &Entry<Run>| {
        let named = improvement_of(&run.value).and_then(|batch| batch.evolution_id.as_deref());
        named == Some(evolution_id)
    };
    Ok(runs.into_iter().find(is_batch))
}

/// The publications of the batch run that may have reached the provider and have no confirmed outcome yet.
pub async fn unsettled_publications(ctx: &Ctx, store: &dyn StateStore, run: &Run) -> Result<Vec<Entry<Operation>>> {
    let mut operations = listed::<Operation>(ctx, store, Some(&run.project_id)).await?;
    operations.retain(|Entry { value: operation, .. }| {
        operation.kind == OperationKind::Publish
            && operation.target_id == run.id
            && matches!(operation.state, OperationState::Sent | OperationState::Unknown)
    });
    Ok(operations)
}

/// The pull requests Milo records open of the undecided batches whose commits change the factory definition, once each
/// in the order of their batches. A person may have merged one since Milo last read it, so the observation of the default
/// branch reads them before it judges a definition there (see [`is_definition_held`](crate::is_definition_held)).
pub async fn batch_pulls_to_read(ctx: &Ctx, store: &dyn StateStore, project_id: &str) -> Result<Vec<String>> {
    let project = Some(project_id);
    let pulls = listed::<Pull>(ctx, store, project).await?;
    let bundles = listed::<Evolution>(ctx, store, project).await?;
    let runs = listed::<Run>(ctx, store, project).await?;
    let pulls = pulls.iter().map(|pull| &pull.value);
    let bundles = bundles.iter().map(|bundle| &bundle.value);
    let is_open_change = |run: &&Run| {
        improvement_of(run).is_some()
            && changes_definition(run)
            && state_of_batch(run, pulls.clone(), bundles.clone()) == BatchState::Open
    };
    let batches = runs.iter().map(|run| &run.value).filter(is_open_change);
    let open = batches
        .filter_map(|run| batch_pull(run, pulls.clone()))
        .filter(|pull| pull.remote.state == RemotePullState::Open);
    Ok(unique(open.map(|pull| pull.id.clone())))
}

/// A change of a project's active profile.
#[derive(Clone, Copy, Debug)]
pub struct ProfileSwitch<'a> {
    pub project_id: &'a str,
    /// The profile that was active.
    pub from: &'a str,
    /// The profile that is active now.
    pub to: &'a str,
    /// Who made the change.
    pub actor_id: &'a str,
}

/// Records, in the caller's transaction that switches the active profile, that the definition of each activated batch
/// which `from` was the profile of is no longer in effect: a rollback when `to` is the profile its bundle replaced,
/// superseded otherwise. A batch's adopted state ends this way once; selecting its profile again later does not adopt it
/// again.
pub async fn record_deactivations(ctx: &Ctx, context: &Context, switch: ProfileSwitch<'_>) -> Result<()> {
    let ProfileSwitch { project_id, from, to, actor_id } = switch;
    if from == to {
        return Ok(());
    }
    let store = &*context.store;
    let bundles = listed::<Evolution>(ctx, store, Some(project_id)).await?;
    let runs = listed::<Run>(ctx, store, Some(project_id)).await?;
    for run in runs {
        let Some(improvement) = improvement_of(&run.value).filter(|batch| batch.deactivated.is_none()) else {
            continue;
        };
        let activated = bundles.iter().map(|bundle| &bundle.value).find(|bundle| {
            Some(&bundle.id) == improvement.evolution_id.as_ref()
                && bundle.status == EvolutionStatus::Adopted
                && bundle.activation.as_ref().is_some_and(|activation| activation.profile_id == from)
        });
        let Some(bundle) = activated else { continue };
        let deactivated = obj! {
            "at" => context.now(),
            "actorId" => actor_id,
            "profileId" => to,
            "rollback" => to == bundle.before.profile_id,
        };
        let mut record = run.object().clone();
        if let Some(improvement) = record.object_mut("improvement") {
            improvement.set("deactivated", deactivated);
        }
        put::<Run>(ctx, store, record.with("updatedAt", context.now()), run.value.revision).await?;
    }
    Ok(())
}
