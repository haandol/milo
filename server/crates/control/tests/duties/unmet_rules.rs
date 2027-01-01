//! The approval rule of a CodeCommit pull request in apply mode that no project reviewer qualifies for and that had no rule
//! of Milo's before.

use control_testkit::{assert_holds, on_paused_clock, text_at};

use crate::scenario::{Scenario, reasons, rule};

/// The recorded project's administrator, who requested the change.
const REQUESTER: &str = "user:admin";

#[test]
fn a_rule_that_nobody_can_meet_becomes_the_tier_s_once_a_reviewer_qualifies() {
    on_paused_clock(async || {
        let test = "keeps them until judged again when an administrator pauses the active revision";
        let Some(scenario) = Scenario::at(test).await else { return };
        scenario.passes(1).await;
        assert_eq!(scenario.rule(), None);
        scenario.set_reviewer("admin", Some("admin"), &[]).await;
        for reviewer in ["alice", "bob"] {
            scenario.set_reviewer(reviewer, None, &[]).await;
        }
        scenario.passes(1).await;
        scenario.until_judged().await;
        assert_eq!(text_at(&scenario.pull().await, "tierJudgment.tier"), "low");

        // The tier needs one approval now; the rule asks the one reviewer there is for two.
        scenario.raise("medium").await;
        let unmet = rule(2, &[REQUESTER]);
        assert_eq!(scenario.rule(), unmet);
        scenario.passes(2).await;
        assert_eq!(scenario.rule(), unmet);
        let waiting = scenario.pull().await;
        assert_eq!(text_at(&waiting, "mergeState"), "reviewer_shortage", "{}", reasons(&waiting));

        scenario.set_reviewer("alice", Some("alice"), &[]).await;
        scenario.until_judged().await;
        let judged = [("tierJudgment.tier", "medium".into()), ("tierJudgment.requiredApprovals", 1.into())];
        assert_holds(&scenario.pull().await, &judged);
        assert_eq!(scenario.rule(), rule(1, &["user:alice"]));
        scenario.assert_no_merge();
    });
}
