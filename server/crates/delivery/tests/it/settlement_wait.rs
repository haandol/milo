use std::collections::BTreeMap;

use domain::Code;
use jsjson::Object;
use ports::STOPPED_ADMISSION_MS;
use replaytest::failure;
use replaytest::ports::{Case, World};
use store::Kind;

use crate::support::{FIXTURE, Services, age_settled_receipt, is_unknown_receipt, settled_as_not_applied};

/// A recorded settlement as not applied for each kind of write whose answer was lost.
fn settlements() -> BTreeMap<String, &'static Case> {
    let mut settlements = BTreeMap::new();
    for case in FIXTURE.cases.iter().filter(|case| settled_as_not_applied(case)) {
        let is_settled = |receipt: &Object| is_unknown_receipt(case, Kind::Operations, receipt);
        let receipt = FIXTURE.records(case.before).objects(Kind::Operations).into_iter().find(is_settled);
        if let Some(receipt) = receipt {
            settlements.entry(receipt.text("kind")).or_insert(case);
        }
    }
    settlements
}

/// The request of a write whose answer was lost may land after a read that shows nothing of it. So an administrator
/// settles it as not applied only once it was last recorded sixteen minutes ago, and a refusal leaves every record as it
/// was.
#[tokio::test]
async fn a_write_whose_answer_was_lost_is_not_settled_as_not_applied_while_it_may_still_land() {
    let settlements = settlements();
    assert!(settlements.contains_key("publish"), "a publication's answer was lost in one");
    for (kind, case) in settlements {
        let Some(world) = World::start(&FIXTURE, case).await else { return };
        let too_recent = (case.now - STOPPED_ADMISSION_MS + 1) as f64;
        world
            .edit(|kind, record| {
                if is_unknown_receipt(case, kind, record) {
                    record.set("updatedAt", too_recent);
                }
            })
            .await;
        let before = world.records().await;
        let refused = Services::of(&world, case).call(case).await.err().map(|error| failure(&error));
        assert_eq!(refused.as_deref(), Some(Code::NotReady.as_str()), "{kind}");
        assert_eq!(world.records().await, before, "{kind}");
        assert_eq!(world.hooks.all(), Vec::<Object>::new(), "{kind}");

        let Some(world) = World::start(&FIXTURE, case).await else { return };
        age_settled_receipt(case, &world).await;
        assert!(Services::of(&world, case).call(case).await.is_ok(), "{kind} after the wait");
    }
}
