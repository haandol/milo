//! Pull requests that no request's change delivered.

use cstore::PullMergeState;
use jsjson::{Object, Value, arr, obj};
use replaytest::ports::World;
use store::Kind;

use super::provider::Provider;
use super::support::{FIXTURE, Services, Shared, find, unanswered};

/// Recorded merges, one on GitHub and one on CodeCommit, of a reviewed pull request whose conditions all hold.
const MERGED: [&str; 2] = [
    "needs the protection count of qualified approvals for a medium PR",
    "does not merge on codecommit while the protection count is unknown",
];

/// What tier processing leaves on a pull request.
const MARKS: [&str; 6] =
    ["tierJudgment", "tierBasis", "tierLabel", "tierComment", "reviewRequest", "providerReview"];

/// Classifies and merges each recorded pull request as an administrator, before it has any mark and delivered by a run
/// of no request with these members. Fails unless it stays without a mark, a review, a write and a merge.
async fn assert_left_to_people(delivered: Object) {
    let delivered = delivered.with("requestId", Value::Null);
    for test in MERGED {
        let case = find(test, "merge", |case| case.source.iter().any(|call| call.operation == "merge"));
        let Some(world) = World::start(&FIXTURE, &unanswered(case)).await else { return };
        let (services, shared) = (Services::of(&world, case), Shared::of(&world));
        let (project_id, pull_id) = (&case.args.text("projectId"), &case.args.text("id"));
        let run_id = shared.object(Kind::Pulls, pull_id).await.text("runId");
        let redeliver = |kind, record: &mut Object| match kind {
            Kind::Pulls => record.extend(MARKS.map(|mark| (mark, Value::Null))),
            Kind::Runs if record.text("id") == run_id => record.extend(delivered.iter()),
            _ => {}
        };
        world.edit(redeliver).await;
        let provider = Provider::of(&world, case, pull_id);
        provider.show("labels", arr![]);
        provider.show("requiredApprovals", 1);
        let runs = shared.objects(Kind::Runs, project_id).await.len();

        let (automation, actor) = (&services.automation, world.user(&case.args.text("actor")).await);
        let classified = automation.classify(&world.ctx, &actor, project_id, pull_id).await.unwrap();
        let merged = automation.merge(&world.ctx, &actor, project_id, pull_id).await.unwrap();
        assert_eq!(merged.value.merge_state, PullMergeState::Blocked, "{test}");
        for pull in [classified.object(), merged.object()] {
            let marks: Vec<_> = MARKS.into_iter().filter(|mark| pull.truthy(mark)).collect();
            assert_eq!(marks, [""; 0], "{test}");
        }
        assert_eq!(provider.asked(), [""; 0], "{test}");
        assert_eq!(shared.objects(Kind::Runs, project_id).await.len(), runs, "{test}: a review");
    }
}

#[tokio::test]
async fn a_baseline_initialization_pull_request_is_neither_tiered_nor_merged() {
    assert_left_to_people(obj! { "kind" => "baseline" }).await;
}

/// It is the change of an improvement batch, which no request asked for.
#[tokio::test]
async fn an_improvement_pull_request_is_neither_tiered_nor_merged() {
    let batch = obj! { "reviewId" => "review", "points" => arr![], "caseIds" => arr![], "casesLeftOut" => arr![] };
    assert_left_to_people(obj! { "improvement" => batch }).await;
}
