//! An analysis scoped to evidenced business responsibilities, and business meaning only the request states.

use cstore::{Analysis, WorkScope};
use workscope::scope::{conflicting_meaning, preserved_change_problems};

use super::{AnalysisAnswer, Given, OntologyAnswer, RECORDING, decode, has, names};

const NONE: [&str; 0] = [];

fn analysis(name: &str) -> AnalysisAnswer {
    RECORDING.answer("analysis", name)
}

fn problems(name: &str) -> Vec<String> {
    analysis(name).problems()
}

fn work_scope_problems(name: &str) -> Vec<String> {
    RECORDING.answer("workScopeProblems", name)
}

/// Checks that the analysis is recorded without a question, and returns its answers.
#[track_caller]
fn ready(name: &str) -> AnalysisAnswer {
    let answer = analysis(name);
    assert_eq!(answer.work_scope_problems, NONE, "{name}");
    assert_eq!(answer.preserved_change_problems, NONE, "{name}");
    answer
}

#[test]
fn same_name_boundaries_with_owned_contracts_are_ready() {
    for name in ["analysis/ready ontology true", "analysis/ready ontology false"] {
        assert_eq!(problems(name), NONE, "{name}");
    }
    // The adopted model the analysis is judged against is itself reviewable.
    let adopted: OntologyAnswer = RECORDING.answer("ontology", "analysis/adopted model");
    assert_eq!(adopted.problems(), NONE);
}

#[test]
fn an_incomplete_or_contradictory_analysis_names_its_reason() {
    for (name, reason) in [
        ("legacy output without scope", "작업 범위"),
        ("unknown context", "업무 경계"),
        ("prototype-named context", "업무 경계"),
        ("unknown rule", "규칙"),
        ("wrong same-name meaning", "채택 모델"),
        ("conflicting responsibility", "의미"),
        ("missing rule owner", "담당"),
        ("unknown handoff", "인계"),
        ("missing adopted handoff", "인계"),
        ("missing receiver handoff", "양쪽"),
        ("weakened handoff precondition", "인계 조건"),
        ("missing precondition", "선행 조건"),
        ("unresolved realization", "실현"),
        ("wrong owned realization", "담당 계약"),
        ("missing shared responsibility", "공통 변경"),
        ("missing scenarios", "시나리오"),
        ("unknown scenario rule", "시나리오"),
        ("unknown scenario handoff", "시나리오"),
        ("missing scenario rule coverage", "업무 규칙"),
        ("missing scenario handoff coverage", "인계의 관찰"),
        ("unregistered verification command", "등록 검사"),
        ("stale scope evidence", "근거"),
        ("unknown importance", "중요도"),
        ("lowered adopted importance", "중요도"),
        ("missing importance evidence", "중요도"),
        ("unowned target", "담당하는 작업"),
        ("missing discrepancy", "실제 동작"),
        ("fabricated actual behavior", "실제 동작"),
        ("unchanged actual outcome", "실제 동작"),
        ("unknown discrepancy scenario", "복구 시나리오"),
    ] {
        let problems = problems(&format!("analysis/{name}"));
        assert!(names(&problems, reason), "{name}: {problems:?}");
    }
}

#[test]
fn a_candidates_uncertainty_stays_beside_the_scope_problems() {
    let problems = analysis("analysis/retained uncertainty").work_scope_problems;
    assert!(has(&problems, "The event translation needs confirmation."), "{problems:?}");
    assert!(has(&problems, "업무 규칙과 인계를 관찰할 시나리오가 없습니다."), "{problems:?}");
}

#[test]
fn without_an_ontology_unknown_rules_and_omitted_handoffs_stay_unresolved() {
    let problems = problems("analysis/source-mode unknown rule");
    assert!(names(&problems, "인계"), "{problems:?}");
    assert!(names(&problems, "업무 의미"), "{problems:?}");
}

#[test]
fn an_enabled_ontology_needs_the_currently_adopted_model() {
    assert!(names(&problems("analysis/enabled without adopted model"), "채택 업무 모델"));
    assert!(names(&work_scope_problems("analysis/stale adopted model"), "채택 업무 모델"));
}

#[test]
fn each_boundary_names_an_evidenced_term_without_an_ontology() {
    for (name, orders, shipping) in [
        ("no term at all", true, true),
        ("a term for only one of its boundaries", false, true),
        ("a term whose quote the fixed source does not contain", false, true),
    ] {
        let problems = problems(&format!("terms/{name}"));
        for (id, missing) in [("orders", orders), ("shipping", shipping)] {
            let problem = format!("업무 경계의 근거 있는 용어가 없습니다: {id}");
            assert_eq!(has(&problems, &problem), missing, "{name}: {problems:?}");
        }
    }
}

#[test]
fn a_conflicting_meaning_asks_for_a_decision_and_an_unconfirmed_one_for_evidence() {
    for (name, label, unconfirmed) in [
        ("a rule", "authorized-lookup", "업무 의미의 근거 확인이 필요합니다: authorized-lookup"),
        ("a work unit", "작업 restore-lookup", "현재 근거 또는 의미 확인이 필요합니다: 작업 restore-lookup"),
    ] {
        let conflict = conflicting_meaning(label);
        let conflicting = problems(&format!("meaning/{name} conflicting"));
        assert!(has(&conflicting, &conflict) && !has(&conflicting, unconfirmed), "{name}: {conflicting:?}");
        let unsettled = problems(&format!("meaning/{name} unconfirmed"));
        assert!(has(&unsettled, unconfirmed) && !has(&unsettled, &conflict), "{name}: {unsettled:?}");
    }
}

