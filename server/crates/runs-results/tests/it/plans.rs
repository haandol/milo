//! What a run keeps of its plan's review.

use replaytest::Case;
use store::{Credential, atomic};

use crate::recording::{accepted, recorded_run, with_argument};
use crate::scene::Scene;

fn first_problem(case: &Case) -> Option<&jsjson::Value> {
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
        let problems = problems.and_then(jsjson::Value::as_array_mut).expect("the scenario problems");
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
