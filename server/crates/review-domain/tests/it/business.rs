//! Whether a change does what the business scope its request fixed says.

use std::sync::LazyLock;

use cruntime::RuntimeSnapshot;
use cstore::{
    BenchmarkArmResultStatus as Status, BusinessVerification, BusinessVerificationScenarioEvidence as Execution,
    BusinessVerificationVerdict as Verdict,
};
use jsjson::Value;
use review_domain::{BusinessChange, business_verification_passed, verify_business_change};

use crate::support::{cases, read, sorted, texts};

static RECORDED: LazyLock<Value> =
    LazyLock::new(|| jsjson::parse(include_str!("../../testdata/business.json")).unwrap());

fn name(case: &Value) -> &str {
    case.member("name").as_js().unwrap().to_str().unwrap()
}

fn verified(case: &Value) -> BusinessVerification {
    let input = case.member("input");
    let snapshot: RuntimeSnapshot = read(input.member("snapshot"));
    verify_business_change(&BusinessChange {
        analysis: input.member("analysis"),
        profile: input.member("profile"),
        snapshot: &snapshot,
        changes: input.member("changes"),
        checks: input.member("checks"),
        workflow_complete: input.member("workflowComplete").truthy(),
        assessment: input.member("assessment"),
        probes: input.member("probes"),
        plan_revision: input.member("planRevision").as_number(),
        accepted: input.member("accepted").truthy(),
    })
}

/// The verification of the recorded change of this name.
fn verification(change: &str) -> BusinessVerification {
    let case = cases(&RECORDED, "verified").iter().find(|case| name(case) == change);
    verified(case.unwrap_or_else(|| panic!("no recorded verification of {change:?}")))
}

fn gives(verification: &BusinessVerification, reason: &str) -> bool {
    verification.reasons.iter().any(|given| given.contains(reason))
}

/// The recorded verifications whose name starts with the prefix, by the rest of it.
fn verifications(prefix: &str) -> Vec<(&str, BusinessVerification)> {
    let named =
        cases(&RECORDED, "verified").iter().filter_map(|case| Some((name(case).strip_prefix(prefix)?, case)));
    let found: Vec<_> = named.map(|(rest, case)| (rest, verified(case))).collect();
    assert!(!found.is_empty(), "no recorded verification {prefix}");
    found
}

#[test]
fn a_stored_proof_authorizes_delivery_exactly_when_recorded() {
    for case in cases(&RECORDED, "passed") {
        let passed = business_verification_passed(case.member("run").as_object().unwrap());
        assert_eq!(Some(passed), case.member("passed").as_bool(), "{}", name(case));
    }
}

#[test]
fn every_change_is_verified_as_recorded_with_its_digests_reasons_and_scenarios() {
    for case in cases(&RECORDED, "verified") {
        let verification = jsjson::to_value(&verified(case)).unwrap();
        let recorded = jsjson::to_value(&read::<BusinessVerification>(case.member("output"))).unwrap();
        assert_eq!(sorted(&verification), sorted(&recorded), "{}", name(case));
    }
}

#[test]
fn a_ui_test_report_never_changes_whether_a_run_is_verified() {
    let report = r#"{"reportId":"report","round":1,"planRevision":1,"status":"ran","skipReason":null,
        "scenarios":[{"scenarioId":"lookup","base":"passed","candidate":"failed","screenshots":1}],"refused":0}"#;
    let tests = r#"[{"scenarioId":"lookup","steps":[{"action":"goto","route":"/orders"}]}]"#;
    let mut passed = 0;
    for case in cases(&RECORDED, "passed") {
        let run = case.member("run").as_object().unwrap();
        let reported = run
            .clone()
            .with("uiTestReport", jsjson::parse(report).unwrap())
            .with("evaluationUiTests", jsjson::parse(tests).unwrap());
        let is_passed = business_verification_passed(run);
        assert_eq!(business_verification_passed(&reported), is_passed, "{}", name(case));
        passed += usize::from(is_passed);
    }
    assert!(passed > 0, "no recorded run passed");
}

