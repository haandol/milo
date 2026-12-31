//! A defect of the target branch that a review reports beside the change's own.

use control_testkit::{assert_holds, at, on_paused_clock, text_at};
use store::Kind;

use crate::reviewer::Defect;
use crate::scenario::Scenario;

/// The recorded head judged low, which a member's joining has judged again unchanged by reviews that also report such a
/// defect; None skips the test.
async fn judged_again_with(is_pre_existing: bool) -> Option<Scenario> {
    let test = "is held to two approvals by the next scheduled pass and keeps them until judged again when a member \
                joins the project, for a head judged low without a rule";
    let scenario = Scenario::at(test).await?;
    scenario.reviewer.report(Defect { is_pre_existing });
    scenario.passes(1).await;
    let reviews = scenario.reviewer.reviews();
    scenario.add_viewer().await;
    scenario.passes(1).await;
    scenario.until_judged().await;
    assert!(scenario.reviewer.reviews() > reviews, "the head was not reviewed again");
    Some(scenario)
}

#[test]
fn a_confirmed_pre_existing_defect_keeps_the_tier_and_becomes_a_request_of_its_own() {
    on_paused_clock(async || {
        let Some(scenario) = judged_again_with(true).await else { return };
        let judged = scenario.pull().await;
        let low = [
            ("tierJudgment.status", "judged".into()),
            ("tierJudgment.tier", "low".into()),
            ("tierJudgment.requiredApprovals", 0.into()),
        ];
        assert_holds(&judged, &low);
        assert_eq!(at(&judged, "tierJudgment.defects").as_array().unwrap_or_default(), []);
        let shown = at(&judged, "tierJudgment.preExistingDefects").as_array().unwrap_or_default();
        let [shown] = shown else { panic!("one defect of the target: {shown:?}") };
        assert_eq!(text_at(shown.as_object().expect("a defect"), "title"), Defect::TITLE);

        let discovered = scenario.one(Kind::Requests, |request| request.text("origin") == "discovery").await;
        assert_eq!(discovered.text("title"), Defect::TITLE);
        let source = text_at(&discovered, "source.objectId");
        assert!(source.contains(":review-discovery:"), "{source}");
        let delivering = scenario.run(&judged.text("runId")).await;
        assert_eq!(Some(discovered.text("parentId")), delivering.request_id);
    });
}

#[test]
fn the_same_defect_as_the_change_s_own_raises_the_tier_and_discovers_nothing() {
    on_paused_clock(async || {
        let Some(scenario) = judged_again_with(false).await else { return };
        let medium = [
            ("tierJudgment.status", "judged".into()),
            ("tierJudgment.tier", "medium".into()),
            ("tierJudgment.requiredApprovals", 1.into()),
        ];
        assert_holds(&scenario.pull().await, &medium);
        let discovered = scenario.matching(Kind::Requests, |request| request.text("origin") == "discovery").await;
        assert!(discovered.is_empty(), "{discovered:?}");
    });
}
