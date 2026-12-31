//! A merge whose answer was lost: what settles it, and whose merge the pull request's is.

use cstore::{Operation, OperationKind, OperationState, Pull, PullMergeState, WriteSettlementOutcome};
use delivery::SettleWriteInput;
use domain::Code;
use jsjson::Object;
use ports::STOPPED_ADMISSION_MS;
use replaytest::ports::{Case, World};
use std::sync::Arc;
use store::Kind;

use super::provider::Provider;
use super::support::{FIXTURE, Services, Shared, after, entry, find};
use crate::automation::code_of;

/// What the recorded merge left that was held because an earlier merge of the head stayed unclear.
struct Held {
    world: World,
    services: Services,
    shared: Shared,
    provider: Arc<Provider>,
    admin: cstore::User,
    project_id: String,
    pull_id: String,
}

impl Held {
    async fn start() -> Option<Held> {
        let test = "sends no merge of the head for other approvers while an earlier one stays unclear";
        let case: &Case = find(test, "merge", |case| case.failure.is_none());
        let world = World::start(&FIXTURE, &after(case)).await?;
        let (project_id, pull_id) = (case.args.text("projectId"), case.args.text("id"));
        Some(Held {
            services: Services::of(&world, case),
            shared: Shared::of(&world),
            provider: Provider::of(&world, case, &pull_id),
            admin: world.user(&case.args.text("actor")).await,
            project_id,
            pull_id,
            world,
        })
    }

    async fn merges(&self) -> Vec<Operation> {
        let operations = self.shared.objects(Kind::Operations, &self.project_id).await.into_iter();
        let operations = operations.map(|operation| entry::<Operation>(&operation.into()).value);
        operations.filter(|operation| operation.kind == OperationKind::Merge).collect()
    }

    async fn unclear(&self) -> Operation {
        let merges = self.merges().await;
        merges.into_iter().find(|merge| merge.state == OperationState::Unknown).expect("an unclear merge")
    }

    async fn settle(
        &self,
        actor: &cstore::User,
        receipt: &Operation,
        outcome: Option<WriteSettlementOutcome>,
    ) -> Result<Operation, Code> {
        let reason = "공급자에서 PR이 열려 있고 병합되지 않았음을 확인했습니다.";
        let input = SettleWriteInput { revision: receipt.revision, reason, outcome };
        let delivery = &self.services.delivery;
        let settled = delivery.settle_write(&self.world.ctx, actor, &self.project_id, &receipt.id, input).await;
        settled.map(|receipt| receipt.value).map_err(|error| code_of(&error).expect("a public failure"))
    }

    async fn merge(&self) -> Pull {
        let automation = &self.services.automation;
        automation.merge(&self.world.ctx, &self.admin, &self.project_id, &self.pull_id).await.unwrap().value
    }

    async fn merged_by(&self) -> String {
        let pull = self.shared.object(Kind::Pulls, &self.pull_id).await;
        pull.object("mergedBy").expect("who merged it").text("by")
    }
}