#[test]
fn changing_an_existing_verifier_earns_no_verification() {
    for (path, verification) in verifications("changing the existing verifier ") {
        assert_eq!(verification.verdict, Verdict::Unknown, "{path}");
        assert!(gives(&verification, "기존 검사·CI 근거"), "{path}: {:?}", verification.reasons);
    }
}

#[test]
fn a_new_check_configuration_is_reviewed_separately() {
    for (path, verification) in verifications("adding the configuration ") {
        assert_eq!(verification.verdict, Verdict::Unknown, "{path}");
        let reason = format!("새 검사·CI 설정을 별도로 확인해야 합니다: {path}");
        assert!(gives(&verification, &reason), "{path}: {:?}", verification.reasons);
    }
}

#[test]
fn a_new_test_case_still_verifies() {
    for path in ["tests/order-lookup.test.ts", "spec/order_lookup_spec.rb", "cypress/e2e/lookup.cy.ts"] {
        let verification = verification(&format!("adding the new test case {path}"));
        assert_eq!(verification.verdict, Verdict::Passed, "{path}: {:?}", verification.reasons);
        assert!(verification.reasons.is_empty(), "{path}: {:?}", verification.reasons);
    }
}

#[test]
fn absent_scenario_evidence_stays_unknown() {
    let verification = verification("absent scenario evidence");
    assert_eq!(verification.verdict, Verdict::Unknown);
    assert_eq!(verification.scenarios[0].status, Status::Unknown);
    assert!(gives(&verification, "필수 업무 시나리오"), "{:?}", verification.reasons);
}

#[test]
fn a_scoped_common_file_keeps_its_responsibility() {
    let verification = verification("an explicitly scoped common file");
    assert_eq!(verification.verdict, Verdict::Passed);
    let shared = verification.shared_scope.last().unwrap();
    assert_eq!(shared.id, "shared");
    assert_eq!(shared.paths, texts(&["shared/format.ts"]));
    assert_eq!(shared.context_ids, texts(&["orders"]));
}

#[test]
fn a_file_of_two_contexts_needs_a_common_responsibility() {
    let verification = verification("overlapping path patterns of two contexts");
    assert_eq!(verification.verdict, Verdict::Violated);
    assert!(gives(&verification, "공통 책임"), "{:?}", verification.reasons);
}

#[test]
fn a_bootstrap_change_leaves_its_new_checks_to_its_reviewers() {
    let bootstrap = verification("new CI of a bootstrap change");
    assert!(!gives(&bootstrap, ".github/workflows/ci.yml"), "{:?}", bootstrap.reasons);
    let registered = verification("new CI of a change with registered checks");
    let reason = "새 검사·CI 설정을 별도로 확인해야 합니다: .github/workflows/ci.yml";
    assert!(gives(&registered, reason), "{:?}", registered.reasons);
}

#[test]
fn a_new_test_file_is_in_scope_and_an_edited_existing_test_is_not() {
    let added = verification("a new test file outside the reviewed paths");
    assert_ne!(added.verdict, Verdict::Violated);
    assert!(!gives(&added, "tests/new.test.js"), "{:?}", added.reasons);
    let edited = verification("an edited existing test outside the reviewed paths");
    let reason = "검토한 업무 범위 밖의 변경입니다: tests/existing.test.js";
    assert!(gives(&edited, reason), "{:?}", edited.reasons);
}

#[test]
fn a_probe_receipt_proves_a_scenario_only_by_its_expected_outcomes() {
    let none = Execution::BusinessVerificationScenarioEvidenceNone;
    let cases = [
        ("a changed behavior executed by its probe", Status::Passed, Execution::Executed),
        ("a changed behavior failing on both", Status::Failed, none),
        ("a changed behavior passing on the base", Status::Unknown, none),
        ("a changed behavior passing on the base, accepted", Status::Unknown, Execution::Unexecuted),
        ("a receipt of a probe the run did not fix", Status::Unknown, none),
        ("a preserved behavior failing on the change", Status::Failed, none),
        ("an unmarked scenario with a passing receipt, accepted", Status::Unknown, Execution::Unexecuted),
    ];
    for (change, status, evidence) in cases {
        let scenario = &verification(change).scenarios[0];
        assert_eq!((scenario.status, scenario.evidence), (status, Some(evidence)), "{change}");
    }
}
