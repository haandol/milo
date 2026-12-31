//! The reviewers that a pull request's approval rule names, and the pull requests nobody may review or work on.

use control_testkit::{World, assert_holds, at, on_paused_clock, recorded, text_at};
use cstore::{CiCheckStatus, RemotePullState, Role};
use jsjson::arr;

use crate::loop_steps::LoopSteps;
use crate::provider::Rule;
use crate::scenario::{MINUTE, REVIEWERS, Scenario, reasons, rule};

const ALL_THREE: [&str; 3] = ["user:alice", "user:bob", "user:carol"];

/// How a reviewer stops qualifying.
#[derive(Clone, Copy)]
enum Removal {
    Registration,
    Membership,
}

impl Removal {
    fn text(self) -> &'static str {
        match self {
            Removal::Registration => "has their reviewer registration removed",
            Removal::Membership => "leaves the project",
        }
    }
}

impl Scenario {
    async fn remove(&self, user_id: &str, removal: Removal) {
        match removal {
            Removal::Registration => self.set_reviewer(user_id, None, &[]).await,
            Removal::Membership => self.set_role(user_id, None).await,
        }
    }
}

/// The approvals that the tier requires.
fn approvals(tier: &str) -> i64 {
    if tier == "high" { 2 } else { 1 }
}

/// The recorded test once carol joined as a third reviewer and the first scheduled pass gave the head, judged at the tier,
/// a rule with all three.
async fn judged_with_three(test: &str, tier: &str) -> Option<Scenario> {
    let scenario = Scenario::at(test).await?;
    scenario.passes(1).await;
    let judged = [("tierJudgment.status", "judged".into()), ("tierJudgment.tier", tier.into())];
    assert_holds(&scenario.pull().await, &judged);
    assert_eq!(scenario.rule(), rule(approvals(tier), &ALL_THREE));
    Some(scenario)
}

#[test]
fn a_rule_names_only_the_reviewers_who_still_qualify() {
    on_paused_clock(async || {
        for tier in ["high", "medium"] {
            for removal in [Removal::Registration, Removal::Membership] {
                println!("{tier}: {}", removal.text());
                let test = format!(
                    "at two approvals until judged again, for a head judged {tier} once a reviewer {}",
                    removal.text()
                );
                let Some(scenario) = judged_with_three(&test, tier).await else { return };
                let removed = scenario.moment();
                scenario.remove("carol", removal).await;
                scenario.passes(1).await;
                assert_eq!(scenario.rule(), rule(2, &REVIEWERS));
                let left = |rule: Option<&Rule>| rule.is_some_and(|rule| rule.members == REVIEWERS);
                assert!(scenario.ruled_after(&removed, &scenario.remote_id, left) <= MINUTE);

                scenario.assert_ruled_until_judged(rule(2, &REVIEWERS)).await;
                assert_eq!(text_at(&scenario.pull().await, "tierJudgment.tier"), tier);
                assert_eq!(scenario.rule(), rule(approvals(tier), &REVIEWERS));
                scenario.assert_no_merge();
            }
        }
    });
}

#[test]
fn a_rule_keeps_no_reviewer_who_stopped_qualifying_when_too_few_are_left() {
    on_paused_clock(async || {
        let test = "leaves no reviewer who stopped qualifying in the rule of a head judged high once only one";
        let Some(scenario) = judged_with_three(test, "high").await else { return };
        scenario.remove("carol", Removal::Registration).await;
        scenario.remove("bob", Removal::Membership).await;
        scenario.passes(1).await;
        let alice = rule(2, &["user:alice"]);
        assert_eq!(scenario.rule(), alice);
        scenario.assert_ruled_until_judged(alice.clone()).await;
        let judged = scenario.pull().await;
        assert_eq!(text_at(&judged, "tierJudgment.tier"), "high");
        assert_eq!(scenario.rule(), alice);
        let shortage = "자격 리뷰어가 1명으로 필요 승인 2명보다 적습니다.";
        assert!(reasons(&judged).contains(shortage), "{}", reasons(&judged));
        scenario.assert_no_merge();
    });
}

