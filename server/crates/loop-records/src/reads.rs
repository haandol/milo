//! The reads of the loop's services that differ from those of [`records`].

use base::Result;
use cstore::{Document, Pull, PullMergeState, RemotePull};
use ctx::Ctx;
use domain::{Code, ensure};
use jsjson::Object;
use platform::StateStore;
use records::{Entry, object};
use store::Kind;

/// The project's record with the id; one that is missing or another project's is `not_found`, also when it could not be
/// read as its type.
pub async fn owned<T: Document>(ctx: &Ctx, store: &dyn StateStore, project_id: &str, id: &str) -> Result<Entry<T>> {
    let raw = store.require(ctx, Kind::of::<T>(), id).await?;
    let is_own = object(&raw)?.string("projectId").is_some_and(|project| project == project_id);
    ensure(is_own, Code::NotFound)?;
    Entry::read(raw)
}

/// The project's pull requests as far as they tell where each stands: its id, its run, and the state and head of its remote.
/// Every other member is empty, so that one is read even when another part of it does not match the contract.
pub async fn pull_standings(ctx: &Ctx, store: &dyn StateStore, project_id: &str) -> Result<Vec<Pull>> {
    let pulls = store.list(ctx, Kind::Pulls, Some(project_id)).await?;
    pulls.iter().map(|raw| Ok(standing(&object(raw)?).ok_or(Code::InternalError)?)).collect()
}

fn standing(pull: &Object) -> Option<Pull> {
    let remote = pull.object("remote")?;
    let state = remote.text("state").parse().ok()?;
    let remote = RemotePull { head_sha: remote.text("headSha"), ..RemotePull::new(state) };
    Some(Pull {
        id: pull.text("id"),
        run_id: pull.text("runId"),
        ..Pull::new(PullMergeState::NotRequested, remote)
    })
}
