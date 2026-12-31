//! Pull requests that a person closed on the provider, and may reopen or merge there.

use control_testkit::{assert_holds, number_at, on_paused_clock, text_at};
use cstore::RemotePullState;
use jsjson::{Object, Value, arr, obj};

use crate::administrators::{ADMINISTERED, absences};
use crate::scenario::{REVIEWERS, Scenario, reasons, rule};

const NOT_OPEN: &str = "열린 PR이 아닙니다.";

/// Fails unless the record of the pull request shows it closed, and nothing else that holds its merge.
#[track_caller]
fn assert_shows_closed(pull: &Object) {
    let closed = [
        ("remote.state", "closed".into()),
        ("mergeState", "not_requested".into()),
        ("mergeReasons", arr![NOT_OPEN]),
    ];
    assert_holds(pull, &closed);
}

/// Fails unless the pull request shows only a person's merge, made while these approvals were required and given.
fn assert_shows_merge(pull: &Object, required: Value, approved: Value) {
    let by_person = obj! { "by" => "person", "required" => required, "approved" => approved };
    let merged = [
        ("remote.state", "merged".into()),
        ("mergeState", "merged".into()),
        ("mergeReasons", arr![]),
        ("mergedBy", by_person.into()),
    ];
    assert_holds(pull, &merged);
}

#[test]
fn a_closed_pull_request_shows_only_that_it_is_not_open() {
    on_paused_clock(async || {
        for (provider, is_administered) in ADMINISTERED {
            println!("{provider}, administered: {is_administered}");
            let test = format!(
                "shows on {provider} only that a pull request a person closed is not open, also once an administrator \
                 is back, with an enabled administrator: {is_administered}"
            );
            let Some(scenario) = Scenario::at(&test).await else { return };
            assert_eq!(scenario.administrator().await.is_some(), is_administered);
            scenario.reconcile_until_judged_again().await;
            let waiting = scenario.pull().await;
            assert_eq!(absences(&waiting) > 0, !is_administered, "{}", reasons(&waiting));

            scenario.show(|pull| pull.state = RemotePullState::Closed);
            scenario.reconcile(2).await;
            assert_shows_closed(&scenario.pull().await);
            if !is_administered {
                scenario.reinstate_administrator().await;
                assert!(scenario.administrator().await.is_some());
            }
            scenario.reconcile(3).await;
            assert_shows_closed(&scenario.pull().await);
            scenario.assert_no_merge();
        }
    });
}

#[test]
fn a_closed_codecommit_pull_request_is_read_no_more() {
    on_paused_clock(async || {
        let test = "is read no more by the scheduled passes and its project’s ticks once Milo records it closed";
        let Some(scenario) = Scenario::at(test).await else { return };
        scenario.passes(1).await;
        scenario.show(|pull| pull.state = RemotePullState::Closed);
        scenario.passes(1).await;
        let closed = scenario.pull().await;
        assert_holds(&closed, &[("remote.state", "closed".into()), ("mergeState", "not_requested".into())]);
        let moment = scenario.moment();
        // Past its project's next tick.
        scenario.passes(11).await;
        assert_eq!(scenario.asked_since(&moment, "pull"), 0);
        scenario.assert_nothing_written_since(&moment);
        assert_eq!(scenario.pull().await, closed);
        assert_eq!(scenario.rule(), rule(1, &REVIEWERS));
    });
}

const ON_GITHUB: &str = "a Milo pull request a person closed on the provider and reopened > ";

/// The recorded test of a GitHub pull request that needs two approvals once judged, and that a person then closed.
async fn closed_on_github(test: &str) -> Option<Scenario> {
    let scenario = Scenario::at(&format!("{ON_GITHUB}{test}")).await?;
    scenario.reconcile_until_judged().await;
    assert_eq!(number_at(&scenario.pull().await, "tierJudgment.requiredApprovals"), 2);
    scenario.show(|pull| pull.state = RemotePullState::Closed);
    scenario.reconcile(2).await;
    assert_shows_closed(&scenario.pull().await);
    Some(scenario)
}

#[test]
fn a_closed_github_pull_request_is_read_at_each_tick_and_nothing_is_written() {
    on_paused_clock(async || {
        let test = "reads it on GitHub at every tick of its project, writing nothing while it stays closed";
        let Some(scenario) = closed_on_github(test).await else { return };
        let moment = scenario.moment();
        scenario.reconcile(3).await;
        assert!(scenario.asked_since(&moment, "pull") >= 3);
        scenario.assert_nothing_written_since(&moment);
        assert_shows_closed(&scenario.pull().await);
    });
}

#[test]
fn a_reopened_github_pull_request_is_judged_again_and_its_merge_recorded() {
    on_paused_clock(async || {
        let test =
            "returns to reconciliation on GitHub, showing it open again, and records the merge a person made";
        let Some(scenario) = closed_on_github(test).await else { return };
        scenario.show(|pull| pull.state = RemotePullState::Open);
        // A member who reads it sees it open at once, without the reason that it was not.
        let delivery = &scenario.services.delivery;
        let refreshed =
            delivery.refresh(&scenario.ctx, &scenario.admin, &scenario.project_id, &scenario.pull_id).await;
        let open =
            [("remote.state", "open".into()), ("mergeState", "not_requested".into()), ("mergeReasons", arr![])];
        assert_holds(refreshed.expect("the pull request").object(), &open);
        scenario.reconcile(1).await;
        let reopened = scenario.pull().await;
        assert_eq!(text_at(&reopened, "remote.state"), "open");
        assert!(!reasons(&reopened).contains(NOT_OPEN), "{}", reasons(&reopened));

        // Its project's ticks review it again, as any open pull request.
        scenario.reconcile_until_judged().await;
        let judged = scenario.pull().await;
        assert_holds(&judged, &[("tierJudgment.requiredApprovals", 2.into())]);
        assert!(!reasons(&judged).contains(NOT_OPEN), "{}", reasons(&judged));

        // One approval short of the tier's, a person merges it on the provider.
        scenario.approve("user:alice");
        scenario.show(|pull| pull.state = RemotePullState::Merged);
        scenario.reconcile(2).await;
        assert_shows_merge(&scenario.pull().await, 2.into(), 1.into());
        scenario.assert_no_merge();
    });
}

#[test]
fn a_pull_request_reopened_and_merged_between_two_ticks_is_a_person_s_merge() {
    on_paused_clock(async || {
        let test = "records as a person merge on GitHub a pull request reopened and merged between two ticks";
        let Some(scenario) = closed_on_github(test).await else { return };
        scenario.show(|pull| pull.state = RemotePullState::Merged);
        scenario.reconcile(1).await;
        // Its judgment went as it closed, so the merge is of a head that no tier judged.
        assert_shows_merge(&scenario.pull().await, Value::Null, Value::Null);
        scenario.assert_no_merge();
    });
}
