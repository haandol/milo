//! What the fingerprint of a judgment depends on.

use std::collections::HashSet;
use std::sync::Mutex;

use jsjson::{Object, Value};
use replaytest::ports::{Case, replay};
use store::Kind;

use super::support::{FIXTURE, Services, Shared};

/// The value with the members of every object in the opposite order.
fn reversed(value: &Value) -> Value {
    match value {
        Value::Array(items) => items.iter().map(reversed).collect(),
        Value::Object(object) => {
            object.iter().rev().map(|(name, value)| (name, reversed(value))).collect::<Object>().into()
        }
        value => value.clone(),
    }
}

/// A classification judged the pull request with the fingerprint of what the store now holds, whatever order the pull
/// request's remote and its changed files keep their members in: servers wrote them in different ones.
#[tokio::test(flavor = "multi_thread")]
async fn a_fingerprint_does_not_depend_on_the_order_the_remote_is_stored_in() {
    let fingerprint = |pull: &Object| pull.member("tierJudgment").member("fingerprint").clone();
    let judged = Mutex::new(HashSet::new());
    let is_judged_first = |case: &Case| {
        let pull = FIXTURE.records(case.after).objects(Kind::Pulls).into_iter();
        let pull = pull.filter(|pull| pull.text("id") == case.args.text("id")).map(|pull| fingerprint(&pull));
        let is_classified = case.call == "classify" && case.failure.is_none() && FIXTURE.is_canonical(case);
        is_classified
            && pull.into_iter().any(|found| found.truthy() && judged.lock().unwrap().insert(found.to_json()))
    };
    // Per judgment, whether it is of the inputs as the classification left them: a later change of one, as a pause of the
    // rubric, voids the judgment it recorded.
    let compared = Mutex::new(Vec::new());
    let differences = replay(&FIXTURE, is_judged_first, async |case, world| {
        let services = Services::of(world, case);
        let result = services.call(world, case).await;
        let pull = Shared::of(world).object(Kind::Pulls, &case.args.text("id")).await;
        let project_id = pull.text("projectId");
        let of = async |remote: &Value| {
            let remote = remote.as_object().expect("the remote");
            let fingerprint = services.automation.inputs.fingerprint(&world.ctx, &project_id, remote).await;
            Value::from(fingerprint.expect("the fingerprint"))
        };
        let remote = pull.member("remote");
        let current = of(remote).await;
        assert_eq!(of(&reversed(remote)).await, current);
        compared.lock().unwrap().push(current == fingerprint(&pull));
        result
    });
    let differences = differences.await;
    assert!(differences.is_empty(), "{}", differences.join("\n"));
    let compared = compared.into_inner().unwrap();
    let current = compared.iter().filter(|is_current| **is_current).count();
    assert!(compared.len() >= 20 && current * 4 >= compared.len() * 3, "{current} of {}", compared.len());
}