#[test]
fn no_rule_is_written_when_a_member_who_reviews_nothing_joins() {
    on_paused_clock(async || {
        let test = "writes no rule for a head judged high when a member who reviews nothing joins";
        let Some(scenario) = judged_with_three(test, "high").await else { return };
        let joined = scenario.moment();
        scenario.add_user("dave").await;
        scenario.set_role("dave", Some(Role::Viewer)).await;
        assert!(scenario.until_judged().await.len() > 1, "the head was judged again at once");
        assert_eq!(text_at(&scenario.pull().await, "tierJudgment.tier"), "high");
        assert_eq!(scenario.asked_since(&joined, "requestReview"), 0);
        assert_eq!(scenario.rule(), rule(2, &ALL_THREE));
        scenario.assert_no_merge();
    });
}

#[test]
fn a_head_that_no_reviewer_qualifies_for_keeps_its_rule_between_ticks() {
    on_paused_clock(async || {
        let case =
            recorded().case("keeps the earlier rule through the scheduled passes before its project’s next tick");
        let call = case.call("dispatchPass", 0);
        let Some(mut world) = World::at(call, |all| all).await else { return };
        let steps = LoopSteps::of(&mut world);
        let scenario = Scenario::over(world, case, call).await;
        scenario.passes(1).await;
        // Both active reviewers push a commit: neither qualifies for the new head.
        for name in ["alice", "bob"] {
            let (identity, email) = (format!("user:{name}"), format!("{name}@example.test"));
            scenario.provider.push(&scenario.remote_id, &identity, Some(&email));
        }
        scenario.show(|pull| pull.checks.iter_mut().for_each(|check| check.status = CiCheckStatus::Pending));
        let head = scenario.shown().head_sha;
        scenario.passes(1).await;
        scenario.until_judged().await;
        let judged = scenario.pull().await;
        let expected = [
            ("remote.headSha", (&head).into()),
            ("tierJudgment.tier", "medium".into()),
            ("tierJudgment.requiredApprovals", 1.into()),
            ("reviewRequest.headSha", (&head).into()),
            ("reviewRequest.tier", "high".into()),
            ("providerReview.identities", REVIEWERS.into()),
            ("providerReview.required", 2.into()),
            ("approvals.headSha", (&head).into()),
            ("approvals.eligible", arr![]),
            ("mergeState", "reviewer_shortage".into()),
        ];
        assert_holds(&judged, &expected);
        // The rule that held the head before its judgment stays: nobody qualifies for a rule of the judgment.
        assert_eq!(scenario.rule(), rule(2, &REVIEWERS));

        let (moment, (classified, _)) = (scenario.moment(), steps.counts());
        scenario.passes(5).await;
        assert_eq!(steps.counts().0, classified, "the loop processed the tier between the project's ticks");
        assert_eq!(scenario.asked_since(&moment, "pull"), 5);
        assert_eq!(scenario.asked_since(&moment, "reviewState"), 0);
        assert_eq!(scenario.asked_since(&moment, "requestReview"), 0);
        assert_eq!(scenario.rule(), rule(2, &REVIEWERS));
        assert_eq!(at(&scenario.pull().await, "tierJudgment"), at(&judged, "tierJudgment"));
        scenario.assert_no_merge();
    });
}

const STEPPED_DOWN: &str = "whose delivering administrator stepped down > ";
const NOBODY: &str = "처리할 권한이 있는 구성원이 없어";

/// The recorded test whose administrator delivered the pull request and then stepped down, which left the project without
/// one.
async fn stepped_down(test: &str) -> Option<Scenario> {
    let scenario = Scenario::at(&format!("{STEPPED_DOWN}{test}")).await?;
    let delivered = scenario.run(&scenario.pull().await.text("runId")).await;
    assert_eq!(delivered.actor_id, scenario.admin.id);
    assert_eq!(scenario.administrator().await.map(|user| user.id), None);
    Some(scenario)
}

