//! The provider merge queues Milo's merges put pull requests in, and how they are cancelled. A queue a person turned on is
//! theirs: Milo has no receipt for it and never cancels it.

use std::collections::HashSet;

use async_trait::async_trait;
use base::Result;
use connectors::source::Authority;
use cstore::{
    Operation, OperationKind, OperationState, Pull, PullMergeState, RemotePull, RemotePullState, Role, User,
};
use ctx::Ctx;
use domain::{Code, ensure, fail};
use jsjson::{Value, arr, obj};
use platform::hash;
use projects::ExternalWrite;
use records::{Entry, listed, put};
use store::atomic;

use crate::automation::Automation;
use crate::merge::{is_pending, with_changes};
use crate::writes::{Connected, Named, remote_value};

const QUEUE_CANCELLED: &str = "공급자 병합 대기가 취소되었습니다.";
const CANCEL_UNCLEAR: &str = "공급자 병합 대기의 취소 결과를 확인해야 합니다.";

impl Automation {
    /// Whether Milo's own merge admission may have put the pull request in the provider's queue: a merge whose transmission
    /// started and whose outcome is unclear, or whose confirmed outcome was a queued merge.
    pub(crate) async fn is_queued_by_milo(&self, ctx: &Ctx, project_id: &str, id: &str) -> Result<bool> {
        let operations = self.operations_on(ctx, project_id, id).await?;
        Ok(operations.iter().any(|operation| may_have_queued(&operation.value)))
    }

    /// Cancels the provider queue Milo's merge put the pull request in and records the observed result. A queue a person
    /// turned on is left alone.
    pub async fn cancel_queued(&self, ctx: &Ctx, actor: &User, project_id: &str, id: &str) -> Result<()> {
        let project = &self.context.project(ctx, &actor.id, project_id, Role::Admin).await?;
        let pull = self.delivery.refresh(ctx, actor, project_id, id).await?.value;
        ensure(pull.project_id == project_id, Code::NotFound)?;
        let operations = self.operations_on(ctx, project_id, id).await?;
        let mut operations = operations.iter().map(|operation| &operation.value);
        let pending = operations
            .clone()
            .find(|operation| operation.kind == OperationKind::CancelMerge && is_pending(operation));
        let is_milos = pull.remote.merge_queued && operations.any(may_have_queued);
        if pending.is_none() && !is_milos {
            return Ok(());
        }
        let connected = &self.connect(ctx, project, &pull).await?;
        // A pending cancellation is only read back, under the key it was admitted with.
        let cancellation = match pending {
            Some(pending) => Some((pending.key.clone(), pending.fingerprint.clone())),
            None => self.new_cancellation(ctx, &pull).await?,
        };
        let outcome = match &cancellation {
            Some((key, fingerprint)) => self.cancel(ctx, connected, actor, key, fingerprint).await,
            None => fail(Code::OutcomeUnknown),
        };
        if let Err(error) = outcome {
            self.mark_cancel_unclear(ctx, id).await?;
            return Err(error);
        }
        Ok(())
    }

    /// The key and fingerprint of the cancellation of the pull request's one durable merge admission: it belongs to that
    /// admission even when head, base and project settings repeat. None when no single admission is known.
    async fn new_cancellation(&self, ctx: &Ctx, pull: &Pull) -> Result<Option<(String, String)>> {
        let merge_key = match &pull.merge_operation_key {
            Some(key) => Some(key.clone()),
            None => {
                let mut admissions = self.operations_on(ctx, &pull.project_id, &pull.id).await?;
                admissions.retain(|operation| is_sent_merge(&operation.value));
                match &admissions[..] {
                    [admission] => Some(admission.value.key.clone()),
                    _ => None,
                }
            }
        };
        Ok(merge_key.map(|merge_key| {
            let fingerprint = hash(obj! { "pull" => &pull.id, "mergeKey" => merge_key });
            (format!("{}:{fingerprint}", pull.id), fingerprint)
        }))
    }

    async fn cancel(
        &self,
        ctx: &Ctx,
        connected: &Connected<'_>,
        actor: &User,
        key: &str,
        fingerprint: &str,
    ) -> Result<()> {
        let store = &*self.context.store;
        let id = &connected.pull.id;
        let named = Named { actor, kind: OperationKind::CancelMerge, key, fingerprint, tier_write: None };
        let observed = &connected.perform(ctx, named, &CancellationWrite { connected, actor }).await?;
        let is_merged = observed.state == RemotePullState::Merged;
        let recording = atomic(store, ctx, |ctx| async move {
            let current = self.pull(&ctx, id).await?;
            let is_first = is_merged && current.value.remote.state != RemotePullState::Merged;
            let state = if is_merged { PullMergeState::Merged } else { PullMergeState::Blocked };
            let changes = obj! {
                "remote" => remote_value(observed),
                "mergeState" => state.as_str(),
                "mergeReasons" => if is_merged { arr![] } else { arr![QUEUE_CANCELLED] },
                "updatedAt" => self.context.now(),
            };
            let next = with_changes(current.object(), &changes);
            Ok((put::<Pull>(&ctx, store, next, current.value.revision).await?, is_first))
        });
        let (recorded, is_first) = recording.await?;
        // The provider merged before the cancellation took effect: the merge is followed like any other.
        if is_first {
            self.delivery.follow_merge(ctx, &recorded, true).await;
        }
        Ok(())
    }

