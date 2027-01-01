//! An administrator's request to merge the pull request of the factory canary.

use control::{Admission, Jobs};
use control_testkit::{assert_holds, on_paused_clock, text_at};
use cstore::{CiCheckStatus, ControlAction};
use jsjson::{Object, Value, obj};
use observability_domain::{CANARY_BOUND_MS, canary_day};
use review_domain::CANARY_UNMERGED;
use store::Kind;

use crate::scenario::{Scenario, reasons};

impl Scenario {
    /// Has the administrator's request to merge the pull request run to its end, and answers the pull request.
    async fn merge_as_administrator(&self) -> Object {
        let asked = self.ask(&self.admin.id, &self.project_id, ControlAction::PullMerge, &self.pull_id);
        let job = asked.await.expect("the queued merge").id;
        let jobs = Jobs::new(self.services.clone());
        jobs.tick(&self.ctx, Admission::All).await.expect("the job to start");
        jobs.idle().await.expect("the job to end");
        assert_holds(&self.record(Kind::ControlJobs, &job).await, &[("state", "completed".into())]);
        self.pull().await
    }
}

#[test]
fn an_administrator_s_request_merges_no_canary() {
    on_paused_clock(async || {
        let test = "keeps them until judged again when an administrator pauses the active revision";
        let Some(scenario) = Scenario::at(test).await else { return };
        scenario.show_check(CiCheckStatus::Passed);
        let request = scenario.run(&scenario.pull().await.text("runId")).await.request_id.expect("the request");
        let canary = obj! {
            "day" => canary_day(scenario.clock.now()), "deadline" => scenario.clock.now() + CANARY_BOUND_MS,
            "outcome" => "running", "judgedAt" => Value::Null, "cleanedAt" => Value::Null,
        };
        scenario.set(Kind::Requests, &request, "canary", canary).await;

        let held = scenario.merge_as_administrator().await;
        let low = [("tierJudgment.tier", "low".into()), ("mergeState", "blocked".into())];
        assert_holds(&held, &low);
        assert_eq!(reasons(&held), CANARY_UNMERGED, "something else holds it");
        scenario.assert_no_merge();

        // The same request merges the same pull request of any other request.
        scenario.edit(Kind::Requests, &request, |request| drop(request.delete("canary"))).await;
        assert_eq!(text_at(&scenario.merge_as_administrator().await, "mergeState"), "merged");
        assert_eq!(scenario.provider.merges(), 1);
    });
}
