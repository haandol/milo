//! What a run keeps of a round.

use cstore::Run;
use jsjson::{Object, Value, obj};
use records::Entry;
use replaytest::Case;
use runs_results::round_usage;

use crate::recording::{accepted, is_of_kind, recorded_run, with_argument};
use crate::scene::Scene;

fn reports(case: &Case, member: &str) -> bool {
    case.args.member("result").member(member).as_array().is_some_and(|items| !items.is_empty())
}

/// Each observation is bound to the digests of what its step received, produced and checked, and the run keeps the
/// bindings as its evidence.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_keeps_the_artifact_bindings_of_its_observations() {
    let digest = "d".repeat(64);
    let bound = |ids: &Value| -> Value {
        let ids = ids.as_array().unwrap_or_default().iter();
        ids.map(|id| obj! { "id" => id, "digest" => &digest }).collect()
    };
    let recorded = accepted("accept", |case| reports(case, "workflowObservations"));
    let case = with_argument(recorded, "result", |result| {
        let observations = result.get_mut("workflowObservations").and_then(Value::as_array_mut);
        for observation in observations.expect("the observations") {
            let observation = observation.as_object_mut().expect("an observation");
            let (inputs, outputs) = (bound(observation.member("inputs")), bound(observation.member("outputs")));
            observation.set("inputArtifacts", inputs).set("outputArtifacts", outputs).set("sourceDigest", &digest);
        }
    });
    let Some(scene) = Scene::start(&case).await else { return };
    scene.make(&case).await.unwrap();
    let kept = scene.run(&case).await.member("workflowObservations").to_json();
    assert_eq!(kept, case.args.member("result").member("workflowObservations").to_json());
}

/// A round whose time ended or that was cancelled keeps the hooks it owed as not run, under a status an earlier release
/// reads too.
#[tokio::test(flavor = "multi_thread")]
async fn an_interrupted_round_keeps_the_hooks_it_did_not_run() {
    let recorded = accepted("accept", |case| is_of_kind(case, "change") && reports(case, "hooks"));
    let owed: Value = [obj! {
        "hook" => "afterRun",
        "status" => "timed_out",
        "durationMs" => 0.0,
        "output" => "",
        "notRun" => true,
    }]
    .into();
    let case = with_argument(recorded, "result", |result| {
        result.set("interrupted", true).set("hooks", &owed);
    });
    let Some(scene) = Scene::start(&case).await else { return };
    scene.make(&case).await.unwrap();
    let run = scene.run(&case).await;
    let round = run.array("attempts").and_then(<[Value]>::last).expect("the round");
    assert_eq!(round.member("hooks").to_json(), owed.to_json());
}

/// A run that recorded this use of its model.
fn run_with_usage() -> Entry<Run> {
    let recorded = accepted("accept", |case| is_of_kind(case, "change"));
    let run = recorded_run(recorded, recorded.before).expect("the recorded run");
    let run = run.with("model", "model").with("toolVersion", "tool").with("usage", usage(1_000.0, 500.0));
    Entry::read(run.to_json().into()).expect("a run")
}

fn usage(input: f64, output: f64) -> Object {
    obj! { "inputTokens" => input, "outputTokens" => output, "totalTokens" => input + output }
}

/// A round that stalled or was interrupted before it reported any use ended without a result of the model: the run does
/// not lose the tokens of every earlier phase.
#[test]
fn a_round_that_ended_without_a_result_adds_only_the_usage_it_reported() {
    let run = run_with_usage();
    for ended in ["stalled", "interrupted"] {
        let unreported = round_usage(&run, &obj! { ended => true, "usage" => Value::Null });
        assert_eq!(unreported.to_json(), usage(1_000.0, 500.0).to_json(), "{ended}");
        let reported = round_usage(&run, &obj! { ended => true, "usage" => usage(10.0, 5.0) });
        assert_eq!(reported.member("totalTokens").as_number(), Some(1_515.0), "{ended}");
    }
}

#[test]
fn a_phase_with_a_result_and_no_usage_leaves_the_usage_unknown() {
    assert!(round_usage(&run_with_usage(), &obj! { "usage" => Value::Null }).is_null());
}
