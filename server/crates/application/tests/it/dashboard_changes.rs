use apptest::{RECORDING, Setup, get};
use store::Kind;

use crate::objects;

/// The replay reads each dashboard once; here one installation answers again after each change of the run's record.
#[tokio::test]
async fn the_next_dashboard_places_a_run_by_its_changed_record() {
    let case = RECORDING.find("GET /api/projects/:projectId/dashboard", "places a running evaluation", 200);
    let Some(installation) = RECORDING.start(case, Setup::default()).await else { return };
    let dashboard = async || installation.send(case.sign(get(case.path()))).await.given();
    let run_id = objects(&dashboard().await, "items").next().expect("the open run").text("runId").to_owned();
    for (status, phase, place) in [
        ("running", "building", ("change", "active")),
        ("running", "evaluating", ("evaluation", "active")),
        ("awaiting_user", "evaluating", ("evaluation", "waiting_human")),
    ] {
        let run = installation.record(Kind::Runs, &run_id).await;
        installation.put(Kind::Runs, run.with("status", status).with("phase", phase)).await;
        let answer = dashboard().await;
        let item = objects(&answer, "items").find(|item| item.text("runId") == run_id).expect("the run");
        assert_eq!((&*item.text("stage"), &*item.text("state")), place);
        let listed = objects(&answer, "runs").find(|run| run.text("id") == run_id).expect("the run");
        assert_eq!(listed.text("status"), status);
    }
}
