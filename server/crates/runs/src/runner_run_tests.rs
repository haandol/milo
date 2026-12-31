//! What the runner receives of a run.

use jsjson::{Object, obj};

use crate::fixtures::cases;
use crate::runner_run::runner_run;

fn runs() -> impl Iterator<Item = (&'static Object, &'static Object, String)> {
    cases("runnerRuns").map(|case| (case, case.object("run").unwrap(), case.text("instructions")))
}

/// No probe or its text reaches a build through the run's records, a round's changes are its checkpoint's, and the rendered
/// instructions replace the template.
#[test]
fn a_run_reaches_the_runner_as_recorded() {
    for (case, run, instructions) in runs() {
        let visible = runner_run(run, &instructions).to_json();
        assert_eq!(visible, case.member("result").to_json(), "{}", case.text("name"));
        for withheld in ["evaluationProbes", "evaluationUiTests", "uiTestReport", "retry", "rateLimits"] {
            assert!(!visible.contains(&format!("\"{withheld}\"")), "{withheld} reached the runner");
        }
    }
}

/// No round's run learns the fixed UI tests or a UI test report.
#[test]
fn a_run_with_ui_tests_reaches_the_runner_as_it_does_without() {
    for (case, run, instructions) in runs() {
        let steps = vec![obj! { "action" => "goto", "route" => "/orders" }];
        let held = run
            .clone()
            .with("evaluationUiTests", vec![obj! { "scenarioId" => "s", "steps" => steps }])
            .with("uiTestReport", obj! { "reportId" => "r", "round" => 1.0 });
        let visible = runner_run(&held, &instructions).to_json();
        assert_eq!(visible, runner_run(run, &instructions).to_json(), "{}", case.text("name"));
    }
}
