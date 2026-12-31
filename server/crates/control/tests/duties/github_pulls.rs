//! What scheduled passes write on GitHub pull requests beside approvals and merges: the tier they display, and the request
//! to run a failed required check again.

use control_testkit::{assert_holds, on_paused_clock, text_at};
use jsjson::Value;

use crate::scenario::Scenario;

/// The labels Milo keeps on the pull request.
fn tier_labels(scenario: &Scenario) -> Vec<String> {
    let mut labels = scenario.shown().labels;
    labels.retain(|label| label.starts_with("milo:"));
    labels
}

#[test]
fn a_displayed_tier_is_withdrawn_once_a_rubric_change_voids_it() {
    on_paused_clock(async || {
        let test = "has its tier label withdrawn and its comment say no tier applies by the next scheduled pass";
        let Some(scenario) = Scenario::at(test).await else { return };
        assert_eq!(text_at(&scenario.pull().await, "tierJudgment.tier"), "low");
        scenario.passes(1).await;
        assert_eq!(tier_labels(&scenario), ["milo:review-low"]);
        scenario.pause_policy().await;
        let paused = scenario.moment();
        scenario.passes(1).await;
        assert_eq!(tier_labels(&scenario), [""; 0]);
        let withdrawn = [("tierLabel", Value::Null), ("tierComment.shows", false.into())];
        assert_holds(&scenario.pull().await, &withdrawn);
        let comment = scenario.provider.comment(&scenario.remote_id);
        assert!(!comment.contains("milo:review-low"), "{comment}");
        assert_eq!(scenario.asked_since(&paused, "upsertTierComment"), 1);
        // Later passes write nothing more before the project's tick reviews it again.
        scenario.passes(3).await;
        assert_eq!(scenario.asked_since(&paused, "upsertTierComment"), 1);
        assert_eq!(tier_labels(&scenario), [""; 0]);
    });
}

#[test]
fn a_failed_required_check_is_run_again_once_for_its_head() {
    on_paused_clock(async || {
        let test = "has its failed required CI run again once for its head by the scheduled passes";
        let Some(scenario) = Scenario::at(test).await else { return };
        let delivered = scenario.run(&scenario.pull().await.text("runId")).await;
        assert_eq!(delivered.actor_id, "dana");
        let began = scenario.moment();
        scenario.passes(5).await;
        assert_eq!(scenario.asked_since(&began, "rerunChecks"), 1);
        assert_eq!(text_at(&scenario.pull().await, "ciRerun.headSha"), scenario.shown().head_sha);
    });
}