#[test]
fn a_stated_rule_waits_for_the_decision_that_carries_it() {
    // A stated element is what turns the request into a contract change.
    assert_ne!(ready("stated rule/analysis").stated_element_ids, NONE);
    let refusal = "승인한 결정이 포함하지 않은 요청 진술 규칙입니다: refund-window";
    assert!(names(&work_scope_problems("stated rule/approved []"), refusal));
    assert_eq!(work_scope_problems(r#"stated rule/approved ["refund-window"]"#), NONE);
    // An approved decision that carries only the lookup rule does not carry the stated one.
    assert_eq!(analysis("kept and stated/analysis").work_scope_problems, NONE);
    assert!(has(&work_scope_problems("kept and stated/approved lookup only"), refusal));
}

#[test]
fn a_scenario_on_a_stated_rule_is_changed_behavior() {
    let preserved = analysis("stated rule/marked preserved").preserved_change_problems;
    let refusal = "복구하거나 새로 만드는 동작을 유지되는 동작으로 표시한 시나리오입니다. 바뀌는 동작으로 표시해야 합니다: refund-day-10";
    assert!(has(&preserved, refusal), "{preserved:?}");
    ready("stated rule/marked changed");
}

#[test]
fn a_scenario_on_a_rule_the_repository_shows_too_may_be_preserved_behavior() {
    let args = RECORDING.arguments("analysis", "stated rule/marked preserved");
    let mut analysis: Analysis = decode(args.member("analysis"));
    let scope = analysis.work_scope.as_mut().unwrap();
    let shown = scope.concepts[0].evidence.clone();
    let rule = scope.rules.iter_mut().find(|rule| rule.id == "refund-window").unwrap();
    rule.evidence.extend(shown);
    assert_eq!(preserved_change_problems(&analysis), NONE);
}

#[test]
fn a_stated_handoff_needs_an_approved_decision_that_carries_it() {
    assert_eq!(analysis("stated handoff/analysis").work_scope_problems, NONE);
    assert_eq!(
        work_scope_problems("stated handoff/approved []"),
        ["승인한 결정이 포함하지 않은 요청 진술 인계입니다: refund-approval"]
    );
    assert_eq!(work_scope_problems(r#"stated handoff/approved ["refund-approval"]"#), NONE);
}

#[test]
fn a_statement_cannot_evidence_an_existing_boundary() {
    let refusal = "제안 업무 경계의 규칙·단계·인계는 요청 진술을 근거로 결정 확인을 기다려야 합니다:";
    assert!(names(&problems("stated existing context"), refusal));
}

#[test]
fn a_proposed_boundary_is_confirmed_through_its_decision() {
    for ontology in ["false", "true"] {
        let name = format!("proposed boundary ontology {ontology}");
        assert_eq!(ready(&format!("{name}/analysis")).proposed_context_ids, ["refunds"]);
        let refusal = "승인한 결정이 포함하지 않은 제안 업무 경계입니다: refunds";
        assert!(has(&work_scope_problems(&format!("{name}/approved []")), refusal), "{name}");
        assert_eq!(work_scope_problems(&format!(r#"{name}/approved ["refunds"]"#)), NONE);
    }
    // A proposed boundary the adopted model lacks is a change still to confirm, not a difference. Read as unproposed,
    // it differs from the adopted model.
    let differences = |name: &str| RECORDING.answer::<Vec<String>>("adoptedMeaningDifferences", name);
    assert_eq!(differences("proposed boundary ontology true"), NONE);
    assert_ne!(differences("proposed boundary ontology true/unproposed"), NONE);
}

#[test]
fn a_missing_and_a_malformed_scope_are_incomplete() {
    let args = RECORDING.arguments("analysis", "analysis/ready ontology false");
    let given: Given = decode(args.member("context"));
    assert_eq!(given.problems(None), ["업무 경계·규칙·인계·시나리오를 연결한 작업 범위가 없습니다."]);

    let mut scope: WorkScope = decode(args.member("analysis").member("workScope"));
    let mut blank = scope.scenarios[0].clone();
    blank.input = "   ".into();
    scope.scenarios.push(blank);
    assert_eq!(given.problems(Some(&scope)), ["작업 범위의 구조와 허용된 필드를 확인해야 합니다."]);
}

#[test]
fn a_units_unevidenced_preconditions_come_before_its_other_problems() {
    let args = RECORDING.arguments("analysis", "analysis/ready ontology false");
    let given: Given = decode(args.member("context"));
    let mut scope: WorkScope = decode(args.member("analysis").member("workScope"));
    let unit = scope.work_units.iter_mut().find(|unit| !unit.preconditions.is_empty()).unwrap();
    unit.realizations.clear();
    unit.preconditions[0].evidence.clear();
    let label = format!("{}/{}", unit.id, unit.preconditions[0].step_id);
    let expected = [
        format!("현재 근거 또는 의미 확인이 필요합니다: 선행 조건 {label}"),
        format!("작업이 실현할 담당 계약의 대응과 현재 근거를 확인해야 합니다: {}", unit.id),
    ];
    assert_eq!(given.problems(Some(&scope)), expected);
}
