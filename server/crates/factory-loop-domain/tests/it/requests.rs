use cstore::ImprovementPointEnforcement::HarnessCheck;
use cstore::{ImprovementPoint, Run, RunImprovement, RunKind, RunStatus};
use factory_loop_domain::{improvement_of, improvement_request, point_criterion};
use jsjson::Value;

use crate::support::*;

fn recorded_points() -> Vec<ImprovementPoint> {
    decode(LOOP.member("analysis").member("input").member("points"))
}

#[test]
fn an_improvement_request_lists_its_points_as_recorded() {
    for (points, recorded) in [(recorded_points(), "request"), (Vec::new(), "emptyRequest")] {
        let request = improvement_request(&points);
        let recorded = LOOP.member(recorded);
        assert_eq!(Value::from(request.title), *recorded.member("title"));
        assert_eq!(Value::from(request.body), *recorded.member("body"));
    }
}

#[test]
fn a_request_with_a_point_needing_a_check_says_so_beside_it() {
    let [first, second] = recorded_points().try_into().expect("two recorded points");
    let needing = ImprovementPoint { check_required: Some(true), enforcement: Some(HarnessCheck), ..first };
    let body = improvement_request(&[needing, second]).body;
    let lines: Vec<&str> = body.lines().collect();
    assert_eq!(lines.len(), 4);
    assert!(lines[1].starts_with("A point with checkRequired true recurred after an earlier improvement fixed it"));
    assert!(lines[2].ends_with(r#","enforcement":"harness_check","checkRequired":true}"#), "{}", lines[2]);
    assert!(!lines[3].contains("enforcement") && !lines[3].contains("checkRequired"), "{}", lines[3]);
}

#[test]
fn a_points_criterion_names_its_enforcement_and_that_guidance_is_not_enough() {
    let [point, _] = recorded_points().try_into().expect("two recorded points");
    assert_eq!(point_criterion(&point), "실패 원인 instruction_ignored이 다시 나오지 않는다");
    let point = ImprovementPoint { check_required: Some(true), enforcement: Some(HarnessCheck), ..point };
    assert_eq!(
        point_criterion(&point),
        "실패 원인 instruction_ignored이 다시 나오지 않는다 · 강제 방식: 하네스 검사 · 지침 문장만으로 고칠 수 없음"
    );
}

#[test]
fn only_a_change_run_with_an_improvement_is_an_improvement_request() {
    let run = |kind, improvement| Run { improvement, ..Run::new(kind, RunStatus::Queued) };
    assert!(improvement_of(&run(RunKind::Change, Some(RunImprovement::default()))).is_some());
    assert!(improvement_of(&run(RunKind::Change, None)).is_none());
    assert!(improvement_of(&run(RunKind::Analysis, Some(RunImprovement::default()))).is_none());
}