#[test]
fn the_rule_follows_the_tier_the_assignee_raised() {
    on_paused_clock(async || {
        // The recorded test's raise and the hold it brought came before its pass.
        let Some(scenario) = stepped_down("raises the CodeCommit rule to the tier its assignee raised it to").await
        else {
            return;
        };
        let raised = scenario.pull().await;
        assert_holds(&raised, &[("tierFloor.tier", "high".into()), ("tierFloor.actorId", "dana".into())]);
        assert!(!reasons(&raised).contains(NOBODY), "{}", reasons(&raised));
        assert_eq!(scenario.rule(), rule(2, &REVIEWERS));
        for _ in 0..15 {
            if scenario.is_judged().await {
                break;
            }
            assert_eq!(scenario.required(), 2);
            // The review the raise queued runs, then the next scheduled pass judges the head.
            scenario.work().await;
            scenario.passes(1).await;
        }
        let judged = [
            ("tierJudgment.status", "judged".into()),
            ("tierJudgment.tier", "high".into()),
            ("tierJudgment.requiredApprovals", 2.into()),
        ];
        assert_holds(&scenario.pull().await, &judged);
        assert_eq!(scenario.rule(), rule(2, &REVIEWERS));
        scenario.assert_no_merge();
    });
}

#[test]
fn a_person_s_head_is_held_and_their_merge_recorded_without_an_administrator() {
    on_paused_clock(async || {
        let Some(scenario) = stepped_down("holds a person's new head to two approvals").await else { return };
        scenario.passes(1).await;
        let pushed = scenario.moment();
        let head = scenario.push();
        scenario.passes(1).await;
        scenario.assert_held_since(&pushed);
        let held = scenario.pull().await;
        assert_eq!(text_at(&held, "remote.headSha"), head);
        assert!(!reasons(&held).contains(NOBODY), "{}", reasons(&held));

        // The head is checked and reviewed under its requester's authority; the hold stays until it is judged.
        scenario.assert_ruled_until_judged(rule(2, &REVIEWERS)).await;
        assert_eq!(text_at(&scenario.pull().await, "tierJudgment.headSha"), head);
        let tasks = scenario.tasks_of(&head).await;
        assert!(!tasks.is_empty(), "no task of the new head");
        assert!(tasks.iter().all(|task| task.text("actorId") == "erin"), "{tasks:?}");

        scenario.show(|pull| pull.state = RemotePullState::Merged);
        scenario.passes(2).await;
        let merged = [("mergeState", "merged".into()), ("mergeReasons", arr![]), ("mergedBy.by", "person".into())];
        assert_holds(&scenario.pull().await, &merged);
        scenario.assert_no_merge();
    });
}

#[test]
fn nothing_is_written_under_members_who_may_not_work_on_the_request() {
    on_paused_clock(async || {
        // In the recorded test erin and dana became viewers and frank joined before its first pass.
        let Some(scenario) = stepped_down("writes nothing under the authority of members who may not work").await
        else {
            return;
        };
        let pull = scenario.pull_entry().await;
        let reconciler = scenario.services.automation.reconciler(&scenario.ctx, &pull.value).await;
        assert_eq!(reconciler.expect("an answer").map(|user| user.id), None);
        let (kept, recorded) = (scenario.rule(), scenario.pull().await);
        let moment = scenario.moment();
        scenario.push();
        scenario.passes(3).await;
        scenario.assert_nothing_written_since(&moment);
        assert_eq!(scenario.rule(), kept);
        let shown = scenario.pull().await;
        assert_eq!(text_at(&shown, "remote.headSha"), text_at(&recorded, "remote.headSha"));
        assert_eq!(text_at(&shown, "mergeState"), "blocked");
        assert!(reasons(&shown).contains(NOBODY), "{}", reasons(&shown));
    });
}
