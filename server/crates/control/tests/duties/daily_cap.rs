//! The installation's daily token cap holds back the review of a pull request like any other work.

use control_testkit::{assert_holds, on_paused_clock};
use jsjson::{Object, obj};
use store::Kind;

use crate::scenario::Scenario;

#[test]
fn a_pull_request_waits_for_its_review_at_the_daily_cap_until_that_use_is_a_day_old() {
    on_paused_clock(async || {
        let test = "a Milo pull request a person closed on the provider and reopened > reads it on GitHub at every tick \
                    of its project, writing nothing while it stays closed";
        let Some(scenario) = Scenario::at(test).await else { return };
        scenario.passes(1).await;
        let of_kind = |kind: &'static str| move |run: &Object| run.text("kind") == kind;
        let review = scenario.one(Kind::Runs, of_kind("pull_review")).await;
        assert_holds(&review, &[("status", "queued".into())]);
        let baseline = scenario.one(Kind::Runs, of_kind("baseline")).await.text("id");
        let tokens = 400_000_000;
        let usage = obj! { "inputTokens" => tokens, "outputTokens" => 0, "totalTokens" => tokens };
        let used = |run: &mut Object| {
            run.set("model", "gpt-test");
            run.set("toolVersion", "codex-test");
            run.set("usage", usage);
            run.set("updatedAt", scenario.clock.now());
        };
        scenario.edit(Kind::Runs, &baseline, used).await;
        scenario.passes(1).await;
        assert_eq!(scenario.one(Kind::Runs, of_kind("pull_review")).await, review);
        assert_eq!(scenario.conductors.started(), []);
        scenario.clock.pass(24 * 60 * 60_000).await;
        scenario.passes(1).await;
        let review = scenario.one(Kind::Runs, of_kind("pull_review")).await;
        assert_holds(&review, &[("status", "running".into())]);
    });
}
