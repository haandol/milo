//! Solo operation over scheduled passes: a project whose only administrator requested the change and is its only active
//! reviewer.

use control_testkit::{assert_holds, at, number_at, on_paused_clock, text_at};
use cstore::CiCheckStatus;
use jsjson::{arr, obj};
use projects::reviewer_id;
use rules::approval::{SOLO_ONE_APPROVAL, SOLO_OTHER_REVIEWER};
use store::Kind;

use crate::administrators::left_without_administrator;
use crate::scenario::{Scenario, reasons};

const ADMIN: &str = "user:admin";

/// Such a project's pull request that nobody reviewed yet, once it is judged. Its tier needs one approval on CodeCommit and
/// two on GitHub.
async fn alone(provider: &str, is_solo: bool) -> Option<Scenario> {
    let scenario = Scenario::at(&left_without_administrator(provider)).await?;
    scenario.reinstate_administrator().await;
    let delivering = scenario.run(&scenario.pull().await.text("runId")).await;
    let request_id = delivering.request_id.expect("the delivering request");
    scenario.set(Kind::Requests, &request_id, "initiatorId", "admin").await;
    for reviewer in scenario.list(Kind::Reviewers).await {
        scenario.set(Kind::Reviewers, &reviewer.text("id"), "status", "removed").await;
    }
    let (now, project_id) = (scenario.clock.now(), &scenario.project_id);
    let reviewer = obj! {
        "id" => reviewer_id(project_id, "admin"), "projectId" => project_id, "revision" => 0, "createdAt" => now,
        "updatedAt" => now, "userId" => "admin", "provider" => "github", "identity" => ADMIN,
        "displayName" => "admin", "commitEmails" => arr!["admin@example.test"], "status" => "active",
    };
    scenario.put(Kind::Reviewers, reviewer).await;
    if is_solo {
        let solo = obj! { "enabled" => true, "changedBy" => "admin", "changedAt" => now };
        scenario.set(Kind::Projects, project_id, "soloOperation", solo).await;
    }
    scenario.provider.clear_reviews(&scenario.remote_id);
    scenario.reconcile_until_judged().await;
    Some(scenario)
}

/// Lets the required check pass, which leaves only approvals to hold the merge.
async fn check_passes(scenario: &Scenario) {
    scenario.show_check(CiCheckStatus::Passed);
    scenario.reconcile(4).await;
    scenario.assert_no_merge();
}

#[test]
fn a_medium_pull_request_merges_on_the_only_reviewer_s_own_approval_of_its_head() {
    on_paused_clock(async || {
        let Some(scenario) = alone("CodeCommit", true).await else { return };
        assert_eq!(number_at(&scenario.pull().await, "tierJudgment.requiredApprovals"), 1);
        // An approval of an earlier head never counts.
        scenario.provider.approve_commit(&scenario.remote_id, ADMIN, &"0".repeat(40));
        check_passes(&scenario).await;
        assert_holds(&scenario.pull().await, &[("approvals.soloOperation.applies", true.into())]);
        scenario.approve(ADMIN);
        scenario.reconcile_until_merged().await;
    });
}

#[test]
fn the_requester_s_own_approval_never_merges_without_solo_operation() {
    on_paused_clock(async || {
        let Some(scenario) = alone("CodeCommit", false).await else { return };
        scenario.approve(ADMIN);
        check_passes(&scenario).await;
        let pull = scenario.pull().await;
        assert_eq!(text_at(&pull, "mergeState"), "reviewer_shortage", "{}", reasons(&pull));
        assert!(at(&pull, "approvals.soloOperation").is_nullish());
    });
}

#[test]
fn a_high_pull_request_waits_under_solo_operation_and_says_why() {
    on_paused_clock(async || {
        let Some(scenario) = alone("GitHub", true).await else { return };
        assert_eq!(number_at(&scenario.pull().await, "tierJudgment.requiredApprovals"), 2);
        scenario.approve(ADMIN);
        check_passes(&scenario).await;
        let pull = scenario.pull().await;
        assert_eq!(text_at(&pull, "mergeState"), "reviewer_shortage", "{}", reasons(&pull));
        assert!(reasons(&pull).contains(SOLO_ONE_APPROVAL), "{}", reasons(&pull));
    });
}

#[test]
fn solo_operation_stops_applying_once_a_second_reviewer_is_active() {
    on_paused_clock(async || {
        let Some(scenario) = alone("CodeCommit", true).await else { return };
        let alice = scenario.one(Kind::Reviewers, |reviewer| reviewer.text("userId") == "alice").await;
        scenario.set(Kind::Reviewers, &alice.text("id"), "status", "active").await;
        scenario.approve(ADMIN);
        check_passes(&scenario).await;
        let shown = [
            ("approvals.soloOperation.applies", false.into()),
            ("approvals.soloOperation.reason", SOLO_OTHER_REVIEWER.into()),
        ];
        assert_holds(&scenario.pull().await, &shown);
        // The second reviewer's approval merges it as always; the notice holds nothing back.
        scenario.approve("user:alice");
        scenario.reconcile_until_merged().await;
    });
}
