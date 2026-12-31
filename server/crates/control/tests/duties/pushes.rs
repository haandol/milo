//! A person's push to a CodeCommit pull request in apply mode: its new head is held to two approvals by the next scheduled
//! pass, whatever happened to the push in between.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use control::{PassOptions, Status};
use control_testkit::{World, assert_holds, on_paused_clock, recorded, text_at};
use cstore::Role;
use ctx::Ctx;
use domain::{Code, fail};
use futures::FutureExt;
use jsjson::{Object, Value};
use runtime_client::Announce;
use store::Kind;

use crate::loop_steps::{EndlessReads, LoopSteps};
use crate::scenario::{MINUTE, Moment, REVIEWERS, Scenario, rule};

const EARLIER: &str = "whose new head an earlier read recorded, or whose hold was not written > ";

/// The recorded test after its first pass, which ticked the project and gave its pull request a rule of one approval, and
/// the moment a person pushed a new head right then.
async fn pushed(test: &str) -> Option<(Scenario, Moment)> {
    let scenario = Scenario::at(test).await?;
    scenario.passes(1).await;
    assert_eq!(scenario.required(), 1);
    let pushed = scenario.moment();
    scenario.push();
    Some((scenario, pushed))
}

#[test]
fn a_new_head_is_held_to_two_approvals_within_a_minute() {
    on_paused_clock(async || {
        for interval in [30_000, 120_000, 600_000] {
            let test = format!("within a minute, at a polling interval of {interval} ms");
            let Some((scenario, pushed)) = pushed(&test).await else { return };
            scenario.passes(1).await;
            scenario.assert_held_since(&pushed);
            scenario.assert_no_merge();
        }
    });
}

#[test]
fn the_rule_of_the_earlier_head_stands_only_until_the_next_pass() {
    on_paused_clock(async || {
        let test = "holds the rule in the dispatcher pass after the push; only until then the earlier count stands";
        let Some(scenario) = Scenario::at(test).await else { return };
        // The person pushed right before the pass, so Milo has not seen the head yet.
        assert_ne!(text_at(&scenario.pull().await, "remote.headSha"), scenario.shown().head_sha);
        assert_eq!(scenario.rule(), rule(1, &REVIEWERS));
        scenario.passes(1).await;
        assert_eq!(scenario.rule(), rule(2, &REVIEWERS));
        assert_holds(&scenario.pull().await, &[("tierJudgment", Value::Null)]);
    });
}

#[test]
fn a_new_head_is_held_by_the_next_pass_while_work_beside_the_busy_one_goes_on() {
    on_paused_clock(async || {
        let test =
            "holds the rule within a minute of a push right after a busy pass reconciled, while it still waits";
        let case = recorded().case(test);
        let call = case.call("dispatchPass", 0);
        let Some(mut world) = World::at(call, |all| all).await else { return };
        let reads = EndlessReads::of(&mut world);
        let scenario = Scenario::over(world, case, call).await;
        let (first, before) = (scenario.clock.now(), scenario.moment());
        // A scheduled pass of a deployment, which hands the work beside it over when it has to end.
        let pass = async |scheduled| {
            let announce: Announce = Arc::new(|_: &Ctx| async { Ok(()) }.boxed());
            let options =
                PassOptions { scheduled_at: Some(scheduled), announce: Some(announce), ..PassOptions::default() };
            assert_eq!(scenario.world.pass(options).await.expect("a pass that ends"), Status::Dispatched);
        };
        let push = async {
            reads.begun.passed().await;
            scenario.clock.pass(10_000).await;
            assert!(scenario.asked_since(&before, "pull") > 0, "the busy pass has not read the pull request");
            let pushed = scenario.moment();
            scenario.push();
            pushed
        };
        let ((), pushed) = tokio::join!(pass(first), push);
        assert!(pushed.at < scenario.clock.now(), "the busy pass ended before the push");
        assert_eq!(scenario.rule(), rule(1, &REVIEWERS));

        scenario.clock.until(first + MINUTE).await;
        pass(first + MINUTE).await;
        scenario.assert_held_since(&pushed);
        assert_holds(&scenario.pull().await, &[("tierJudgment", Value::Null)]);
    });
}

#[test]
fn a_pull_request_is_read_once_a_pass_between_its_project_s_ticks() {
    on_paused_clock(async || {
        for interval in [120_000, 600_000] {
            let case = recorded()
                .case(&format!("while the rest of its reconciliation keeps the polling interval of {interval} ms"));
            let call = case.call("dispatchPass", 0);
            let Some(mut world) = World::at(call, |all| all).await else { return };
            let steps = LoopSteps::of(&mut world);
            let scenario = Scenario::over(world, case, call).await;
            scenario.passes(1).await;
            let (ticked, moment) = (steps.counts(), scenario.moment());
            assert!(ticked.0 > 0 && ticked.1 > 0, "the project's tick skipped the pull request");

            scenario.passes(1).await;
            // Nothing moved: one read of the pull request, and nothing more before its project's tick.
            assert_eq!(scenario.asked_since(&moment, "pull"), 1);
            assert_eq!(steps.counts(), ticked);
            assert_eq!(scenario.required(), 1);
        }
    });
}

