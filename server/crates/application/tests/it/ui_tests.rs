//! What the members of a project read of the UI tests of its runs.

use apptest::{Installation, Setup, get, post, put};
use jsjson::{Object, Value, arr, obj};
use store::Kind;

/// Records a run of the project that shows the UI test report of a round, or none. It is a copy of a new baseline run.
async fn run(installation: &Installation, project_id: &str, id: &str, report: Option<(&str, i64)>) {
    let baseline = post(&format!("/projects/{project_id}/runs")).json(obj! { "kind" => "baseline" });
    let baseline = installation.send(baseline).await.given().text("id");
    let mut run = installation.record(Kind::Runs, &baseline).await.with("id", id).with("revision", 0);
    if let Some((report_id, round)) = report {
        let scenario = obj! {
            "scenarioId" => "lookup", "base" => "passed", "candidate" => "failed", "screenshots" => 1,
        };
        let shown = obj! {
            "reportId" => report_id, "round" => round, "planRevision" => 1, "status" => "ran",
            "skipReason" => Value::Null, "scenarios" => arr![scenario], "refused" => 0,
        };
        run.set("uiTestReport", shown);
    }
    installation.put(Kind::Runs, run).await;
}

/// Records the UI test report of the run's evaluation of a round.
async fn report(installation: &Installation, project_id: &str, id: &str, run_id: &str, round: i64) {
    let screen = obj! { "status" => "captured", "screenId" => "ui-capture", "path" => "/orders" };
    let step = obj! {
        "phase" => "test", "status" => "failed", "durationMs" => 10, "failure" => "mismatch",
        "observed" => "<b>x</b>", "screen" => screen,
    };
    let ran = || obj! { "status" => "failed", "reason" => Value::Null, "steps" => arr![step.clone()] };
    let test = obj! {
        "scenarioId" => "lookup", "steps" => arr![obj! { "action" => "goto", "route" => "/orders" }],
    };
    let result = obj! { "scenarioId" => "lookup", "base" => ran(), "candidate" => ran() };
    let report = obj! {
        "id" => id, "projectId" => project_id, "revision" => 0, "createdAt" => 1, "updatedAt" => 1,
        "runId" => run_id, "round" => round, "planRevision" => 1, "status" => "ran", "skipReason" => Value::Null,
        "sides" => Value::Null, "tests" => arr![test], "refused" => arr![], "results" => arr![result],
    };
    installation.put(Kind::UiTestReports, report).await;
}

/// Records a capture of the run: of a UI test's report, or of a preview.
async fn capture(installation: &Installation, project_id: &str, id: &str, run_id: &str, report_id: Option<&str>) {
    let capture = obj! {
        "id" => id, "projectId" => project_id, "revision" => 0, "createdAt" => 1, "updatedAt" => 1,
        "runId" => run_id, "round" => 1, "route" => "/orders", "side" => "candidate", "digest" => format!("d-{id}"),
        "png" => format!("png-{id}"), "uiReportId" => report_id.map_or(Value::Undefined, Value::from),
    };
    installation.put(Kind::Screens, capture).await;
}

#[tokio::test]
async fn a_member_reads_the_report_that_a_run_shows_and_its_captures_only() {
    let Some(installation) = Installation::new(Setup::default()).await else { return };
    let project_id = installation.create_project("Orders", "team/orders").await.text("id");
    let other_id = installation.create_project("Refunds", "team/refunds").await.text("id");
    installation.user("viewer").await;
    let member = put(&format!("/projects/{project_id}/members/viewer")).json(obj! { "role" => "viewer" });
    installation.send(member).await.expect(200, "");
    installation.user("stranger").await;

    run(&installation, &project_id, "shown", Some(("current", 2))).await;
    report(&installation, &project_id, "current", "shown", 2).await;
    run(&installation, &project_id, "stale", Some(("earlier", 2))).await;
    report(&installation, &project_id, "earlier", "stale", 1).await;
    run(&installation, &project_id, "untested", None).await;
    run(&installation, &other_id, "foreign", Some(("current", 2))).await;
    capture(&installation, &project_id, "ui-capture", "shown", Some("current")).await;
    capture(&installation, &project_id, "preview-capture", "shown", None).await;
    capture(&installation, &project_id, "stale-capture", "stale", Some("earlier")).await;

    let ui_tests = |run_id: &str| get(&format!("/projects/{project_id}/runs/{run_id}/ui-tests")).by("viewer");
    let shown = installation.send(ui_tests("shown")).await;
    assert!(shown.body().contains(r#""observed":"<b>x</b>""#), "{}", shown.body());
    assert!(!shown.body().contains("png-"), "{}", shown.body());
    assert_eq!(shown.given().object("report").expect("the report").text("id"), "current");
    for (name, run_id) in [("a report of another round", "stale"), ("no report", "untested")] {
        assert_eq!(installation.send(ui_tests(run_id)).await.given().member("report"), &Value::Null, "{name}");
    }

    let screen = |run_id: &str, screen_id: &str| {
        get(&format!("/projects/{project_id}/runs/{run_id}/ui-tests/screens/{screen_id}")).by("viewer")
    };
    for (name, run_id, screen_id, png) in [
        ("the capture", "shown", "ui-capture", "png-ui-capture".into()),
        ("a capture of a preview", "shown", "preview-capture", Value::Null),
        ("a capture of another run", "shown", "stale-capture", Value::Null),
        ("no capture", "shown", "missing", Value::Null),
        ("the capture by another run", "stale", "ui-capture", Value::Null),
    ] {
        let answer: Object = installation.send(screen(run_id, screen_id)).await.given();
        assert_eq!((answer.text("screenId").as_str(), answer.member("png")), (screen_id, &png), "{name}");
    }

    for call in [ui_tests("foreign"), screen("foreign", "ui-capture")] {
        installation.send(call).await.expect(404, "not_found");
    }
    for call in [ui_tests("shown"), screen("shown", "ui-capture")] {
        installation.send(call.by("stranger")).await.expect(403, "forbidden");
    }
}
