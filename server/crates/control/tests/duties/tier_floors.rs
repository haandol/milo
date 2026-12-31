//! A change of a CodeCommit pull request's tier floor that was recorded while its tier processing could not read the
//! provider: the next scheduled pass brings it to the approval rule.

use std::sync::atomic::{AtomicUsize, Ordering};

use base::Error;
use control_testkit::{assert_holds, at, on_paused_clock, text_at};
use jsjson::{Object, Value};

use crate::provider::Rule;
use crate::scenario::{MINUTE, REVIEWERS, Scenario, rule};

const UNREADABLE: &str =
    "whose tier floor change was recorded while its tier processing could not read the provider > ";

enum Change {
    Raise,
    Withdrawal,
}

impl Scenario {
    /// Changes the tier floor as the administrator does while the provider answers the change's own read of the pull
    /// request and fails the next one, the tier processing's; answers the pull request.
    async fn change_floor_unprocessed(&self, change: Change) -> Object {
        let (provider, reads) = (self.provider.clone(), AtomicUsize::new(0));
        let before = self.moment();
        self.source.on("pull").set(move |asked| {
            if reads.fetch_add(1, Ordering::Relaxed) == 1 {
                return Err(Error::msg("unavailable"));
            }
            provider.answer(&asked)
        });
        let changed = match change {
            Change::Raise => self.raise("high").await,
            Change::Withdrawal => {
                let automation = &self.services.automation;
                let withdrawn = automation.withdraw(&self.ctx, &self.admin, &self.project_id, &self.pull_id).await;
                withdrawn.expect("the withdrawal").object().clone()
            }
        };
        self.provider.serve(&self.source, "pull");
        assert_eq!(self.asked_since(&before, "pull"), 2);
        changed
    }

    /// Runs the scheduled passes past the project's next tick, which write no rule while the judgment stands as it was
    /// answered.
    async fn assert_settled(&self, answered: &Object) {
        let (settled, kept) = (self.moment(), self.rule());
        self.passes(11).await;
        assert_eq!(self.asked_since(&settled, "requestReview"), 0);
        assert_eq!(self.rule(), kept);
        assert_eq!(at(&self.pull().await, "tierJudgment"), at(answered, "tierJudgment"));
        self.assert_no_merge();
    }
}

#[test]
fn a_raise_reaches_the_rule_once_by_the_next_pass() {
    on_paused_clock(async || {
        for (tier, earlier) in [("medium", rule(1, &REVIEWERS)), ("low", None)] {
            let test = format!("by the next scheduled pass after a raise of a head judged {tier} to high");
            let Some(scenario) = Scenario::at(&test).await else { return };
            scenario.passes(1).await;
            assert_eq!(scenario.rule(), earlier);
            let raised = scenario.moment();
            let answered = scenario.change_floor_unprocessed(Change::Raise).await;
            let high = [
                ("tierFloor.tier", "high".into()),
                ("tierFloor.actorId", "admin".into()),
                ("tierJudgment.status", "judged".into()),
                ("tierJudgment.tier", "high".into()),
                ("tierJudgment.requiredApprovals", 2.into()),
            ];
            assert_holds(&answered, &high);
            // Recorded and answered, the raise has not reached the provider's rule yet.
            assert_eq!(scenario.rule(), earlier);

            scenario.passes(1).await;
            scenario.assert_held_since(&raised);
            assert_eq!(scenario.asked_since(&raised, "requestReview"), 1);
            let requested = [
                ("reviewRequest.headSha", scenario.shown().head_sha.into()),
                ("reviewRequest.tier", "high".into()),
                ("reviewRequest.identities", REVIEWERS.into()),
                ("providerReview.identities", REVIEWERS.into()),
                ("providerReview.required", 2.into()),
            ];
            assert_holds(&scenario.pull().await, &requested);
            scenario.assert_settled(&answered).await;
        }
    });
}

#[test]
fn a_withdrawal_removes_the_rule_once_by_the_next_pass() {
    on_paused_clock(async || {
        let test = format!("{UNREADABLE}leaves a head judged low again without an approval rule");
        let Some(scenario) = Scenario::at(&test).await else { return };
        assert_eq!(text_at(&scenario.pull().await, "tierFloor.tier"), "high");
        scenario.passes(1).await;
        assert_eq!(scenario.rule(), rule(2, &REVIEWERS));
        let withdrawn = scenario.moment();
        let answered = scenario.change_floor_unprocessed(Change::Withdrawal).await;
        let low = [
            ("tierFloor", Value::Null),
            ("tierJudgment.status", "judged".into()),
            ("tierJudgment.tier", "low".into()),
            ("tierJudgment.requiredApprovals", 0.into()),
        ];
        assert_holds(&answered, &low);
        // Recorded and answered, the withdrawal has not reached the provider's rule yet.
        assert_eq!(scenario.rule(), rule(2, &REVIEWERS));

        scenario.passes(1).await;
        assert_eq!(scenario.rule(), None);
        let is_removed = |rule: Option<&Rule>| rule.is_none();
        assert!(scenario.ruled_after(&withdrawn, &scenario.remote_id, is_removed) <= MINUTE);
        assert_eq!(scenario.asked_since(&withdrawn, "requestReview"), 1);
        let removed = [
            ("reviewRequest", Value::Null),
            ("providerReview", Value::Null),
            ("ruleFreeHeadSha", scenario.shown().head_sha.into()),
        ];
        assert_holds(&scenario.pull().await, &removed);
        scenario.assert_settled(&answered).await;
    });
}
