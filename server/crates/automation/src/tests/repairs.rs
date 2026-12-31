//! What a pull request's CI repair rounds changed on its branch.

use cstore::{Pull, Run};
use jsjson::{Object, Value, arr, obj};
use replaytest::ports::World;
use store::Kind;

use super::support::{FIXTURE, Services, Shared, after, entry, find, read};

/// A finished round counts once its commit is, or may be, on the branch: not while nothing was sent for it, as after its
/// checks failed, nor when the provider refused it or what is recorded is another commit.
#[tokio::test]
async fn a_repair_round_counts_only_with_its_commit() {
    let test = "leaves a repair that does not pass its checks to people";
    let case = find(test, "afterPullTask", |case| case.args.member("run").truthy());
    let Some(world) = World::start(&FIXTURE, &after(case)).await else { return };
    let (services, shared) = (Services::of(&world, case), Shared::of(&world));
    let run: Run = read(case.args.member("run"));
    let task = run.pull_task.as_ref().expect("the task");
    let pull = entry::<Pull>(&shared.object(Kind::Pulls, &task.pull_id).await.into()).value;
    let repaired = async || services.automation.repaired_changes(&world.ctx, &pull).await.expect("the changes");
    assert!(!run.changes.is_empty());
    assert_eq!(repaired().await, []);

    let intent = |head: &str| {
        obj! { "logicalKey" => "key", "branch" => "branch", "base" => "base", "head" => head, "changes" => arr![] }
    };
    let receipt = obj! {
        "key" => "a-repair",
        "kind" => "ci_repair",
        "actorId" => "admin",
        "targetId" => &pull.id,
        "state" => "sent",
        "fingerprint" => "f",
        "result" => Value::Null,
        "transmissionStarted" => true,
        "intent" => intent(&task.head_sha),
    };
    shared.add(Kind::Operations, "receipt", &run.project_id, receipt.clone()).await;
    let cases = [
        ("sent", obj! {}, true),
        ("unknown", obj! { "state" => "unknown" }, true),
        ("confirmed", obj! { "state" => "confirmed" }, true),
        ("refused", obj! { "state" => "failed", "refused" => true }, false),
        ("onto another head", obj! { "intent" => intent("another") }, false),
        ("of another pull request", obj! { "targetId" => "another" }, false),
        ("an integration", obj! { "kind" => "integrate" }, false),
    ];
    for (case, changes, counts) in &cases {
        let write = |record: &mut Object| {
            record.extend(receipt.iter());
            record.extend(changes.iter());
        };
        shared.change(Kind::Operations, "receipt", write).await;
        assert_eq!(repaired().await, if *counts { run.changes.clone() } else { Vec::new() }, "{case}");
    }
}
