//! The read of a pull request from its provider.

use base::Result;
use cstore::{Pull, RemotePullState, Role, User};
use ctx::Ctx;
use domain::{Code, ensure};
use jsjson::Value;
use records::{Entry, listed, put, required, same};
use store::atomic;

use crate::delivery::Delivery;
use crate::observed::{observe_flaky, observed_pull};
use crate::outcome::is_first_merge;

impl Delivery {
    /// Reads the pull request from its provider and records what the provider shows; a merge it records first is followed up,
    /// and so is one whose record does not say yet who merged it. A record the read leaves the same is not written again.
    ///
    /// One Milo recorded closed that a later pull request of the same logical change superseded has only an end recorded,
    /// whichever read it is (the control loop's, a management screen's, tier processing's or a publication's). Shown open
    /// again, as a person reopened it, it keeps its closed record, so it never becomes the logical change's open pull request
    /// beside the later one and Milo sends nothing to it, while a merge of it is recorded and followed up as by any read.
    pub async fn refresh(&self, ctx: &Ctx, actor: &User, project_id: &str, id: &str) -> Result<Entry<Pull>> {
        let context = &*self.context;
        let store = &*context.store;
        let project = context.project(ctx, &actor.id, project_id, Role::Viewer).await?;
        let pull = required::<Pull>(ctx, store, id).await?.value;
        ensure(pull.project_id == project_id, Code::NotFound)?;
        let repository = self.repository(ctx, &project).await?;
        let remote = &repository.pull(ctx, &pull.remote.remote_id).await?;
        let transaction = atomic(store, ctx, |ctx| async move {
            context.project(&ctx, &actor.id, project_id, Role::Viewer).await?;
            let current = required::<Pull>(&ctx, store, id).await?;
            let was_closed = current.value.remote.state == RemotePullState::Closed;
            if remote.state == RemotePullState::Open && was_closed {
                let is_later = |other: &Pull| {
                    other.logical_key == current.value.logical_key
                        && other.id != current.value.id
                        && other.created_at > current.value.created_at
                };
                let pulls = listed::<Pull>(&ctx, store, Some(project_id)).await?;
                if pulls.iter().any(|other| is_later(&other.value)) {
                    return Ok((current, false, 0));
                }
            }
            let mut next = observed_pull(&current, remote);
            let flaky = observe_flaky(&mut next, context.now());
            // Polling must observe current access and remote state without duplicating unchanged history.
            if same(&Value::from(&next), &Value::from(current.object())) {
                return Ok((current, false, 0));
            }
            let next = next.with("updatedAt", context.now());
            let refreshed = put::<Pull>(&ctx, store, next, current.value.revision).await?;
            Ok((refreshed, is_first_merge(remote, Some(&current.value)), flaky))
        });
        let (refreshed, is_merge, flaky) = transaction.await?;
        // Who merged is recorded with what follows a merge, so without it a failure or a restart left that undone.
        let is_merged = refreshed.value.remote.state == RemotePullState::Merged;
        if is_merge || (is_merged && !refreshed.value.merged_by.is_value()) {
            self.follow_merge(ctx, &refreshed, is_merge).await;
        }
        self.observe_flaky_ci(&refreshed, flaky);
        Ok(refreshed)
    }
}