    /// Records on a pull request that is not merged that the outcome of a cancellation of its provider queue must be read
    /// back.
    async fn mark_cancel_unclear(&self, ctx: &Ctx, id: &str) -> Result<()> {
        let marking = atomic(&*self.context.store, ctx, |ctx| async move {
            let current = self.pull(&ctx, id).await?;
            if current.value.remote.state == RemotePullState::Merged {
                return Ok(());
            }
            let state = Some(PullMergeState::Unknown);
            self.put_reasons(&ctx, &current, state, &[CANCEL_UNCLEAR.to_owned()]).await
        });
        marking.await
    }

    /// Withdraws the provider merge queue Milo started for each open pull request of the project, those of `only` when it is
    /// given, reading back what the provider did with it (see [`Automation::cancel_queued`]). A cancellation that fails is
    /// recorded as unclear on its pull request, and the next call tries it again.
    pub async fn stop_queued(
        &self,
        ctx: &Ctx,
        actor: &User,
        project_id: &str,
        only: Option<&HashSet<String>>,
    ) -> Result<()> {
        let store = &*self.context.store;
        self.context.project(ctx, &actor.id, project_id, Role::Admin).await?;
        let operations = listed::<Operation>(ctx, store, Some(project_id)).await?;
        let merges = operations.into_iter().map(|operation| operation.value).filter(is_sent_merge);
        let admitted: HashSet<String> = merges.map(|merge| merge.target_id).collect();
        for Entry { value: pull, .. } in listed::<Pull>(ctx, store, Some(project_id)).await? {
            let is_chosen = only.is_none_or(|only| only.contains(&pull.id));
            if pull.remote.state != RemotePullState::Open || !admitted.contains(&pull.id) || !is_chosen {
                continue;
            }
            if self.cancel_queued(ctx, actor, project_id, &pull.id).await.is_err() {
                self.mark_cancel_unclear(ctx, &pull.id).await?;
            }
        }
        Ok(())
    }
}

/// Whether the operation is a merge that may have reached the provider.
pub(crate) fn is_sent_merge(operation: &Operation) -> bool {
    operation.kind == OperationKind::Merge && operation.transmission_started
}

fn may_have_queued(operation: &Operation) -> bool {
    if !is_sent_merge(operation) {
        return false;
    }
    if is_pending(operation) {
        return true;
    }
    let result = operation.result.as_deref().filter(|result| !result.is_empty());
    let Some(result) = result.filter(|_| operation.state == OperationState::Confirmed) else { return false };
    // A result that says nothing of the pull request may be a queue Milo started.
    match jsjson::parse(result) {
        Ok(Value::Null) | Err(_) => true,
        Ok(remote) => remote.member("mergeQueued").as_bool() == Some(true),
    }
}

/// Cancels the provider queue Milo put the pull request in; its outcome is the pull request out of the queue or merged.
struct CancellationWrite<'a> {
    connected: &'a Connected<'a>,
    actor: &'a User,
}

#[async_trait]
impl ExternalWrite for CancellationWrite<'_> {
    type Outcome = RemotePull;

    async fn guard(&self, ctx: &Ctx) -> Result<()> {
        let Connected { automation, project, .. } = self.connected;
        automation.context.project(ctx, &self.actor.id, &project.id, Role::Admin).await.map(drop)
    }

    async fn send(&self, ctx: &Ctx, authority: &dyn Authority) -> Result<RemotePull> {
        let Connected { project, pull, source, credential, .. } = self.connected;
        source.cancel_merge(ctx, &project.connection, credential, &pull.remote, authority).await?;
        Ok(self.read_back(ctx).await?.ok_or(Code::OutcomeUnknown)?)
    }

    async fn read_back(&self, ctx: &Ctx) -> Result<Option<RemotePull>> {
        let remote = self.connected.remote(ctx).await?;
        Ok(Some(remote).filter(|remote| remote.state == RemotePullState::Merged || !remote.merge_queued))
    }

    fn kept(&self, remote: &RemotePull) -> Value {
        remote_value(remote)
    }
}
