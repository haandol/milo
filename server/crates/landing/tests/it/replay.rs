use jsjson::Object;
use replaytest::ports::{Case, World, replay, sorted_json};
use store::Kind;

use crate::support::{FIXTURE, Services};

/// Every recorded call is made again from the same records, provider and runner answers and time: passes over a pull
/// request, whether landing integrates it, the follow-ups of ended rounds, and the tasks themselves. It asks the provider
/// and the runner the same, answers the same result or failure, writes the same records and audit entries and calls the
/// same hooks.
#[tokio::test(flavor = "multi_thread")]
async fn every_recorded_call_does_the_same_again() {
    // Every call started from records the store reads.
    assert!(FIXTURE.cases.iter().all(|case| FIXTURE.is_canonical(case)));
    let differences = replay(
        &FIXTURE,
        |_| true,
        async |case, world| {
            let result = Services::of(world, case).call(case).await;
            order_as_answered(case, world).await;
            result
        },
    )
    .await;
    assert!(differences.is_empty(), "{} differences:\n{}", differences.len(), differences.join("\n"));
}

/// Gives what a round's attempt keeps of the runner's answer the order of members in which the recorded runner answered,
/// where it is the same otherwise: the recorded attempts have that order, and it says nothing.
async fn order_as_answered(case: &Case, world: &World) {
    let Some(answer) = case.runner.first().and_then(|call| call.answer.as_object()) else { return };
    let candidate = answer.object("candidate");
    let answered = [
        ("checks", candidate.map(|candidate| candidate.member("checks"))),
        ("changes", candidate.map(|candidate| candidate.member("changes"))),
        ("workspace", Some(answer.member("workspace"))),
    ];
    let order = |attempt: &mut Object| {
        for (member, answered) in answered {
            let (Some(kept), Some(answered)) = (attempt.get(member), answered) else { continue };
            if !answered.is_undefined() && sorted_json(kept) == sorted_json(answered) {
                attempt.set(member, answered);
            }
        }
    };
    let task = case.args.object("run").map(|run| run.text("id"));
    world
        .edit(|kind, record| {
            if kind == Kind::Runs && Some(record.text("id")) == task {
                let attempts = record.get_mut("attempts").and_then(|attempts| attempts.as_array_mut());
                attempts.into_iter().flatten().filter_map(|attempt| attempt.as_object_mut()).for_each(order);
            }
        })
        .await;
}