/// Fails unless Milo's record has the head the provider shows.
async fn assert_recorded(scenario: &Scenario) {
    assert_eq!(text_at(&scenario.pull().await, "remote.headSha"), scenario.shown().head_sha);
}

#[test]
fn a_head_that_a_member_s_refresh_recorded_is_held() {
    on_paused_clock(async || {
        let test = format!(
            "{EARLIER}is held to two approvals by the next scheduled pass when, after the push, a member refreshes"
        );
        let Some((scenario, pushed)) = pushed(&test).await else { return };
        let Scenario { admin, project_id, pull_id, .. } = &scenario;
        let delivery = &scenario.services.delivery;
        delivery.refresh(&scenario.ctx, admin, project_id, pull_id).await.expect("a refresh");
        assert_recorded(&scenario).await;
        scenario.passes(1).await;
        scenario.assert_held_since(&pushed);
        scenario.assert_no_merge();
    });
}

#[test]
fn a_head_that_a_refused_merge_recorded_is_held() {
    on_paused_clock(async || {
        let test = format!(
            "{EARLIER}is held to two approvals by the next scheduled pass when, after the push, an administrator asks"
        );
        let Some((scenario, pushed)) = pushed(&test).await else { return };
        let Scenario { admin, project_id, pull_id, .. } = &scenario;
        let merged = scenario.services.automation.merge(&scenario.ctx, admin, project_id, pull_id).await;
        assert_eq!(text_at(merged.expect("an answer").object(), "mergeState"), "blocked");
        assert_recorded(&scenario).await;
        scenario.passes(1).await;
        scenario.assert_held_since(&pushed);
        scenario.assert_no_merge();
    });
}

#[test]
fn a_head_pushed_between_a_tick_s_tier_processing_and_its_merge_is_held() {
    on_paused_clock(async || {
        let case =
            recorded().case(&format!("{EARLIER}is held by the next scheduled pass when the push lands between"));
        let call = case.call("dispatchPass", 0);
        let Some(mut world) = World::at(call, |all| all).await else { return };
        let steps = LoopSteps::of(&mut world);
        let scenario = Scenario::over(world, case, call).await;
        let (provider, remote_id) = (scenario.provider.clone(), scenario.remote_id.clone());
        steps.after_classify.set(move |()| {
            provider.push(&remote_id, "user:carol", None);
            Ok(())
        });
        // No time passes in the pass before the push.
        let pushed = scenario.moment();
        scenario.passes(1).await;
        steps.after_classify.clear();

        // The tick's merge recorded the person's head, which no tier processing saw.
        assert_eq!(steps.counts().0, 1);
        assert_recorded(&scenario).await;
        assert_eq!(scenario.required(), 1);
        scenario.passes(1).await;
        scenario.assert_held_since(&pushed);
        scenario.assert_no_merge();
    });
}

#[test]
fn a_hold_the_provider_refused_is_written_at_the_next_pass() {
    on_paused_clock(async || {
        let test = format!("{EARLIER}writes at the next scheduled pass a hold the provider refused once");
        let Some((scenario, pushed)) = pushed(&test).await else { return };
        let (provider, is_refused) = (scenario.provider.clone(), AtomicBool::new(false));
        scenario.source.on("requestReview").set(move |asked| {
            if is_refused.swap(true, Ordering::Relaxed) {
                return provider.answer(&asked);
            }
            fail(Code::ProviderUnavailable)
        });
        scenario.passes(1).await;
        // The refused write changed nothing, and nothing says that it was written.
        assert_eq!(scenario.asked_since(&pushed, "requestReview"), 1);
        assert_eq!(scenario.required(), 1);
        assert_ne!(text_at(&scenario.pull().await, "reviewRequest.headSha"), scenario.shown().head_sha);

        scenario.passes(1).await;
        assert_eq!(scenario.required(), 2);
        assert!(scenario.held_after(&pushed) <= 2 * MINUTE);
        scenario.assert_no_merge();
    });
}