/// While the pull request reads open, an administrator who checked the provider settles the merge as not applied. The read
/// right before refuses that while it fails or shows the merge landed or queued. Once settled, Milo merges the head again.
#[tokio::test]
async fn an_unclear_merge_is_settled_as_not_applied_only_while_the_provider_shows_no_merge() {
    let Some(held) = Held::start().await else { return };
    let Held { world, shared, provider, admin, project_id, .. } = &held;
    shared.add_contributor(project_id, "contributor").await;
    let contributor = &world.user("contributor").await;
    let receipt = &held.unclear().await;
    let before = shared.object(Kind::Operations, &receipt.id).await.to_json();
    let unreviewed = &Operation { revision: receipt.revision + 1.0, ..receipt.clone() };

    let settled = [
        ("by a contributor", held.settle(contributor, receipt, None).await, Code::Forbidden),
        ("at a revision nobody reviewed", held.settle(admin, unreviewed, None).await, Code::Conflict),
        (
            "as applied with no commit of its own",
            held.settle(admin, receipt, Some(WriteSettlementOutcome::Unidentified)).await,
            Code::InvalidInput,
        ),
        (
            "while the read fails",
            {
                provider.fail_next("pull", Code::ProviderUnavailable);
                held.settle(admin, receipt, None).await
            },
            Code::ProviderUnavailable,
        ),
        (
            "while the read shows it merged",
            {
                provider.show("state", "merged");
                held.settle(admin, receipt, None).await
            },
            Code::Conflict,
        ),
        (
            "while the read shows it queued",
            {
                provider.show("state", "open");
                provider.show("mergeQueued", true);
                held.settle(admin, receipt, None).await
            },
            Code::Conflict,
        ),
        (
            "while its request may still land",
            {
                provider.show("mergeQueued", false);
                world.time.set(receipt.updated_at as i64 + STOPPED_ADMISSION_MS - 1);
                held.settle(admin, receipt, None).await
            },
            Code::NotReady,
        ),
    ];
    for (how, settled, refusal) in settled {
        assert_eq!(settled.err(), Some(refusal), "{how}");
    }
    assert_eq!(shared.object(Kind::Operations, &receipt.id).await.to_json(), before);
    assert_eq!(provider.asked(), [""; 0]);

    world.time.set(world.time.now() + 1);
    let settled = held.settle(admin, receipt, None).await.unwrap();
    assert_eq!(settled.state, OperationState::Failed);
    let settlement = settled.settlement.get().expect("the settlement");
    assert_eq!((&settlement.actor_id, settlement.outcome), (&admin.id, WriteSettlementOutcome::NotApplied));
    assert_ne!(settlement.reason, "");
    let history = world.store.recent_history(&world.ctx, project_id, 20).await.unwrap();
    let is_settlement = |entry: &store::AuditEntry| {
        entry.action == "external.settled_not_applied"
            && entry.target_id == receipt.id
            && entry.actor_id == admin.id
    };
    assert!(history.iter().any(is_settlement), "{history:?}");
    assert_eq!(held.settle(admin, &settled, None).await.err(), Some(Code::NotReady), "again");

    assert_eq!(held.merge().await.merge_state, PullMergeState::Merged);
    assert_eq!(provider.sent(), ["merge"]);
}

/// A merge settled as not applied is no merge of Milo's.
#[tokio::test]
async fn a_persons_merge_after_a_settled_one_is_recorded_as_theirs() {
    let Some(held) = Held::start().await else { return };
    let receipt = held.unclear().await;
    let landed_until = receipt.updated_at as i64 + STOPPED_ADMISSION_MS;
    held.world.time.set(landed_until.max(held.world.time.now()));
    held.settle(&held.admin, &receipt, None).await.unwrap();
    let merge = |pull: &mut Object| {
        pull.object_mut("remote").expect("the remote").set("state", "merged");
    };
    held.shared.change(Kind::Pulls, &held.pull_id, merge).await;
    held.services.automation.record_merge(&held.world.ctx, &held.pull_id).await.unwrap();
    assert_eq!(held.merged_by().await, "person");
    assert_eq!(held.provider.asked(), [""; 0]);
}

/// The next merge settles the unclear one by the read that shows it landed, sends nothing, and records it as Milo's.
#[tokio::test]
async fn an_unclear_merge_is_recorded_once_a_read_shows_it_merged() {
    let Some(held) = Held::start().await else { return };
    held.services.record_merges();
    held.provider.show("state", "merged");
    held.provider.show("mergeQueued", false);
    assert_eq!(held.merge().await.merge_state, PullMergeState::Merged);
    let states: Vec<_> = held.merges().await.into_iter().map(|merge| merge.state).collect();
    assert_eq!(states, [OperationState::Confirmed]);
    assert_eq!(held.provider.asked(), [""; 0]);
    assert_eq!(held.merged_by().await, "milo");
}
