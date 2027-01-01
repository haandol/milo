//! Which plans a run adopts, and what it keeps of its plan's review.

use jsjson::{Object, Value};
use replaytest::Case;
use store::{Credential, Kind, atomic};

use crate::recording::{accepted, recorded_run, with_argument};
use crate::scene::Scene;

fn first_problem(case: &Case) -> Option<&Value> {
    case.args.member("result").member("plan").member("scenarioProblems").as_array()?.first()
}

/// The reasons a plan reports a scenario for are shown on the ticket.
#[tokio::test(flavor = "multi_thread")]
async fn planning_reasons_are_kept_without_secrets() {
    let secret = "plan-reason-secret-value";
    let recorded = accepted("acceptPlan", |case| {
        let is_returned = recorded_run(case, case.after).is_some_and(|run| run.text("stage") == "scope_review");
        is_returned && first_problem(case).is_some()
    });
    let case = with_argument(recorded, "result", |result| {
        let problems = result.object_mut("plan").and_then(|plan| plan.get_mut("scenarioProblems"));
        let problems = problems.and_then(Value::as_array_mut).expect("the scenario problems");
        problems.truncate(1);
        problems[0].as_object_mut().expect("a problem").set("reason", format!("It needs {secret} to run."));
    });
    let Some(scene) = Scene::start(&case).await else { return };
    let project = &*scene.run(&case).await.text("projectId");
    let (store, credential) = (&*scene.world.store, &Credential { token: secret.into(), ..Credential::default() });
    let save = |ctx| async move { store.save_secret(&ctx, project, "secret", credential).await };
    atomic(store, &scene.world.ctx, save).await.unwrap();

    scene.make(&case).await.unwrap();
    let run = scene.run(&case).await;
    let problems = run.member("planReview").member("problems").as_array().expect("the kept problems");
    let reason = problems[0].member("reason").as_js().expect("a reason").well_formed();
    assert!(reason.starts_with("It needs ") && !reason.contains(secret), "{reason}");
}

/// The scenarios of a scope or of a plan.
fn scenarios(holder: Option<&mut Object>) -> &mut Vec<Value> {
    holder.and_then(|holder| holder.get_mut("scenarios")).and_then(Value::as_array_mut).expect("the scenarios")
}

fn with(scenario: &Value, member: &str, text: &str) -> Value {
    scenario.as_object().expect("a scenario").clone().with(member, text).into()
}

/// The scope gets a second scenario, so that a plan of as many items can leave one out. A plan that is not adopted is no
/// revision of the run's plan, and nothing is built from it.
#[tokio::test(flavor = "multi_thread")]
async fn only_a_plan_of_every_required_scenario_once_is_adopted() {
    const RECORDED: &str = "lookup-guide-wording";
    const ADDED: &str = "guide-still-opens";
    let adopted =
        accepted("acceptPlan", |case| case.audits.iter().flatten().any(|entry| entry.action == "run.plan_adopted"));
    for (planned, blank, is_adopted) in [
        (&[ADDED, RECORDED][..], None, true),
        (&[RECORDED], None, false),
        (&[RECORDED, RECORDED], None, false),
        (&[RECORDED, ADDED, ADDED], None, false),
        (&[RECORDED, "unknown"], None, false),
        (&[RECORDED, ADDED, "unknown"], None, false),
        (&[RECORDED, ADDED], Some("interface"), false),
        (&[RECORDED, ADDED], Some("testMethod"), false),
    ] {
        let case = with_argument(adopted, "result", |result| {
            let items = scenarios(result.object_mut("plan"));
            *items = planned.iter().map(|id| with(&items[0], "scenarioId", id)).collect();
            if let Some(member) = blank {
                items[0] = with(&items[0], member, " ");
            }
        });
        let scene = Scene::edited(&case, |kind, record| {
            if kind == Kind::Runs && record.text("id") == case.args.text("id") {
                let analysis = record.object_mut("analysisSnapshot").expect("the fixed analysis");
                let required = scenarios(analysis.object_mut("workScope"));
                required.push(with(&required[0], "id", ADDED));
            }
        });
        let Some(scene) = scene.await else { return };
        scene.make(&case).await.unwrap();
        let run = scene.run(&case).await;
        let plans = run.array("plans").map_or(0, <[Value]>::len);
        let expected = if is_adopted { (1, "building") } else { (0, "planning") };
        assert_eq!((plans, &*run.text("phase")), expected, "{planned:?}, blank: {blank:?}");
    }
}
