//! Candidates the runtime's contract does not state. Reading a worker's answer refuses them, so none should come here.

use domain::{Code, code_of};
use jsjson::{Object, Value, obj};
use store::Kind;

use crate::recording::{RECORDING, accepted, is_of_kind, with_argument};
use crate::scene::Scene;

/// Such a candidate is refused as a whole and never read as less than it says.
#[tokio::test(flavor = "multi_thread")]
async fn a_candidate_outside_the_contract_is_refused() {
    let candidates: [(&str, &str, Value); 8] = [
        ("change", "kind", "review".into()),
        ("change", "changes", [obj! { "path" => 1 }].into()),
        ("change", "checks", ["passed"].into()),
        ("analysis", "analysis", Value::Null),
        ("analysis", "analysis", obj! { "kind" => "chore" }.into()),
        ("decision", "adoptionPrerequisites", ["the baseline"].into()),
        ("ontology", "concepts", "Order".into()),
        ("review", "assessment", Value::Null),
    ];
    for (kind, member, value) in candidates {
        let name = format!("{kind} with {member} {}", value.to_json());
        let case = with_argument(accepted("accept", |case| is_of_kind(case, kind)), "candidate", |candidate| {
            candidate.set(member, value);
        });
        let Some(scene) = Scene::start(&case).await else { return };
        assert_eq!(code_of(&scene.make(&case).await.expect_err(&name)), Code::InvalidInput, "{name}");
        scene.assert_holds(&RECORDING.records(case.before)).await;
    }
}

/// The tasks of a pull request return no candidate. As with every other kind, a result whose workflow did not complete
/// fails the run before its candidate is read.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_of_a_pull_request_accepts_no_candidate() {
    let change = accepted("accept", |case| is_of_kind(case, "change"));
    let mut case = with_argument(change, "candidate", |candidate| {
        candidate.set("kind", "pull_check");
    });
    case.args.set("partial", true);
    let id = case.args.text("id");
    let of_pull_request = |kind, record: &mut Object| {
        if kind == Kind::Runs && record.text("id") == id {
            record.set("kind", "pull_check");
        }
    };
    let Some(scene) = Scene::edited(&case, of_pull_request).await else { return };
    let before = scene.records().await;
    assert_eq!(code_of(&scene.make(&case).await.unwrap_err()), Code::InvalidInput);
    scene.assert_holds(&before).await;

    case.args.set("partial", false);
    scene.make(&case).await.expect("the incomplete result fails the run");
    let run = scene.run(&case).await;
    assert_eq!((run.text("status"), run.text("stage")), ("failed".into(), "workflow_incomplete".into()));
    assert!(run.member("resultId").is_null());
}
