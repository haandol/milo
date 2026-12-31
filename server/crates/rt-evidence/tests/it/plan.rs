use cruntime::{EvaluationPlan, PlannedScenario, RuntimeError, RuntimeSnapshot};
use jsjson::to_value;
use rt_evidence::evaluationfiles::{evaluation_document, plan_snapshot};

use crate::fixture::{Planned, assert_refused, plain, planned};

/// The writer's workspace holds the plan and nothing of the repository or the candidate: the approved wording of every
/// planned scenario, without the plan's notes, its re-plan feedback or an unplanned scenario.
#[test]
fn the_evaluator_receives_only_the_recorded_plan_file() {
    let Planned { plan, approved, document: want, snapshot: want_snapshot } = planned();
    let document = evaluation_document(&plan, &approved).unwrap();
    assert_eq!(plain(&to_value(&document).unwrap()), plain(&want));

    let snapshot = plan_snapshot(&document).unwrap();
    assert_eq!(snapshot, jsjson::from_value::<RuntimeSnapshot>(want_snapshot).unwrap());
    cruntime::check("runtimeSnapshot", &to_value(&snapshot).unwrap()).unwrap();

    let content = snapshot.files[0].content.as_deref().unwrap();
    for hidden in
        ["PLANNER-NOTES-MARKER", "REPLAN-FEEDBACK-MARKER", "ledger/extra.md", "unplanned", "ruleIds", "evidence"]
    {
        assert!(!content.contains(hidden), "{hidden}");
    }
    for kept in ["\u{2028}", "<b>&amp;</b>", r#"\"as they are\""#, r"\u0001", r#""behavior": null"#] {
        assert!(content.contains(kept), "{kept}");
    }
}

#[test]
fn a_plan_names_each_approved_scenario_at_most_once() {
    let Planned { plan, approved, .. } = planned();
    let with = |scenario: PlannedScenario| {
        let mut plan = plan.clone();
        plan.scenarios.push(scenario);
        evaluation_document(&plan, &approved)
    };
    let unknown =
        PlannedScenario { scenario_id: "unknown".into(), interface: "None.".into(), test_method: "None.".into() };
    assert_refused(with(unknown), RuntimeError::InvalidInput);
    assert_refused(with(plan.scenarios[0].clone()), RuntimeError::InvalidInput);
    assert!(evaluation_document(&EvaluationPlan::default(), &approved).unwrap().scenarios.is_empty());
}

#[test]
fn a_plan_without_scenarios_is_an_empty_list() {
    let snapshot = plan_snapshot(&Default::default()).unwrap();
    assert_eq!(snapshot.files[0].content.as_deref(), Some("{\n  \"scenarios\": []\n}\n"));
}
