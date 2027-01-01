//! The installation's daily token cap holds back the work that no ticket orders too.

use control_testkit::{on_paused_clock, text_at};
use store::Kind;

use crate::scene::Scene;

#[test]
fn a_pattern_review_waits_at_the_daily_cap_until_that_use_is_a_day_old() {
    on_paused_clock(async || {
        let test = "goes to the pattern review while the read of the request ticket fails, which changes nothing of that \
                    request";
        let Some(scene) = Scene::at(test, 10).await else { return };
        scene.answer_source_of(scene.case);
        scene.runner.hold();
        let is_waiting = |run: &_| text_at(run, "kind") == "review" && text_at(run, "status") == "queued";
        let review = scene.one(Kind::Runs, is_waiting).await;
        let baseline = scene.one(Kind::Runs, |run| text_at(run, "kind") == "baseline").await;
        scene.spend(&baseline.text("id"), 400_000_000).await;
        scene.announce().await;
        scene.assert_still_queued(&review).await;
        assert_eq!(scene.conductors.started(), []);
        scene.clock.pass(24 * 60 * 60_000 + 1).await;
        scene.announce().await;
        scene.assert_started(&review.text("id")).await;
    });
}
