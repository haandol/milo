//! The pull request of an apply-mode project that has no administrator who may act, so that Milo does nothing to it under
//! one, and a person's merge of it.

use control_testkit::{assert_holds, number_at, on_paused_clock, text_at};
use cstore::{CiCheckStatus, RemotePullState};
use jsjson::{Object, arr, obj};
use store::Kind;

use crate::scenario::{Scenario, reasons};

/// Says that no administrator of the project may act.
const ABSENT: &str = "활성 프로젝트 관리자가 없어";

/// The two pull requests: one on GitHub that alice and bob review, and one on CodeCommit whose tier needs one approval,
/// alice's.
pub const PROVIDERS: [(&str, &[&str]); 2] =
    [("GitHub", &["user:alice", "user:bob"]), ("CodeCommit", &["user:alice"])];

/// Each provider without and with an administrator who may act.
pub const ADMINISTERED: [(&str, bool); 4] =
    [("GitHub", false), ("GitHub", true), ("CodeCommit", false), ("CodeCommit", true)];

/// How many of the reasons why Milo does not merge the pull request say that no administrator may act.
pub fn absences(pull: &Object) -> usize {
    reasons(pull).lines().filter(|reason| reason.contains(ABSENT)).count()
}

impl Scenario {
    /// Fails unless the pull request waits for an administrator to merge as, and says so once.
    async fn assert_waits_for_administrator(&self) {
        let pull = self.pull().await;
        assert_eq!(text_at(&pull, "mergeState"), "blocked");
        assert_eq!(absences(&pull), 1, "{}", reasons(&pull));
        self.assert_no_merge();
    }

    /// Reconciles the pull request as its project's ticks do when its judgment may be voided first: past the change that
    /// voids it, and until it is judged again.
    pub async fn reconcile_until_judged_again(&self) {
        self.reconcile(3).await;
        self.reconcile_until_judged().await;
    }
}

/// The recorded test of a project whose only administrator made themselves a contributor.
pub fn left_without_administrator(provider: &str) -> String {
    format!(
        "shows on {provider} that Milo neither re-runs, repairs nor merges it, and merges it once an administrator is \
         back"
    )
}

#[test]
fn nothing_is_run_again_repaired_or_merged_until_an_administrator_is_back() {
    on_paused_clock(async || {
        for (provider, approvers) in PROVIDERS {
            println!("{provider}");
            let test = left_without_administrator(provider);
            let Some(scenario) = Scenario::at(&test).await else { return };
            assert!(scenario.administrator().await.is_none());
            scenario.reconcile_until_judged().await;
            approvers.iter().for_each(|approver| scenario.approve(approver));
            let began = scenario.moment();
            scenario.show_check(CiCheckStatus::Failed);
            scenario.reconcile(3).await;
            scenario.assert_waits_for_administrator().await;
            assert_eq!(scenario.asked_since(&began, "rerunChecks"), 0);
            let repairs = scenario.matching(Kind::Runs, |run| run.text("kind") == "pull_repair").await;
            assert!(repairs.is_empty(), "{repairs:?}");

            // Every merge condition holds once the check passes; Milo still has no administrator to merge as.
            scenario.show_check(CiCheckStatus::Passed);
            scenario.reconcile(2).await;
            scenario.assert_waits_for_administrator().await;

            // The next reconciliation after an operator reinstates them drops the reason, and Milo merges once.
            scenario.reinstate_administrator().await;
            scenario.reconcile(1).await;
            assert_eq!(absences(&scenario.pull().await), 0);
            scenario.reconcile_until_merged().await;
            assert_eq!(absences(&scenario.pull().await), 0);
        }
    });
}

#[test]
fn a_person_s_merge_before_the_approvals_is_all_that_is_shown() {
    on_paused_clock(async || {
        for (provider, is_administered) in ADMINISTERED {
            println!("{provider}, administered: {is_administered}");
            let test = format!(
                "shows on {provider} only the merge a person made on the provider before the tier approvals, with an \
                 enabled administrator: {is_administered}"
            );
            let Some(scenario) = Scenario::at(&test).await else { return };
            assert_eq!(scenario.administrator().await.is_some(), is_administered);
            scenario.reconcile_until_judged_again().await;
            scenario.reconcile(2).await;
            let waiting = scenario.pull().await;
            let required = number_at(&waiting, "tierJudgment.requiredApprovals");
            assert!(required > 0);
            assert_ne!(text_at(&waiting, "mergeState"), "merged");
            assert_ne!(reasons(&waiting), "");
            assert_eq!(absences(&waiting) > 0, !is_administered, "{}", reasons(&waiting));

            // One approval short of the tier's, a person merges it on the provider.
            if required > 1 {
                scenario.approve("user:alice");
            }
            scenario.show(|pull| pull.state = RemotePullState::Merged);
            scenario.reconcile(2).await;
            let by_person = obj! { "by" => "person", "required" => required, "approved" => required - 1 };
            let merged =
                [("mergeState", "merged".into()), ("mergeReasons", arr![]), ("mergedBy", by_person.into())];
            assert_holds(&scenario.pull().await, &merged);
            // Later passes keep it that way.
            scenario.reconcile(2).await;
            assert_holds(&scenario.pull().await, &merged);
            scenario.assert_no_merge();
        }
    });
}
