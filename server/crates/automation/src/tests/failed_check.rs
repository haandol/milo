//! A head whose re-check failed is not reviewed.

use cstore::{PullTierJudgmentStatus, PullTierLabel, Run};
use jsjson::{Object, Value};
use replaytest::ports::{Case, World};
use store::Kind;

use super::provider::Provider;
use super::support::{FIXTURE, Services, Shared, entry, find, read, unanswered};
use crate::judgement::CHECK_FAILED;

/// Whether the recorded call reviewed, or judged from a review, a head whose re-check failed, which Milo no longer does.
pub fn reviews_failed_head(case: &Case) -> bool {
    let task = case.args.member("run").member("pullTask");
    let (pull_id, head) = (task.member("pullId"), task.member("headSha"));
    let failed = |pull: &Object| {
        pull.member("id") == pull_id
            && pull.member("remote").member("headSha") == head
            && pull.member("testedHeadSha") == head
            && pull.bool("developmentPassed") == Some(false)
    };
    case.call == "afterPullTask" && FIXTURE.records(case.after).objects(Kind::Pulls).iter().any(failed)
}

/// The heads of the project's queued reviews.
async fn queued_reviews(shared: &Shared, project_id: &str) -> Vec<String> {
    let runs: Vec<Run> =
        shared.objects(Kind::Runs, project_id).await.into_iter().map(|run| read(&run.into())).collect();
    let is_queued = |run: &Run| run.kind == cstore::RunKind::PullReview && run.status == cstore::RunStatus::Queued;
    runs.into_iter().filter(is_queued).filter_map(|run| run.pull_task).map(|task| task.head_sha).collect()
}

/// The pull request stays high and stopped with the reason, and nothing about it is written to the provider. The commit
/// that passes the checks is reviewed.
#[tokio::test]
async fn a_head_that_fails_its_checks_waits_for_one_that_passes() {
    let case = find("keeps a failed installation as failed checks", "afterPullTask", |case| {
        case.args.member("run").member("kind").as_js() == Some("pull_check".as_ref()) && reviews_failed_head(case)
    });
    let Some(world) = World::start(&FIXTURE, &unanswered(case)).await else { return };
    let services = Services::of(&world, case);
    let run: Run = read(case.args.member("run"));
    let pull_id = &run.pull_task.as_ref().expect("the task").pull_id;
    let shared = Shared::of(&world);
    let provider = Provider::of(&world, &unanswered(case), pull_id);

    services.automation.after_pull_task(&world.ctx, &run).await.unwrap();
    let pull = entry::<cstore::Pull>(&shared.object(Kind::Pulls, pull_id).await.into()).value;
    let judgment = pull.tier_judgment.get().expect("a judgment");
    assert_eq!((judgment.status, judgment.tier), (PullTierJudgmentStatus::Stopped, PullTierLabel::High));
    assert!(judgment.reasons.iter().any(|reason| reason == CHECK_FAILED), "{:?}", judgment.reasons);
    assert_eq!(queued_reviews(&shared, &run.project_id).await, [""; 0]);
    assert_eq!(provider.asked(), [""; 0]);

    // A person pushes a commit whose re-check passes.
    let next = "1111111111111111111111111111111111111111";
    let push = |pull: &mut Object| {
        pull.object_mut("remote").expect("the remote").set("headSha", next);
    };
    shared.change(Kind::Pulls, pull_id, push).await;
    let mut passed = case.args.object("run").expect("the run").clone();
    passed.object_mut("pullTask").expect("the task").set("headSha", next);
    let checks = passed.get_mut("checks").and_then(Value::as_array_mut).expect("the checks");
    for check in checks.iter_mut().filter_map(Value::as_object_mut) {
        check.set("status", "passed").set("exitCode", 0);
    }
    services.automation.after_pull_task(&world.ctx, &read(&passed.into())).await.unwrap();
    assert_eq!(queued_reviews(&shared, &run.project_id).await, [next]);
}