#[test]
fn a_hold_whose_answer_was_lost_is_read_back_and_sent_once() {
    on_paused_clock(async || {
        let test =
            format!("{EARLIER}reads a hold whose answer was lost back at the next scheduled pass, sending it once");
        let Some((scenario, pushed)) = pushed(&test).await else { return };
        let (provider, source) = (scenario.provider.clone(), scenario.source.clone());
        scenario.source.on("requestReview").set(move |asked| {
            // The provider set the rule, but its answer and the read right after it were lost.
            provider.answer(&asked)?;
            let (provider, is_lost) = (provider.clone(), AtomicBool::new(false));
            source.on("reviewState").set(move |asked| {
                if is_lost.swap(true, Ordering::Relaxed) {
                    return provider.answer(&asked);
                }
                fail(Code::ProviderUnavailable)
            });
            fail(Code::OutcomeUnknown)
        });
        scenario.passes(1).await;
        let head = scenario.shown().head_sha;
        assert_eq!(scenario.required(), 2);
        assert_ne!(text_at(&scenario.pull().await, "reviewRequest.headSha"), head);
        let is_hold = |receipt: &Object| {
            text_at(receipt, "tierWrite.kind") == "review_request" && text_at(receipt, "tierWrite.headSha") == head
        };
        assert_eq!(scenario.receipts(is_hold).await, ["unknown"]);

        scenario.passes(1).await;
        assert_eq!(scenario.receipts(is_hold).await, ["confirmed"]);
        assert_eq!(text_at(&scenario.pull().await, "reviewRequest.headSha"), head);
        assert_eq!(scenario.asked_since(&pushed, "requestReview"), 1);
        scenario.assert_no_merge();
    });
}

#[test]
fn the_first_head_of_a_pull_request_milo_delivers_is_held() {
    on_paused_clock(async || {
        // The recorded test's own runs deliver a second pull request as its first pass ends, so this begins with the next.
        let case = recorded().case(&format!("{EARLIER}holds the first head of a pull request Milo delivers"));
        let Some(scenario) = Scenario::from(case, case.call("dispatchPass", 1)).await else { return };
        let delivered = scenario.one(Kind::Pulls, |pull| pull.text("id") != scenario.pull_id).await;
        let remote_id = text_at(&delivered, "remote.remoteId");
        assert_eq!(scenario.provider.rule(&remote_id), None);
        let moment = scenario.moment();
        let waited = moment.at - case.call("dispatchPass", 0).now_after;
        scenario.passes(1).await;
        assert_eq!(scenario.provider.rule(&remote_id).map(|rule| rule.required), Some(2));
        let held = scenario.ruled_after(&moment, &remote_id, |rule| rule.is_some_and(|rule| rule.required == 2));
        assert!(waited + held <= MINUTE, "held {} ms after its delivery", waited + held);
        scenario.assert_no_merge();
    });
}

/// The member whose run delivered the pull request becomes a viewer, and a person pushes a new head right then; the moment
/// of both and the head.
async fn pushed_after_demotion(scenario: &Scenario) -> (Moment, String) {
    let delivered = scenario.run(&scenario.pull().await.text("runId")).await;
    assert_eq!(delivered.actor_id, "dana");
    scenario.set_role("dana", Some(Role::Viewer)).await;
    let moment = scenario.moment();
    (moment, scenario.push())
}

#[test]
fn a_new_head_is_held_and_reviewed_after_its_delivering_member_became_a_viewer() {
    on_paused_clock(async || {
        for interval in [30_000, 600_000] {
            let test = format!(
                "in apply mode > is held to two approvals by the next scheduled pass when the member whose run delivered it \
                 was made a viewer, at a polling interval of {interval} ms"
            );
            let Some(scenario) = Scenario::at(&test).await else { return };
            scenario.passes(1).await;
            let (pushed, head) = pushed_after_demotion(&scenario).await;
            scenario.passes(1).await;
            scenario.assert_held_since(&pushed);
            // Its tier processing goes on under an administrator's authority: the new head is checked and reviewed.
            let tasks = scenario.tasks_of(&head).await;
            assert!(!tasks.is_empty(), "no task of the new head");
            assert!(tasks.iter().all(|task| task.text("actorId") != "dana"), "{tasks:?}");
            scenario.assert_no_merge();
        }
    });
}

#[test]
fn a_new_head_of_a_stopped_pull_request_is_held_without_a_review() {
    on_paused_clock(async || {
        for interval in [30_000, 600_000] {
            let test = format!(
                "holds the new head of a stopped pull request to two approvals by the next scheduled pass when the member \
                 whose run delivered it was made a viewer, at a polling interval of {interval} ms"
            );
            let Some(scenario) = Scenario::at(&test).await else { return };
            // Its request was cancelled before the first pass, which stops its review.
            let requests = scenario.list(Kind::Requests).await;
            assert!(requests.iter().all(|request| request.text("state") == "cancelled"));
            scenario.passes(1).await;
            assert_eq!(text_at(&scenario.pull().await, "tierJudgment.status"), "stopped");
            assert_eq!(scenario.required(), 1);

            let (pushed, head) = pushed_after_demotion(&scenario).await;
            scenario.passes(1).await;
            scenario.assert_held_since(&pushed);
            let stopped = [("tierJudgment.status", "stopped".into()), ("tierJudgment.headSha", (&head).into())];
            assert_holds(&scenario.pull().await, &stopped);
            assert_eq!(scenario.tasks_of(&head).await.len(), 0);

            scenario.passes(2).await;
            assert_eq!(scenario.required(), 2);
            scenario.assert_no_merge();
        }
    });
}
